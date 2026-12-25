#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use ::core::prelude::v1::test;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use birdsong_core::{Account, AccountKind, Connector, Context, Conversation, Message, Receipt, Store};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::model::{self, Chan, ChanKind, MapContext, SlackMessage};
use super::socket::{self, Event};
use super::*;

// ---------- a tiny fake Slack Web API ----------

type Params = HashMap<String, String>;
type Reply = (u16, Vec<(String, String)>, Value);
type Handler = Arc<dyn Fn(&str, &Params) -> Reply + Send + Sync>;

struct Fake {
    base: String,
    calls: Arc<Mutex<Vec<(String, Params)>>>,
}

impl Fake {
    fn calls_to(&self, method: &str) -> Vec<Params> {
        self.calls.lock().iter().filter(|(m, _)| m == method).map(|(_, p)| p.clone()).collect()
    }
}

fn ok(v: Value) -> Reply {
    (200, vec![], v)
}

async fn fake(handler: impl Fn(&str, &Params) -> Reply + Send + Sync + 'static) -> Fake {
    let handler: Handler = Arc::new(handler);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let log = calls.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else { return };
            let handler = handler.clone();
            let log = log.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let (head_end, length) = loop {
                    let n = sock.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..pos]).to_lowercase();
                        let length = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0)))
                            .unwrap_or(0);
                        break (pos + 4, length);
                    }
                };
                while buf.len() < head_end + length {
                    let n = sock.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }
                let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
                let path = head.split_whitespace().nth(1).unwrap_or("/").to_string();
                let method = path.trim_start_matches('/').trim_start_matches("api/").to_string();
                let body = &buf[head_end..(head_end + length).min(buf.len())];
                let params: Params = url::form_urlencoded::parse(body).into_owned().collect();
                log.lock().push((method.clone(), params.clone()));
                let (status, headers, value) = handler(&method, &params);
                let text = value.to_string();
                let mut resp = format!("HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n", text.len());
                for (k, v) in headers {
                    resp.push_str(&format!("{k}: {v}\r\n"));
                }
                resp.push_str("\r\n");
                resp.push_str(&text);
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
            });
        }
    });
    Fake { base: format!("http://{addr}/api"), calls }
}

fn account() -> Account {
    Account { id: "slack-acme".into(), kind: AccountKind::Matrix, label: "Acme".into(), self_handle: "UME".into(), color_hex: "#4A154B".into() }
}

fn context() -> (Context, Arc<Store>) {
    let store = Arc::new(Store::in_memory().unwrap());
    let acct = account();
    store.upsert_account(&acct).unwrap();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    std::mem::forget(rx);
    (Context::new(store.clone(), &acct, tx), store)
}

fn stored(store: &Store, ext: &str) -> Option<Message> {
    store.message(&Store::identifier(&["slack-acme", ext])).unwrap()
}

fn all_scopes() -> String {
    REQUIRED_SCOPES.iter().chain(OPTIONAL_SCOPES).copied().collect::<Vec<_>>().join(",")
}

// ---------- model ----------

fn names(id: &str) -> Option<String> {
    match id {
        "UALICE" => Some("Alice".into()),
        "UME" => Some("Me".into()),
        _ => None,
    }
}

fn channels(id: &str) -> Option<String> {
    (id == "CGEN").then(|| "general".into())
}

fn chan(kind: ChanKind) -> Chan {
    Chan { id: "C1".into(), kind, name: "random".into(), user: None }
}

#[test]
fn renders_mrkdwn_tokens() {
    let raw = "hi <@UALICE> see <#CGEN> and <#C9|dev>, <https://x.io|docs>, <https://y.io>, <mailto:a@b.c|a@b.c> <!here> &lt;b&gt; &amp; :tada:";
    let out = model::render_text(raw, &names, &channels);
    assert_eq!(out, "hi @Alice see #general and #dev, docs (https://x.io), https://y.io, a@b.c @here <b> & 🎉");
    assert_eq!(model::render_text("<@UBOB|bob> a < b", &names, &channels), "@bob a < b");
    assert_eq!(model::render_text("<!subteam^S1|@eng> ok", &names, &channels), "@eng ok");
}

#[test]
fn timestamps() {
    assert_eq!(model::ts_millis("1712345678.000200"), Some(1_712_345_678_000));
    assert_eq!(model::ts_millis("1712345678.123456"), Some(1_712_345_678_123));
    assert_eq!(model::ts_millis("17"), Some(17_000));
    assert_eq!(model::ts_millis("x"), None);
    assert_eq!(model::ts_cmp("10.5", "9.9"), std::cmp::Ordering::Greater);
    assert_eq!(model::ts_cmp("10.000002", "10.000010"), std::cmp::Ordering::Less);
    assert_eq!(model::ts_cmp("10.1", "10.100000"), std::cmp::Ordering::Equal);
}

#[test]
fn maps_a_message() {
    let v = json!({
        "type": "message", "user": "UALICE", "ts": "1700000000.000100",
        "text": "hello <@UME>",
        "files": [{ "id": "F1", "name": "plan.pdf", "mimetype": "application/pdf", "size": 1234, "url_private": "https://files.slack.com/x" }],
        "reactions": [{ "name": "+1", "count": 2, "users": ["UME", "UBOB"] }, { "name": "partyparrot", "count": 1, "users": ["UBOB"] }]
    });
    let m = SlackMessage::from_json(&v).unwrap();
    let c = chan(ChanKind::Public);
    let cx = MapContext { chan: &c, title: "#random", me: "UME", names: &names, channels: &channels, parent: None, read: false };
    let inc = model::to_incoming(&m, &cx).unwrap();
    assert_eq!(inc.external_id, "C1:1700000000.000100");
    assert_eq!(inc.thread_key, "C1");
    assert_eq!(inc.thread_title, "#random");
    assert_eq!(inc.sender_name, "Alice");
    assert_eq!(inc.sender_handle, "UALICE");
    assert_eq!(inc.sent_at, 1_700_000_000_000);
    assert_eq!(inc.body, "hello @Me");
    assert!(!inc.outbound);
    assert!(!inc.read);
    assert_eq!(inc.participants, vec!["UALICE".to_string(), "UME".to_string()]);
    assert_eq!(inc.attachments.len(), 1);
    assert_eq!(inc.attachments[0].filename, "plan.pdf");
    assert_eq!(inc.attachments[0].size, 1234);
    assert_eq!(model::reactions(&m), vec!["👍", "👍", ":partyparrot:"]);
}

