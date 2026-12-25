//! Socket Mode: live events over a websocket, opened with an app-level token
//! (`xapp-…`, scope `connections:write`). Every envelope is acknowledged at
//! once; events go to the connector over a channel.

use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedSender;
use tokio_tungstenite::tungstenite::Message as Frame;

use super::api::SlackClient;
use super::model::SlackMessage;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// The socket is up (after `hello`).
    Up,
    /// The socket closed; events may have been missed.
    Down,
    Message { channel: String, message: SlackMessage },
    Changed { channel: String, message: SlackMessage },
    Deleted { channel: String, ts: String },
    /// `user` is who reacted.
    Reaction { channel: String, ts: String, name: String, user: String, added: bool },
    /// The user joined, left or renamed a conversation.
    Conversations,
}

/// What one websocket frame asks for.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Parsed {
    /// The envelope to acknowledge.
    pub ack: Option<String>,
    pub event: Option<Event>,
    /// Slack wants this connection closed (it will refresh it).
    pub disconnect: bool,
}

pub fn parse_frame(frame: &str) -> Parsed {
    let Ok(v) = serde_json::from_str::<Value>(frame) else { return Parsed::default() };
    let mut out = Parsed { ack: v.get("envelope_id").and_then(Value::as_str).map(str::to_string), ..Default::default() };
    match v.get("type").and_then(Value::as_str) {
        Some("hello") => out.event = Some(Event::Up),
        Some("disconnect") => out.disconnect = true,
        Some("events_api") => out.event = v.get("payload").and_then(|p| p.get("event")).and_then(parse_event),
        _ => {}
    }
    out
}

pub fn parse_event(e: &Value) -> Option<Event> {
    let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
    match e.get("type")?.as_str()? {
        "message" => {
            let channel = s(e, "channel")?;
            match e.get("subtype").and_then(Value::as_str) {
                Some("message_changed") => {
                    let message = SlackMessage::from_json(e.get("message")?)?;
                    Some(Event::Changed { channel, message })
                }
                Some("message_deleted") => Some(Event::Deleted { channel, ts: s(e, "deleted_ts")? }),
                Some("message_replied") => None,
                Some("channel_name" | "group_name") => Some(Event::Conversations),
                _ => Some(Event::Message { channel, message: SlackMessage::from_json(e)? }),
            }
        }
        kind @ ("reaction_added" | "reaction_removed") => {
            let item = e.get("item")?;
            if item.get("type").and_then(Value::as_str) != Some("message") {
                return None;
            }
            Some(Event::Reaction {
                channel: s(item, "channel")?,
                ts: s(item, "ts")?,
                name: s(e, "reaction")?,
                user: s(e, "user").unwrap_or_default(),
                added: kind == "reaction_added",
            })
        }
        "member_joined_channel" | "member_left_channel" | "channel_rename" | "group_rename" | "im_created" | "channel_left"
        | "group_left" => Some(Event::Conversations),
        _ => None,
    }
}

fn tls() -> anyhow::Result<Arc<rustls::ClientConfig>> {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

/// Runs one Socket Mode connection until it closes. Returns `Ok` when Slack
/// asked for a reconnect or the socket closed, so the caller opens a new one.
pub async fn run_once(app: &SlackClient, tx: &UnboundedSender<Event>) -> anyhow::Result<()> {
    let open = app.call("apps.connections.open", &[]).await?;
    let url = open.get("url").and_then(Value::as_str).ok_or_else(|| anyhow::anyhow!("Slack sent no Socket Mode URL"))?;
    let connector = tokio_tungstenite::Connector::Rustls(tls()?);
    let connect = tokio_tungstenite::connect_async_tls_with_config(url, None, false, Some(connector));
    let (mut ws, _) = tokio::time::timeout(Duration::from_secs(20), connect).await??;
    loop {
        // Slack pings every few seconds; silence this long means the link is dead.
        let frame = match tokio::time::timeout(Duration::from_secs(120), ws.next()).await {
            Err(_) => anyhow::bail!("Socket Mode went quiet"),
            Ok(None) => return Ok(()),
            Ok(Some(f)) => f?,
        };
        let text = match frame {
            Frame::Text(t) => t,
            Frame::Ping(p) => {
                ws.send(Frame::Pong(p)).await?;
                continue;
            }
            Frame::Close(_) => return Ok(()),
            _ => continue,
        };
        let parsed = parse_frame(&text);
        if let Some(id) = &parsed.ack {
            ws.send(Frame::Text(json!({ "envelope_id": id }).to_string().into())).await?;
        }
        if let Some(ev) = parsed.event
            && tx.send(ev).is_err()
        {
            return Ok(());
        }
        if parsed.disconnect {
            return Ok(());
        }
    }
}

/// Keeps a Socket Mode connection open, reconnecting with backoff. Sends
/// `Event::Down` each time a connection ends.
pub async fn listen(app: SlackClient, tx: UnboundedSender<Event>) {
    let mut backoff = Duration::from_secs(1);
    loop {
        let started = std::time::Instant::now();
        if let Err(e) = run_once(&app, &tx).await {
            tracing::debug!("Slack Socket Mode closed: {e:#}");
            if let Some(api) = super::api::api_error(&e)
                && api.is_auth()
            {
                tracing::warn!("Slack app-level token rejected; live updates fall back to polling");
                let _ = tx.send(Event::Down);
                return;
            }
        }
        if tx.send(Event::Down).is_err() {
            return;
        }
        if started.elapsed() > Duration::from_secs(60) {
            backoff = Duration::from_secs(1);
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(Duration::from_secs(60));
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod live {
    /// Checks the Socket Mode TLS setup (rustls, ring, webpki roots) against
    /// a public WebSocket server. Needs the network, so it is ignored by
    /// default: `cargo test -p birdsong-chats -- --ignored tls_reaches`.
    #[tokio::test]
    #[ignore]
    async fn tls_reaches_a_public_websocket() {
        let connector = tokio_tungstenite::Connector::Rustls(super::tls().unwrap());
        let connect = tokio_tungstenite::connect_async_tls_with_config("wss://ws.postman-echo.com/raw", None, false, Some(connector));
        let (ws, _) = tokio::time::timeout(std::time::Duration::from_secs(20), connect).await.unwrap().unwrap();
        drop(ws);
    }
}