#[test]
fn maps_outbound_bot_reply_and_skips_notices() {
    let c = chan(ChanKind::Im);
    let mine = SlackMessage::from_json(&json!({ "user": "UME", "ts": "1.0", "text": "yo" })).unwrap();
    let cx = MapContext { chan: &c, title: "Alice", me: "UME", names: &names, channels: &channels, parent: None, read: false };
    let inc = model::to_incoming(&mine, &cx).unwrap();
    assert!(inc.outbound && inc.read);

    let bot = SlackMessage::from_json(&json!({ "subtype": "bot_message", "bot_id": "B1", "bot_profile": { "name": "Jira" }, "ts": "2.0", "text": "ticket" })).unwrap();
    let inc = model::to_incoming(&bot, &cx).unwrap();
    assert_eq!(inc.sender_name, "Jira");
    assert_eq!(inc.sender_handle, "B1");

    let join = SlackMessage::from_json(&json!({ "subtype": "channel_join", "user": "UALICE", "ts": "3.0", "text": "<@UALICE> has joined" })).unwrap();
    assert!(model::to_incoming(&join, &cx).is_none());
    let empty = SlackMessage::from_json(&json!({ "user": "UALICE", "ts": "4.0", "text": "" })).unwrap();
    assert!(model::to_incoming(&empty, &cx).is_none());

    let reply = SlackMessage::from_json(&json!({ "user": "UALICE", "ts": "6.0", "thread_ts": "5.0", "text": "agreed" })).unwrap();
    assert!(reply.is_reply());
    let cx = MapContext { parent: Some(("Bob", "shall we ship?")), ..cx };
    let inc = model::to_incoming(&reply, &cx).unwrap();
    assert_eq!(birdsong_core::text::split_reply(&inc.body), (Some("Bob: shall we ship?"), "agreed"));
}

#[test]
fn conversation_kinds_and_titles() {
    let im = Chan::from_json(&json!({ "id": "D1", "is_im": true, "user": "UALICE" })).unwrap();
    assert_eq!(im.kind, ChanKind::Im);
    assert_eq!(im.title("me", &names), "Alice");
    let mp = Chan::from_json(&json!({ "id": "G1", "is_mpim": true, "name": "mpdm-me--alice--bob-1" })).unwrap();
    assert_eq!(mp.kind, ChanKind::Mpim);
    assert_eq!(mp.title("me", &names), "alice, bob");
    let private = Chan::from_json(&json!({ "id": "C2", "is_channel": true, "is_private": true, "name": "ops" })).unwrap();
    assert_eq!(private.kind, ChanKind::Private);
    assert_eq!(private.title("me", &names), "#ops");
    assert!(Chan::from_json(&json!({ "id": "C3", "is_channel": true, "is_archived": true, "name": "old" })).is_none());
}

#[test]
fn reaction_names_round_trip() {
    assert_eq!(model::reaction_emoji("+1::skin-tone-3"), "👍");
    assert_eq!(model::reaction_emoji("fire"), "🔥");
    assert_eq!(model::reaction_name("👍"), "+1");
    assert_eq!(model::reaction_name("❤"), "heart");
    assert_eq!(model::reaction_name(":partyparrot:"), "partyparrot");
}

#[test]
fn common_reactions_have_emoji() {
    assert_eq!(model::reaction_emoji("open_mouth"), "😮");
    assert_eq!(model::reaction_name("😮"), "open_mouth", "Teams' surprised reaction maps back");
    for name in ["hushed", "astonished", "confused", "grimacing", "upside_down_face", "face_palm", "raised_hand", "bulb", "heart_eyes", "joy"] {
        let e = model::reaction_emoji(name);
        assert!(!e.starts_with(':'), "{name} has no emoji");
        assert_eq!(model::reaction_name(&e), name, "{name} does not round-trip");
    }
}

#[test]
fn bot_messages_without_text_use_blocks_or_attachments() {
    let chan = chan(ChanKind::Public);
    let cx = MapContext { chan: &chan, title: "#general", me: "UME", names: &names, channels: &channels, parent: None, read: false };
    let blocks = SlackMessage::from_json(&json!({
        "type": "message", "subtype": "bot_message", "bot_id": "B1", "ts": "1.0", "text": "",
        "bot_profile": { "name": "Deploy Bot" },
        "blocks": [
            { "type": "header", "text": { "type": "plain_text", "text": "Deploy finished" } },
            { "type": "section", "text": { "type": "mrkdwn", "text": "*web* is live" }, "fields": [{ "type": "mrkdwn", "text": "took 3 min" }] },
            { "type": "rich_text", "elements": [{ "type": "rich_text_section", "elements": [{ "type": "text", "text": "by " }, { "type": "text", "text": "Bob" }] }] },
            { "type": "actions", "elements": [{ "type": "button", "text": { "type": "plain_text", "text": "Roll back" } }] }
        ]
    }))
    .unwrap();
    let m = model::to_incoming(&blocks, &cx).expect("a block message is shown");
    assert_eq!(m.body, "Deploy finished\n*web* is live\ntook 3 min\nby Bob");
    assert_eq!(m.sender_name, "Deploy Bot");

    let legacy = SlackMessage::from_json(&json!({
        "type": "message", "subtype": "bot_message", "bot_id": "B2", "ts": "2.0", "text": "",
        "attachments": [{ "fallback": "CI failed: main", "color": "danger" }, { "title": "Build 42", "text": "3 tests failed" }]
    }))
    .unwrap();
    assert_eq!(model::to_incoming(&legacy, &cx).unwrap().body, "CI failed: main\nBuild 42\n3 tests failed");

    let empty = SlackMessage::from_json(&json!({ "type": "message", "subtype": "bot_message", "bot_id": "B3", "ts": "3.0", "text": "" })).unwrap();
    assert!(model::to_incoming(&empty, &cx).is_none());
}

#[test]
fn active_threads_and_catch_up_pick_recent_ones() {
    let now = 1_800_000_000_000i64;
    let ts = |ago_ms: i64| format!("{}.000100", (now - ago_ms) / 1000);
    let mut tracked: HashMap<String, String> = [
        ("p1".to_string(), ts(3_600_000)),
        ("p2".to_string(), ts(60_000)),
        ("p3".to_string(), ts(10 * 24 * 3_600_000)),
        ("p4".to_string(), ts(120_000)),
        ("p5".to_string(), ts(7_200_000)),
    ]
    .into_iter()
    .collect();
    let on_page: std::collections::HashSet<String> = ["p4".to_string()].into_iter().collect();
    assert_eq!(pick_active_threads(&mut tracked, &on_page, now), vec!["p2", "p1", "p5"]);
    assert!(!tracked.contains_key("p3"), "a thread past the window is forgotten");

    let hour = 3_600_000;
    let chans = [("C_OLD", 3u8, now - 30 * 24 * hour), ("D_OLD", 0, now - 30 * 24 * hour), ("C_NEW", 3, now - hour), ("G_NEW", 2, now - 2 * hour)];
    assert_eq!(catch_up_ids(chans.iter().copied(), now), vec!["D_OLD", "C_NEW", "G_NEW"]);
}

#[test]
fn escapes_outgoing_text() {
    assert_eq!(model::escape_outgoing("a < b & c > d"), "a &lt; b &amp; c &gt; d");
}

#[test]
fn poll_interval_backs_off_for_quiet_conversations() {
    let base = Duration::from_secs(30);
    let now = 10_000_000_000;
    assert_eq!(poll_interval(base, now - 60_000, now, false), base);
    assert_eq!(poll_interval(base, now - 60_000, now, true), base / 2);
    assert_eq!(poll_interval(base, now - 5 * 3_600_000, now, false), base * 4);
    assert_eq!(poll_interval(base, 0, now, false), base * 60);
}

#[test]
fn missing_scope_check() {
    assert!(missing_scopes(&[]).is_empty());
    let granted: Vec<String> = REQUIRED_SCOPES.iter().filter(|s| **s != "im:history").map(|s| s.to_string()).collect();
    assert_eq!(missing_scopes(&granted), vec!["im:history"]);
}

#[test]
fn manifest_is_valid_json_with_the_scopes() {
    let v: Value = serde_json::from_str(MANIFEST).unwrap();
    let user: Vec<&str> = v["oauth_config"]["scopes"]["user"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    for s in REQUIRED_SCOPES.iter().chain(OPTIONAL_SCOPES) {
        assert!(user.contains(s), "{s} missing from the manifest");
    }
    // conversations.mark needs one write scope per conversation kind.
    for s in ["channels:write", "groups:write", "im:write", "mpim:write"] {
        assert!(user.contains(&s), "{s} missing from the manifest");
    }
    assert_eq!(v["settings"]["socket_mode_enabled"], json!(true));
}

// ---------- Socket Mode frames ----------

#[test]
fn parses_socket_frames() {
    assert_eq!(socket::parse_frame(r#"{"type":"hello","num_connections":1}"#).event, Some(Event::Up));
    assert!(socket::parse_frame(r#"{"type":"disconnect","reason":"refresh_requested"}"#).disconnect);

    let frame = json!({
        "envelope_id": "E1", "type": "events_api",
        "payload": { "type": "event_callback", "event": { "type": "message", "channel": "D1", "user": "UALICE", "text": "hi", "ts": "5.0", "channel_type": "im" } }
    });
    let p = socket::parse_frame(&frame.to_string());
    assert_eq!(p.ack.as_deref(), Some("E1"));
    match p.event {
        Some(Event::Message { channel, message }) => {
            assert_eq!(channel, "D1");
            assert_eq!(message.text, "hi");
        }
        other => panic!("unexpected {other:?}"),
    }

    let edit = json!({ "type": "message", "subtype": "message_changed", "channel": "C1", "message": { "user": "U1", "text": "new", "ts": "1.0", "edited": { "ts": "2.0" } } });
    assert!(matches!(socket::parse_event(&edit), Some(Event::Changed { .. })));
    let del = json!({ "type": "message", "subtype": "message_deleted", "channel": "C1", "deleted_ts": "1.0" });
    assert_eq!(socket::parse_event(&del), Some(Event::Deleted { channel: "C1".into(), ts: "1.0".into() }));
    let react = json!({ "type": "reaction_added", "user": "U1", "reaction": "eyes", "item": { "type": "message", "channel": "C1", "ts": "1.0" } });
    assert_eq!(socket::parse_event(&react), Some(Event::Reaction { channel: "C1".into(), ts: "1.0".into(), name: "eyes".into(), user: "U1".into(), added: true }));
    let file_react = json!({ "type": "reaction_added", "reaction": "eyes", "item": { "type": "file", "file": "F1" } });
    assert_eq!(socket::parse_event(&file_react), None);
}

// ---------- the API client ----------

#[tokio::test]
async fn paginates_with_cursors() {
    let f = fake(|method, p| {
        assert_eq!(method, "users.conversations");
        let page = p.get("cursor").map_or("", String::as_str);
        match page {
            "" => ok(json!({ "ok": true, "channels": [{ "id": "C1" }, { "id": "C2" }], "response_metadata": { "next_cursor": "p2" } })),
            "p2" => ok(json!({ "ok": true, "channels": [{ "id": "C3" }], "response_metadata": { "next_cursor": "p3" } })),
            _ => ok(json!({ "ok": true, "channels": [{ "id": "C4" }], "response_metadata": { "next_cursor": "" } })),
        }
    })
    .await;
    let client = SlackClient::with_base(&f.base, "xoxp-1");
    let items = client.paginate("users.conversations", &[("limit", "2".into())], "channels", 10).await.unwrap();
    let ids: Vec<&str> = items.iter().filter_map(|v| v["id"].as_str()).collect();
    assert_eq!(ids, vec!["C1", "C2", "C3", "C4"]);
    assert_eq!(f.calls_to("users.conversations").len(), 3);
    // The page cap holds.
    let two = client.paginate("users.conversations", &[], "channels", 2).await.unwrap();
    assert_eq!(two.len(), 3);
}

#[tokio::test]
async fn waits_out_rate_limits() {
    let hits = Arc::new(Mutex::new(0));
    let h = hits.clone();
    let f = fake(move |_, _| {
        let mut n = h.lock();
        *n += 1;
        if *n == 1 {
            (429, vec![("Retry-After".into(), "0".into())], json!({ "ok": false, "error": "ratelimited" }))
        } else {
            ok(json!({ "ok": true, "value": 7 }))
        }
    })
    .await;
    let v = SlackClient::with_base(&f.base, "xoxp-1").call("users.info", &[]).await.unwrap();
    assert_eq!(v["value"], 7);
    assert_eq!(*hits.lock(), 2);
}

#[tokio::test]
async fn reports_slack_errors_clearly() {
    let f = fake(|method, _| match method {
        "auth.test" => ok(json!({ "ok": false, "error": "token_revoked" })),
        _ => ok(json!({ "ok": false, "error": "missing_scope", "needed": "im:history", "provided": "users:read" })),
    })
    .await;
    let client = SlackClient::with_base(&f.base, "xoxp-1");
    let e = client.call("auth.test", &[]).await.unwrap_err();
    let a = api::api_error(&e).unwrap();
    assert!(a.is_auth());
    assert!(api::describe(&e).contains("revoked"));
    let e = client.call("conversations.history", &[]).await.unwrap_err();
    let a = api::api_error(&e).unwrap();
    assert!(a.is_missing_scope());
    assert_eq!(a.needed.as_deref(), Some("im:history"));
    assert!(a.describe().contains("im:history"));
}

#[tokio::test]
async fn verify_checks_tokens() {
    let f = fake(|method, _| match method {
        "auth.test" => (
            200,
            vec![("x-oauth-scopes".into(), all_scopes())],
            json!({ "ok": true, "team": "Acme Inc", "team_id": "T1", "user": "me", "user_id": "UME", "url": "https://acme.slack.com/" }),
        ),
        "users.info" => ok(json!({ "ok": true, "user": { "id": "UME", "name": "me", "profile": { "display_name": "", "real_name": "Me Myself" } } })),
        "apps.connections.open" => ok(json!({ "ok": true, "url": "wss://example.invalid/link" })),
        _ => ok(json!({ "ok": false, "error": "unknown_method" })),
    })
    .await;
    let e = verify_with(&f.base, "xoxb-123", None).await.unwrap_err();
    assert!(format!("{e}").contains("bot token"));
    let e = verify_with(&f.base, "xoxp-1", Some("nope")).await.unwrap_err();
    assert!(format!("{e}").contains("xapp-"));
    let ws = verify_with(&f.base, "xoxp-1", Some("xapp-1")).await.unwrap();
    assert!(ws.live);
    assert_eq!(ws.display_name.as_deref(), Some("Me Myself"));
    let config = account_config(&ws);
    assert_eq!(config.kind, birdsong_core::ConfigKind::Slack);
    assert_eq!(config.label, "Acme Inc");
    assert_eq!(config.id, "slack-acme-inc-t1");
    assert_eq!(config.address, "UME");
    assert_eq!(config.account_kind(), AccountKind::Matrix);
    assert!(ws.status_line().contains("Acme Inc"));
}

#[tokio::test]
async fn verify_names_missing_scopes() {
    let f = fake(|_, _| {
        (200, vec![("x-oauth-scopes".into(), "users:read,chat:write".into())], json!({ "ok": true, "team": "A", "team_id": "T", "user": "u", "user_id": "U" }))
    })
    .await;
    let e = verify_with(&f.base, "xoxp-1", None).await.unwrap_err();
    let text = format!("{e}");
    assert!(text.contains("im:history") && text.contains("channels:read"), "{text}");
}

// ---------- the connector against a fake workspace ----------

/// A workspace with a DM (D1, with Alice) and a channel (C1) that has a thread.
fn workspace() -> impl Fn(&str, &Params) -> Reply + Send + Sync + 'static {
    let extra: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    move |method, p| {
        let ch = p.get("channel").map_or("", String::as_str);
        match method {
            "auth.test" => (
                200,
                vec![("x-oauth-scopes".into(), all_scopes())],
                json!({ "ok": true, "team": "Acme", "team_id": "T1", "user": "me", "user_id": "UME", "url": "https://acme.slack.com/" }),
            ),
            "users.conversations" => ok(json!({ "ok": true, "channels": [
                { "id": "D1", "is_im": true, "user": "UALICE" },
                { "id": "C1", "is_channel": true, "name": "general" }
            ], "response_metadata": { "next_cursor": "" } })),
            "users.info" => {
                let user = p.get("user").cloned().unwrap_or_default();
                let name = if user == "UALICE" { "Alice" } else if user == "UME" { "Me" } else { "Bob" };
                ok(json!({ "ok": true, "user": { "id": user, "profile": { "display_name": name } } }))
            }
            "conversations.info" => ok(json!({ "ok": true, "channel": { "id": ch, "last_read": "100.000000" } })),
            "conversations.history" if ch == "D1" => {
                let mut msgs = vec![
                    json!({ "type": "message", "user": "UALICE", "ts": "101.000000", "text": "are you there?" }),
                    json!({ "type": "message", "user": "UME", "ts": "99.000000", "text": "morning" }),
                    json!({ "type": "message", "user": "UALICE", "ts": "98.000000", "text": "hi <@UME>" }),
                ];
                if p.get("oldest").is_none() {
                    msgs.splice(0..0, extra.lock().iter().cloned());
                }
                ok(json!({ "ok": true, "messages": msgs, "has_more": false }))
            }
            "conversations.history" => ok(json!({ "ok": true, "messages": [
                { "type": "message", "user": "UBOB", "ts": "50.000000", "text": "ship it?", "thread_ts": "50.000000", "reply_count": 2, "latest_reply": "52.000000",
                  "reactions": [{ "name": "eyes", "count": 1, "users": ["UALICE"] }] },
                { "type": "message", "subtype": "channel_join", "user": "UBOB", "ts": "40.000000", "text": "<@UBOB> has joined the channel" }
            ], "has_more": false })),
            "conversations.replies" => {
                if p.get("limit").map(String::as_str) == Some("1") {
                    let ts = p.get("ts").cloned().unwrap_or_default();
                    return ok(json!({ "ok": true, "messages": [{ "ts": ts, "thread_ts": "50.000000", "user": "UALICE", "text": "x" }] }));
                }
                ok(json!({ "ok": true, "messages": [
                    { "type": "message", "user": "UBOB", "ts": "50.000000", "text": "ship it?", "thread_ts": "50.000000", "reply_count": 2 },
                    { "type": "message", "user": "UALICE", "ts": "51.000000", "text": "yes", "thread_ts": "50.000000" },
                    { "type": "message", "user": "UME", "ts": "52.000000", "text": "done", "thread_ts": "50.000000" }
                ], "has_more": false }))
            }
            "chat.postMessage" => {
                let ts = "200.000000";
                let mut m = json!({ "type": "message", "user": "UME", "ts": ts, "text": p.get("text").cloned().unwrap_or_default() });
                if let Some(t) = p.get("thread_ts") {
                    m["thread_ts"] = json!(t);
                }
                ok(json!({ "ok": true, "channel": ch, "ts": ts, "message": m }))
            }
            "reactions.add" => ok(json!({ "ok": true })),
            "test.add" => {
                extra.lock().push(json!({ "type": "message", "user": "UALICE", "ts": p.get("ts").cloned().unwrap_or_default(), "text": "new one" }));
                ok(json!({ "ok": true }))
            }
            _ => ok(json!({ "ok": false, "error": "unknown_method" })),
        }
    }
}

fn slack(f: &Fake) -> SlackConnector {
    let options = Options { poll: Duration::ZERO, backfill: 20, max_threads: 5 };
    SlackConnector::new(account(), SlackClient::with_base(&f.base, "xoxp-1"), None, options)
}

fn conversation(store: &Store, external: &str) -> Conversation {
    store.conversation_by_external("slack-acme", external).unwrap().unwrap()
}

#[tokio::test]
async fn first_sync_backfills_dms_channels_and_threads() {
    let f = fake(workspace()).await;
    let (ctx, store) = context();
    let c = slack(&f);
    c.run(ctx.clone()).await.unwrap();

    let dm = conversation(&store, "D1");
    assert_eq!(dm.title, "Alice");
    let (_, msgs) = store.conversation(&dm.id).unwrap().unwrap();
    let bodies: Vec<&str> = msgs.iter().map(|m| m.body.as_str()).collect();
    assert_eq!(bodies, vec!["hi @Me", "morning", "are you there?"]);
    // Read marker at 100: older messages arrive read, the newer one unread.
    let alice_new = stored(&store, "D1:101.000000").unwrap();
    assert!(!alice_new.read);
    assert!(stored(&store, "D1:98.000000").unwrap().read);
    assert!(stored(&store, "D1:99.000000").unwrap().outbound);

    let general = conversation(&store, "C1");
    assert_eq!(general.title, "#general");
    let (_, msgs) = store.conversation(&general.id).unwrap().unwrap();
    assert_eq!(msgs.len(), 3, "the join notice is skipped; parent and two replies stay");
    let reply = stored(&store, "C1:51.000000").unwrap();
    assert_eq!(birdsong_core::text::split_reply(&reply.body), (Some("Bob: ship it?"), "yes"));
    let parent = stored(&store, "C1:50.000000").unwrap();
    assert_eq!(parent.reactions, vec!["👀"]);

    // Cursors: newest top-level ts per conversation and the thread marker.
    assert_eq!(ctx.cursor("slack.ts.D1").as_deref(), Some("101.000000"));
    assert_eq!(ctx.cursor("slack.ts.C1").as_deref(), Some("50.000000"));
    assert_eq!(ctx.cursor("slack.thread.C1.50.000000").as_deref(), Some("52.000000"));
    // users.info is called once per person.
    let looked_up: Vec<String> = f.calls_to("users.info").iter().filter_map(|p| p.get("user").cloned()).collect();
    let mut unique = looked_up.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(looked_up.len(), unique.len());

    // A second run reads the same pages and changes nothing.
    let before = store.conversation(&dm.id).unwrap().unwrap().1.len();
    c.run(ctx.clone()).await.unwrap();
    assert_eq!(store.conversation(&dm.id).unwrap().unwrap().1.len(), before);
    // The thread is not read again: its marker is current.
    assert_eq!(f.calls_to("conversations.replies").len(), 1);
}

#[tokio::test]
async fn polling_delivers_new_messages_unread() {
    let f = fake(workspace()).await;
    let (ctx, store) = context();
    let c = slack(&f);
    c.run(ctx.clone()).await.unwrap();
    SlackClient::with_base(&f.base, "x").call("test.add", &[("ts", "150.000000".into())]).await.unwrap();
    c.poll_chan(&ctx, "D1").await.unwrap();
    let m = stored(&store, "D1:150.000000").unwrap();
    assert_eq!(m.body, "new one");
    assert!(!m.read);
    assert_eq!(ctx.cursor("slack.ts.D1").as_deref(), Some("150.000000"));
}

#[tokio::test]
async fn live_events_update_the_store() {
    let f = fake(workspace()).await;
    let (ctx, store) = context();
    let c = slack(&f);
    c.run(ctx.clone()).await.unwrap();

    let msg = SlackMessage::from_json(&json!({ "user": "UALICE", "ts": "53.000000", "thread_ts": "50.000000", "text": "late reply" })).unwrap();
    c.apply_event(&ctx, Event::Message { channel: "C1".into(), message: msg }).await;
    let m = stored(&store, "C1:53.000000").unwrap();
    assert_eq!(birdsong_core::text::split_reply(&m.body), (Some("Bob: ship it?"), "late reply"));
    assert_eq!(ctx.cursor("slack.thread.C1.50.000000").as_deref(), Some("53.000000"));

    c.apply_event(&ctx, Event::Reaction { channel: "C1".into(), ts: "50.000000".into(), name: "fire".into(), user: "UALICE".into(), added: true }).await;
    assert_eq!(stored(&store, "C1:50.000000").unwrap().reactions, vec!["👀", "🔥"]);
    c.apply_event(&ctx, Event::Reaction { channel: "C1".into(), ts: "50.000000".into(), name: "eyes".into(), user: "UALICE".into(), added: false }).await;
    assert_eq!(stored(&store, "C1:50.000000").unwrap().reactions, vec!["🔥"]);

    let edited = SlackMessage::from_json(&json!({ "user": "UALICE", "ts": "101.000000", "text": "are you there??", "edited": { "ts": "102.0" } })).unwrap();
    c.apply_event(&ctx, Event::Changed { channel: "D1".into(), message: edited }).await;
    assert_eq!(stored(&store, "D1:101.000000").unwrap().body, "are you there??");

    c.apply_event(&ctx, Event::Deleted { channel: "D1".into(), ts: "98.000000".into() }).await;
    assert!(stored(&store, "D1:98.000000").is_none());
}

#[tokio::test]
async fn sends_and_replies_in_threads() {
    let f = fake(workspace()).await;
    let (ctx, store) = context();
    let c = slack(&f);
    c.run(ctx.clone()).await.unwrap();

    let dm = conversation(&store, "D1");
    c.send(&dm, "a < b & c", None).await.unwrap();
    let posts = f.calls_to("chat.postMessage");
    assert_eq!(posts[0].get("channel").map(String::as_str), Some("D1"));
    assert_eq!(posts[0].get("text").map(String::as_str), Some("a &lt; b &amp; c"));
    assert!(!posts[0].contains_key("thread_ts"));
    let sent = stored(&store, "D1:200.000000").unwrap();
    assert!(sent.outbound);
    assert_eq!(sent.body, "a < b & c");

    // Replying to a thread reply goes to the thread's parent.
    let general = conversation(&store, "C1");
    let reply = stored(&store, "C1:51.000000").unwrap();
    c.reply(&general, "on it", &reply).await.unwrap();
    let posts = f.calls_to("chat.postMessage");
    assert_eq!(posts[1].get("thread_ts").map(String::as_str), Some("50.000000"));

    // Replying to a top-level message starts a thread under it.
    let parent = stored(&store, "C1:50.000000").unwrap();
    c.reply(&general, "starting a thread", &parent).await.unwrap();
    assert_eq!(f.calls_to("chat.postMessage")[2].get("thread_ts").map(String::as_str), Some("50.000000"));

    // A reply whose parent is not known asks conversations.replies.
    let unknown = Message { external_id: "C1:77.000000".into(), receipt: Receipt::None, ..reply.clone() };
    c.reply(&general, "x", &unknown).await.unwrap();
    assert_eq!(f.calls_to("chat.postMessage")[3].get("thread_ts").map(String::as_str), Some("50.000000"));

    c.react(&general, &parent, "👍").await.unwrap();
    let r = f.calls_to("reactions.add");
    assert_eq!(r[0].get("name").map(String::as_str), Some("+1"));
    assert_eq!(r[0].get("timestamp").map(String::as_str), Some("50.000000"));
    assert!(stored(&store, "C1:50.000000").unwrap().reactions.contains(&"👍".to_string()));
}

#[tokio::test]
async fn revoked_token_stops_with_a_clear_error() {
    let f = fake(|_, _| ok(json!({ "ok": false, "error": "invalid_auth" }))).await;
    let (ctx, _) = context();
    let e = slack(&f).run(ctx).await.unwrap_err();
    assert!(format!("{e}").contains("Set up this workspace again"), "{e}");
}

#[tokio::test]
async fn polling_pages_back_to_the_cursor_after_a_gap() {
    let f = fake(|method, p| match method {
        "auth.test" => (200, vec![("x-oauth-scopes".into(), all_scopes())], json!({ "ok": true, "team": "Acme", "team_id": "T1", "user": "me", "user_id": "UME" })),
        "users.conversations" => ok(json!({ "ok": true, "channels": [{ "id": "C1", "is_channel": true, "name": "busy" }] })),
        "users.info" => ok(json!({ "ok": true, "user": { "id": "U1", "profile": { "display_name": "Ann" } } })),
        "conversations.history" => match (p.get("oldest").map(String::as_str), p.get("latest").map(String::as_str)) {
            (None, None) => ok(json!({ "ok": true, "has_more": true, "messages": [
                { "user": "U1", "ts": "30.000000", "text": "m30" }, { "user": "U1", "ts": "29.000000", "text": "m29" }
            ] })),
            (Some("10.000000"), Some("29.000000")) => ok(json!({ "ok": true, "has_more": true, "messages": [
                { "user": "U1", "ts": "28.000000", "text": "m28" }, { "user": "U1", "ts": "27.000000", "text": "m27" }
            ] })),
            (Some("10.000000"), Some("27.000000")) => ok(json!({ "ok": true, "has_more": false, "messages": [
                { "user": "U1", "ts": "11.000000", "text": "m11" }
            ] })),
            other => panic!("unexpected history call {other:?}"),
        },
        _ => ok(json!({ "ok": false, "error": "unknown_method" })),
    })
    .await;
    let (ctx, store) = context();
    ctx.set_cursor("slack.ts.C1", "10.000000");
    slack(&f).run(ctx.clone()).await.unwrap();
    for ts in ["11", "27", "28", "29", "30"] {
        let m = stored(&store, &format!("C1:{ts}.000000")).unwrap_or_else(|| panic!("{ts} missing"));
        assert!(!m.read, "new messages after the cursor arrive unread");
    }
    assert_eq!(f.calls_to("conversations.history").len(), 3);
    assert_eq!(ctx.cursor("slack.ts.C1").as_deref(), Some("30.000000"));
}

/// A channel with messages at ts 2..=1200 and a cursor at 1: more than one
/// poll can page through, so the rest is kept as a gap for the next poll.
#[tokio::test]
async fn a_long_gap_fills_over_several_polls() {
    let f = fake(|method, p| match method {
        "auth.test" => (200, vec![("x-oauth-scopes".into(), all_scopes())], json!({ "ok": true, "team": "Acme", "team_id": "T1", "user": "me", "user_id": "UME" })),
        "users.conversations" => ok(json!({ "ok": true, "channels": [{ "id": "C1", "is_channel": true, "name": "busy" }] })),
        "users.info" => ok(json!({ "ok": true, "user": { "id": "U1", "profile": { "display_name": "Ann" } } })),
        "conversations.history" => {
            let num = |k: &str| p.get(k).and_then(|v| v.parse::<f64>().ok());
            let oldest = num("oldest").unwrap_or(0.0);
            let latest = num("latest").unwrap_or(f64::MAX);
            let limit = p.get("limit").and_then(|v| v.parse::<usize>().ok()).unwrap_or(100);
            let inside: Vec<u32> = (2..=1200u32).rev().filter(|t| f64::from(*t) > oldest && f64::from(*t) < latest).collect();
            let msgs: Vec<Value> = inside.iter().take(limit).map(|t| json!({ "user": "U1", "ts": format!("{t}.000000"), "text": format!("m{t}") })).collect();
            ok(json!({ "ok": true, "has_more": inside.len() > limit, "messages": msgs }))
        }
        _ => ok(json!({ "ok": false, "error": "unknown_method" })),
    })
    .await;
    let (ctx, store) = context();
    ctx.set_cursor("slack.ts.C1", "1.000000");
    let c = slack(&f);
    c.run(ctx.clone()).await.unwrap();
    assert_eq!(ctx.cursor("slack.ts.C1").as_deref(), Some("1200.000000"));
    assert!(stored(&store, "C1:1200.000000").is_some());
    assert!(stored(&store, "C1:351.000000").is_some());
    assert!(stored(&store, "C1:350.000000").is_none(), "the first poll stops after its page budget");
    assert_eq!(ctx.cursor("slack.gap.C1").as_deref(), Some("1.000000 351.000000"));

    c.run(ctx.clone()).await.unwrap();
    for t in [2, 100, 350] {
        let m = stored(&store, &format!("C1:{t}.000000")).unwrap_or_else(|| panic!("{t} missing"));
        assert!(!m.read, "gap messages are newer than the old cursor, so unread");
    }
    assert_eq!(ctx.cursor("slack.gap.C1").as_deref(), Some(""));
}

/// The standard workspace, with `override_` answering first.
fn workspace_with(override_: impl Fn(&str, &Params) -> Option<Reply> + Send + Sync + 'static) -> impl Fn(&str, &Params) -> Reply + Send + Sync + 'static {
    let base = workspace();
    move |method, p| override_(method, p).unwrap_or_else(|| base(method, p))
}

#[tokio::test]
async fn reads_in_another_client_are_imported() {
    let marker = Arc::new(Mutex::new("100.000000".to_string()));
    let m = marker.clone();
    let f = fake(workspace_with(move |method, p| {
        (method == "conversations.info").then(|| ok(json!({ "ok": true, "channel": { "id": p.get("channel"), "last_read": m.lock().clone() } })))
    }))
    .await;
    let (ctx, store) = context();
    let c = slack(&f);
    c.run(ctx.clone()).await.unwrap();
    assert!(!stored(&store, "D1:101.000000").unwrap().read);

    *marker.lock() = "101.000000".into();
    c.poll_chan(&ctx, "D1").await.unwrap();
    assert!(stored(&store, "D1:101.000000").unwrap().read, "read in Slack, so read here");

    // Nothing unread: the marker is not asked for again.
    let asked = f.calls_to("conversations.info").len();
    c.poll_chan(&ctx, "D1").await.unwrap();
    assert_eq!(f.calls_to("conversations.info").len(), asked);
}

#[tokio::test]
async fn polling_finds_new_replies_in_older_threads() {
    let now = now_millis() / 1000;
    let parent = format!("{}.000100", now - 3600);
    let r1 = format!("{}.000100", now - 3500);
    let r2 = format!("{}.000100", now - 50);
    let newer = format!("{}.000100", now - 100);
    let round = Arc::new(Mutex::new(0));
    let (rd, p, a, b, n) = (round.clone(), parent.clone(), r1.clone(), r2.clone(), newer.clone());
    let f = fake(workspace_with(move |method, q| {
        if q.get("channel").map(String::as_str) != Some("C1") {
            return None;
        }
        let first = *rd.lock() == 0;
        match method {
            "conversations.history" if first => Some(ok(json!({ "ok": true, "has_more": false, "messages": [
                { "type": "message", "user": "UBOB", "ts": p, "text": "plan?", "thread_ts": p, "reply_count": 1, "latest_reply": a }
            ] }))),
            "conversations.history" => Some(ok(json!({ "ok": true, "has_more": false, "messages": [
                { "type": "message", "user": "UBOB", "ts": n, "text": "unrelated" }
            ] }))),
            "conversations.replies" => {
                let mut msgs = vec![
                    json!({ "type": "message", "user": "UBOB", "ts": p, "text": "plan?", "thread_ts": p, "reply_count": 2, "latest_reply": if first { a.clone() } else { b.clone() } }),
                    json!({ "type": "message", "user": "UALICE", "ts": a, "text": "draft one", "thread_ts": p }),
                ];
                if !first {
                    msgs.push(json!({ "type": "message", "user": "UALICE", "ts": b, "text": "draft two", "thread_ts": p }));
                }
                Some(ok(json!({ "ok": true, "has_more": false, "messages": msgs })))
            }
            _ => None,
        }
    }))
    .await;
    let (ctx, store) = context();
    let c = slack(&f);
    c.run(ctx.clone()).await.unwrap();
    assert!(stored(&store, &format!("C1:{r1}")).is_some());

    // The parent is no longer on the newest page, but its thread got a reply.
    *round.lock() = 1;
    c.poll_chan(&ctx, "C1").await.unwrap();
    let late = stored(&store, &format!("C1:{r2}")).expect("the new reply in the older thread is found");
    assert_eq!(birdsong_core::text::split_reply(&late.body), (Some("Bob: plan?"), "draft two"));
    assert!(!late.read);
    let last = f.calls_to("conversations.replies").pop().unwrap();
    assert_eq!(last.get("oldest"), Some(&r1), "only replies after the thread cursor are asked for");
    assert_eq!(ctx.cursor(&format!("slack.thread.C1.{parent}")), Some(r2));
}

#[tokio::test]
async fn own_reaction_echo_is_not_counted_twice() {
    let f = fake(workspace()).await;
    let (ctx, store) = context();
    let c = slack(&f);
    c.run(ctx.clone()).await.unwrap();
    *c.inner.socket_live.lock() = true;
    *c.inner.ctx.lock() = Some(ctx.clone());

    let general = conversation(&store, "C1");
    let parent = stored(&store, "C1:50.000000").unwrap();
    c.react(&general, &parent, "👍").await.unwrap();
    // The engine stores the reaction after the connector sent it.
    let mut r = parent.reactions.clone();
    r.push("👍".into());
    store.set_reactions("slack-acme", "C1:50.000000", &r).unwrap();

    // Slack echoes it over the socket: no second 👍.
    c.apply_event(&ctx, Event::Reaction { channel: "C1".into(), ts: "50.000000".into(), name: "+1".into(), user: "UME".into(), added: true }).await;
    assert_eq!(stored(&store, "C1:50.000000").unwrap().reactions, vec!["👀", "👍"]);
    // Someone else adds the same one: that one counts.
    c.apply_event(&ctx, Event::Reaction { channel: "C1".into(), ts: "50.000000".into(), name: "+1".into(), user: "UALICE".into(), added: true }).await;
    assert_eq!(stored(&store, "C1:50.000000").unwrap().reactions, vec!["👀", "👍", "👍"]);
    // The user's own reaction from another Slack client also counts.
    c.apply_event(&ctx, Event::Reaction { channel: "C1".into(), ts: "50.000000".into(), name: "fire".into(), user: "UME".into(), added: true }).await;
    assert_eq!(stored(&store, "C1:50.000000").unwrap().reactions, vec!["👀", "👍", "👍", "🔥"]);
}

#[tokio::test]
async fn reconnect_catch_up_reads_only_recent_conversations() {
    let f = fake(workspace()).await;
    let (ctx, _store) = context();
    let c = slack(&f);
    c.run(ctx.clone()).await.unwrap();
    // D1 is a DM; C1's newest message is from 1970, far outside the window.
    let before_d1 = f.calls_to("conversations.history").iter().filter(|p| p.get("channel").map(String::as_str) == Some("D1")).count();
    let before_c1 = f.calls_to("conversations.history").iter().filter(|p| p.get("channel").map(String::as_str) == Some("C1")).count();
    c.catch_up(&ctx).await.unwrap();
    let calls = f.calls_to("conversations.history");
    assert_eq!(calls.iter().filter(|p| p.get("channel").map(String::as_str) == Some("D1")).count(), before_d1 + 1);
    assert_eq!(calls.iter().filter(|p| p.get("channel").map(String::as_str) == Some("C1")).count(), before_c1, "the quiet channel waits for the safety pass");
    assert_eq!(ctx.cursor("slack.ts.D1").as_deref(), Some("101.000000"), "cursors are kept");
}
