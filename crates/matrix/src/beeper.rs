use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use birdsong_core::{Account, Attachment, ConnectorState, Context, Conversation, IncomingMessage, MailEnvelope, Message, now_millis, text};
use parking_lot::Mutex;
use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use reqwest::Method;
use serde_json::{Value, json};

use crate::{avatars, readstate};
use crate::transport::read_limited;

pub const KEYCHAIN_SERVICE: &str = "beeper-desktop-api";
pub const KEYCHAIN_ACCOUNT: &str = "beeper";
pub const DEFAULT_BASE_URL: &str = "http://localhost:23373";

const ID_UNSAFE: &AsciiSet = &CONTROLS.add(b' ').add(b'/').add(b'?').add(b'#').add(b'%').add(b'"').add(b'<').add(b'>').add(b'\\');
const MAX_BODY: usize = 64 * 1024 * 1024;
const FULL_MEMBERS: usize = 500;
/// Safety poll while the websocket is up. Events arrive over the socket and a
/// reconnect resyncs, so this only catches an event the socket dropped; each poll
/// also wakes Beeper Desktop for a 50-chat listing.
const LIVE_POLL: Duration = Duration::from_secs(300);
const EVENT_SETTLE: Duration = Duration::from_millis(120);
const MAX_SETTLE: Duration = Duration::from_millis(1500);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Feed {
    Up,
    Down,
    Chat(String),
    Messages(String, Vec<String>),
}

pub fn feed_event(frame: &str) -> Option<Feed> {
    let v: Value = serde_json::from_str(frame).ok()?;
    let chat = || s(&v, "chatID").filter(|c| !c.is_empty());
    match v.get("type")?.as_str()? {
        "ready" => Some(Feed::Up),
        "message.upserted" => {
            let ids = v.get("ids").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect());
            chat().map(|c| Feed::Messages(c, ids.unwrap_or_default()))
        }
        "chat.upserted" | "message.deleted" => chat().map(Feed::Chat),
        "error" => {
            tracing::warn!("Beeper events: {}", s(&v, "message").unwrap_or_default());
            None
        }
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BeeperUser {
    pub id: Option<String>,
    pub username: Option<String>,
    pub full_name: Option<String>,
    pub is_self: Option<bool>,
    pub img_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BeeperAccount {
    pub account_id: String,
    pub network: Option<String>,
    pub user: Option<BeeperUser>,
    pub status: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BeeperChat {
    pub id: String,
    pub account_id: Option<String>,
    pub network: Option<String>,
    pub title: Option<String>,
    pub kind: Option<String>,
    pub is_read_only: Option<bool>,
    pub last_activity: Option<String>,
    pub unread_count: Option<i64>,
    pub is_archived: Option<bool>,
    pub is_muted: Option<bool>,
    /// The user marked the chat unread by hand; its read state is not imported.
    pub is_marked_unread: Option<bool>,
    pub img_url: Option<String>,
    pub participants: Vec<BeeperUser>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct BeeperAttachment {
    pub id: Option<String>,
    pub kind: Option<String>,
    pub src_url: Option<String>,
    pub mime_type: Option<String>,
    pub file_name: Option<String>,
    pub file_size: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BeeperReaction {
    pub participant_id: Option<String>,
    pub reaction_key: Option<String>,
    pub emoji: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct BeeperMessage {
    pub id: String,
    pub chat_id: Option<String>,
    pub sender_id: Option<String>,
    pub sender_name: Option<String>,
    pub timestamp: Option<String>,
    pub text: Option<String>,
    pub is_sender: Option<bool>,
    pub is_unread: Option<bool>,
    /// `TEXT`, `IMAGE`, … or `REACTION`; reactions also come in `reactions`.
    pub kind: Option<String>,
    pub is_deleted: Option<bool>,
    pub is_hidden: Option<bool>,
    pub edited_timestamp: Option<String>,
    pub attachments: Vec<BeeperAttachment>,
    pub linked_message_id: Option<String>,
    pub reactions: Vec<BeeperReaction>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct BeeperList<T> {
    pub items: Vec<T>,
    pub has_more: Option<bool>,
    pub oldest_cursor: Option<String>,
    pub newest_cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BeeperSendResult {
    pub chat_id: Option<String>,
    pub pending_message_id: Option<String>,
}

fn s(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(Value::as_str).map(str::to_string)
}

fn b(v: &Value, k: &str) -> Option<bool> {
    v.get(k).and_then(Value::as_bool)
}

impl BeeperUser {
    pub fn from_json(v: &Value) -> Option<Self> {
        v.is_object().then(|| Self {
            id: s(v, "id"),
            username: s(v, "username"),
            full_name: s(v, "fullName"),
            is_self: b(v, "isSelf"),
            img_url: s(v, "imgURL"),
        })
    }
}

impl BeeperAccount {
    pub fn from_json(v: &Value) -> Option<Self> {
        Some(Self {
            account_id: s(v, "accountID")?,
            network: s(v, "network"),
            user: v.get("user").and_then(BeeperUser::from_json),
            status: s(v, "status"),
        })
    }
}

impl BeeperChat {
    pub fn from_json(v: &Value) -> Option<Self> {
        Some(Self {
            id: s(v, "id").filter(|i| !i.is_empty())?,
            account_id: s(v, "accountID"),
            network: s(v, "network"),
            title: s(v, "title"),
            kind: s(v, "type"),
            is_read_only: b(v, "isReadOnly"),
            last_activity: s(v, "lastActivity"),
            unread_count: v.get("unreadCount").and_then(Value::as_i64),
            is_archived: b(v, "isArchived"),
            is_muted: b(v, "isMuted"),
            is_marked_unread: b(v, "isMarkedUnread"),
            img_url: s(v, "imgURL"),
            participants: v
                .get("participants")
                .and_then(|p| p.get("items"))
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(BeeperUser::from_json).collect())
                .unwrap_or_default(),
        })
    }
}

impl BeeperAttachment {
    pub fn from_json(v: &Value) -> Option<Self> {
        v.is_object().then(|| Self {
            id: s(v, "id"),
            kind: s(v, "type"),
            src_url: s(v, "srcURL"),
            mime_type: s(v, "mimeType"),
            file_name: s(v, "fileName"),
            file_size: v.get("fileSize").and_then(Value::as_f64),
        })
    }
}

impl BeeperMessage {
    pub fn from_json(v: &Value) -> Option<Self> {
        Some(Self {
            id: s(v, "id").filter(|i| !i.is_empty())?,
            chat_id: s(v, "chatID"),
            sender_id: s(v, "senderID"),
            sender_name: s(v, "senderName"),
            timestamp: s(v, "timestamp"),
            text: s(v, "text"),
            is_sender: b(v, "isSender"),
            is_unread: b(v, "isUnread"),
            kind: s(v, "type"),
            is_deleted: b(v, "isDeleted"),
            is_hidden: b(v, "isHidden"),
            edited_timestamp: s(v, "editedTimestamp"),
            attachments: v
                .get("attachments")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(BeeperAttachment::from_json).collect())
                .unwrap_or_default(),
            linked_message_id: s(v, "linkedMessageID"),
            reactions: v
                .get("reactions")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter(|r| r.is_object())
                        .map(|r| BeeperReaction {
                            participant_id: s(r, "participantID"),
                            reaction_key: s(r, "reactionKey"),
                            emoji: b(r, "emoji"),
                        })
                        .collect()
                })
                .unwrap_or_default(),
        })
    }
}

impl<T> BeeperList<T> {
    pub fn from_json(v: &Value, item: impl Fn(&Value) -> Option<T>) -> Self {
        Self {
            items: v.get("items").and_then(Value::as_array).map(|a| a.iter().filter_map(item).collect()).unwrap_or_default(),
            has_more: b(v, "hasMore"),
            oldest_cursor: s(v, "oldestCursor"),
            newest_cursor: s(v, "newestCursor"),
        }
    }
}

pub fn keychain_token() -> Option<String> {
    keychain_token_for(KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT)
}

pub fn keychain_token_for(service: &str, account: &str) -> Option<String> {
    let data = security_framework::passwords::get_generic_password(service, account).ok()?;
    String::from_utf8(data).ok().map(|t| t.trim().to_string()).filter(|t| !t.is_empty())
}

pub fn save_token(token: &str) -> anyhow::Result<()> {
    let _ = security_framework::passwords::delete_generic_password(KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT);
    security_framework::passwords::set_generic_password(KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT, token.as_bytes())
        .map_err(|e| anyhow::anyhow!("could not save the Beeper token (keychain status {})", e.code()))
}

/// Deletes the saved Beeper token from the Keychain. Called when the Beeper account is removed.
pub fn delete_token() {
    let _ = security_framework::passwords::delete_generic_password(KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT);
}

pub(crate) fn encode_id(id: &str) -> String {
    utf8_percent_encode(id, ID_UNSAFE).to_string()
}

#[derive(Clone)]
pub struct BeeperClient {
    base_url: String,
    token: String,
    http: reqwest::Client,
}

impl std::fmt::Debug for BeeperClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BeeperClient").field("base_url", &self.base_url).finish_non_exhaustive()
    }
}

impl BeeperClient {
    pub fn new(base_url: &str, token: &str) -> Self {
        Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            token: token.to_string(),
            http: crate::transport::client(Duration::from_secs(60)),
        }
    }

    pub fn from_keychain() -> Option<Self> {
        keychain_token().map(|t| Self::new(DEFAULT_BASE_URL, &t))
    }

    /// Lets `media` fetch this client's attachments: the app draws them without a
    /// connector in hand.
    pub(crate) fn serve_media(&self) {
        crate::media::set_beeper(&self.base_url, &self.token);
    }

    pub async fn probe(token: &str) -> anyhow::Result<Vec<String>> {
        let accounts = Self::new(DEFAULT_BASE_URL, token).accounts().await?;
        Ok(accounts.into_iter().filter_map(|a| a.network).collect())
    }

    async fn request(&self, method: Method, path: &str, query: &[(&str, String)], body: Option<&Value>) -> anyhow::Result<Value> {
        let mut url = url::Url::parse(&format!("{}{path}", self.base_url)).map_err(|e| anyhow::anyhow!("bad URL: {e}"))?;
        if !query.is_empty() {
            let mut pairs = url.query_pairs_mut();
            for (k, v) in query {
                pairs.append_pair(k, v);
            }
        }
        let mut req = self.http.request(method, url).bearer_auth(&self.token);
        if let Some(b) = body {
            req = req.json(b);
        }
        let resp = req.send().await?;
        let status = resp.status().as_u16();
        let data = read_limited(resp, MAX_BODY).await?;
        if !(200..300).contains(&status) {
            let detail: String = String::from_utf8_lossy(&data).chars().take(200).collect();
            return Err(BeeperApiError { status, detail }.into());
        }
        if data.is_empty() {
            return Ok(Value::Null);
        }
        Ok(serde_json::from_slice(&data)?)
    }

    pub async fn events(&self, tx: &tokio::sync::mpsc::UnboundedSender<Feed>) -> anyhow::Result<()> {
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::{Message as Frame, client::IntoClientRequest};
        let url = format!("{}/v1/ws", self.base_url.replacen("http", "ws", 1));
        let mut req = url.into_client_request()?;
        req.headers_mut().insert("Authorization", format!("Bearer {}", self.token).parse()?);
        let (mut ws, _) = tokio::time::timeout(Duration::from_secs(10), tokio_tungstenite::connect_async(req)).await??;
        while let Some(frame) = ws.next().await {
            let text = match frame? {
                Frame::Text(t) => t,
                Frame::Close(_) => break,
                _ => continue,
            };
            let Some(event) = feed_event(&text) else { continue };
            if event == Feed::Up {
                let subscribe = json!({ "type": "subscriptions.set", "chatIDs": ["*"] }).to_string();
                ws.send(Frame::Text(subscribe.into())).await?;
            }
            if tx.send(event).is_err() {
                break;
            }
        }
        Ok(())
    }

    pub async fn accounts(&self) -> anyhow::Result<Vec<BeeperAccount>> {
        let v = self.request(Method::GET, "/v1/accounts", &[], None).await?;
        let list = v.as_array().ok_or_else(|| anyhow::anyhow!("unexpected Beeper accounts response"))?;
        Ok(list.iter().filter_map(BeeperAccount::from_json).collect())
    }

    pub async fn chats(&self, limit: usize, account_ids: &[String], cursor: Option<&str>) -> anyhow::Result<BeeperList<BeeperChat>> {
        let mut q = vec![("limit", limit.to_string())];
        if !account_ids.is_empty() {
            q.push(("accountIDs", account_ids.join(",")));
        }
        if let Some(c) = cursor {
            q.push(("cursor", c.to_string()));
        }
        let v = self.request(Method::GET, "/v1/chats", &q, None).await?;
        Ok(BeeperList::from_json(&v, BeeperChat::from_json))
    }

    pub async fn chat_with_members(&self, id: &str, max: usize) -> anyhow::Result<BeeperChat> {
        let v = self.request(Method::GET, &format!("/v1/chats/{}", encode_id(id)), &[("maxParticipantCount", max.to_string())], None).await?;
        BeeperChat::from_json(&v).ok_or_else(|| anyhow::anyhow!("unexpected Beeper chat response"))
    }

    pub async fn chat(&self, id: &str) -> anyhow::Result<BeeperChat> {
        let v = self.request(Method::GET, &format!("/v1/chats/{}", encode_id(id)), &[], None).await?;
        BeeperChat::from_json(&v).ok_or_else(|| anyhow::anyhow!("unexpected Beeper chat response"))
    }

    pub async fn messages(&self, chat_id: &str, cursor: Option<&str>, direction: Option<&str>) -> anyhow::Result<BeeperList<BeeperMessage>> {
        let mut q = Vec::new();
        if let Some(c) = cursor {
            q.push(("cursor", c.to_string()));
        }
        if let Some(d) = direction {
            q.push(("direction", d.to_string()));
        }
        let v = self.request(Method::GET, &format!("/v1/chats/{}/messages", encode_id(chat_id)), &q, None).await?;
        Ok(BeeperList::from_json(&v, BeeperMessage::from_json))
    }

    pub async fn send_unchecked(&self, chat_id: &str, text: &str, reply_to: Option<&str>) -> anyhow::Result<BeeperSendResult> {
        let mut body = json!({ "text": text });
        if let (Some(r), Some(o)) = (reply_to, body.as_object_mut()) {
            o.insert("replyToMessageID".into(), json!(r));
        }
        let v = self.request(Method::POST, &format!("/v1/chats/{}/messages", encode_id(chat_id)), &[], Some(&body)).await?;
        Ok(BeeperSendResult { chat_id: s(&v, "chatID"), pending_message_id: s(&v, "pendingMessageID") })
    }

    pub async fn send(&self, chat_id: &str, text: &str, reply_to: Option<&str>) -> anyhow::Result<BeeperSendResult> {
        self.send_unchecked(chat_id, text, reply_to).await
    }

    pub async fn react(&self, chat_id: &str, message_id: &str, emoji: &str) -> anyhow::Result<()> {
        let path = format!("/v1/chats/{}/messages/{}/reactions", encode_id(chat_id), encode_id(message_id));
        self.request(Method::POST, &path, &[], Some(&json!({ "reactionKey": emoji }))).await?;
        Ok(())
    }

    pub async fn send_file(&self, chat_id: &str, path: &std::path::Path, caption: Option<&str>) -> anyhow::Result<()> {
        use base64::Engine as _;
        let bytes = tokio::fs::read(path).await?;
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
        let content = base64::engine::general_purpose::STANDARD.encode(&bytes);
        let up = self
            .request(Method::POST, "/v1/assets/upload/base64", &[], Some(&json!({ "content": content, "fileName": name })))
            .await?;
        if let Some(e) = up.get("error").and_then(Value::as_str) {
            anyhow::bail!("Beeper couldn't take the file: {e}");
        }
        let upload = s(&up, "uploadID").ok_or_else(|| anyhow::anyhow!("Beeper didn't return an upload ID"))?;
        let mut body = json!({ "attachment": { "uploadID": upload } });
        if let (Some(t), Some(o)) = (caption.filter(|t| !t.is_empty()), body.as_object_mut()) {
            o.insert("text".into(), json!(t));
        }
        self.request(Method::POST, &format!("/v1/chats/{}/messages", encode_id(chat_id)), &[], Some(&body)).await?;
        Ok(())
    }

    pub async fn mark_read(&self, chat_id: &str) -> anyhow::Result<()> {
        self.request(Method::POST, &format!("/v1/chats/{}/read", encode_id(chat_id)), &[], None).await?;
        Ok(())
    }
}

/// A non-2xx reply from the Beeper Desktop API.
#[derive(Debug)]
pub struct BeeperApiError {
    pub status: u16,
    pub detail: String,
}

impl std::fmt::Display for BeeperApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Beeper API {}: {}", self.status, self.detail)
    }
}

impl std::error::Error for BeeperApiError {}

/// True when the API refused the request itself (a stale cursor), not when it
/// failed for a passing reason: a timeout, a 5xx, rate limiting or a bad token.
fn cursor_rejected(e: &anyhow::Error) -> bool {
    e.downcast_ref::<BeeperApiError>()
        .is_some_and(|a| (400..500).contains(&a.status) && !matches!(a.status, 401 | 403 | 408 | 429))
}

pub fn capitalized(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut start = true;
    for c in s.chars() {
        if c.is_whitespace() {
            start = true;
            out.push(c);
        } else if start {
            out.extend(c.to_uppercase());
            start = false;
        } else {
            out.extend(c.to_lowercase());
        }
    }
    out
}

pub fn parse_time(s: Option<&str>) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(s?).ok().map(|d| d.timestamp_millis())
}

pub fn avatar_url(raw: Option<&str>) -> Option<String> {
    let raw = raw.filter(|r| !r.is_empty())?;
    if raw.starts_with('/') {
        return url::Url::from_file_path(raw).ok().map(|u| u.to_string());
    }
    url::Url::parse(raw).ok().map(|u| u.to_string())
}

pub fn chat_title(chat: &BeeperChat, label: &str) -> String {
    let network = capitalized(chat.network.as_deref().unwrap_or(label));
    match &chat.title {
        Some(t) => format!("{network} · {t}"),
        None => network,
    }
}

pub struct Converted {
    pub message: IncomingMessage,
    pub repair: Option<String>,
    pub reactions: Vec<String>,
}

pub fn convert(msg: &BeeperMessage, chat: &BeeperChat, page: &[BeeperMessage], account: &Account) -> Option<Converted> {
    // Hidden and deleted messages are not shown; a reaction is a message of its
    // own in the API but is shown on its target, from that message's `reactions`.
    if msg.is_hidden == Some(true) || msg.is_deleted == Some(true) || msg.kind.as_deref() == Some("REACTION") {
        return None;
    }
    let raw = msg.text.as_deref().unwrap_or("");
    if raw.is_empty() && msg.attachments.is_empty() {
        return None;
    }
    let mut body = text::plain(raw);
    if let Some(linked) = &msg.linked_message_id
        && let Some(original) = page.iter().find(|m| &m.id == linked)
        && let Some(quoted) = &original.text
    {
        let who = if original.is_sender.unwrap_or(false) { "You" } else { original.sender_name.as_deref().unwrap_or("?") };
        body = text::with_reply(&body, who, quoted);
    }
    let repair = (body != raw).then(|| body.clone());
    let participants: Vec<String> = [
        msg.sender_name.clone().or_else(|| msg.sender_id.clone()).unwrap_or_default(),
        account.self_handle.clone(),
    ]
    .into_iter()
    .filter(|p| !p.is_empty())
    .collect();
    let attachments = msg
        .attachments
        .iter()
        .map(|a| Attachment {
            filename: a.file_name.clone().or_else(|| a.id.clone()).unwrap_or_else(|| "attachment".into()),
            mime_type: a.mime_type.clone().unwrap_or_else(|| "application/octet-stream".into()),
            size: a.file_size.filter(|f| f.is_finite()).map_or(0, |f| f as i64),
            url: a.src_url.clone(),
            key: None,
            iv: None,
        })
        .collect();
    let reactions = msg
        .reactions
        .iter()
        .filter_map(|r| {
            let key = r.reaction_key.as_deref().filter(|k| !k.is_empty())?;
            Some(if r.emoji == Some(false) { format!(":{key}:") } else { key.to_string() })
        })
        .collect();
    Some(Converted {
        message: IncomingMessage {
            external_id: msg.id.clone(),
            thread_key: chat.id.clone(),
            thread_title: chat_title(chat, &account.label),
            participants,
            sender_name: msg.sender_name.clone().unwrap_or_else(|| "Unknown".into()),
            sender_handle: msg.sender_id.clone().unwrap_or_default(),
            sent_at: parse_time(msg.timestamp.as_deref()).unwrap_or_else(now_millis),
            subject: None,
            body,
            outbound: msg.is_sender.unwrap_or(false),
            read: !msg.is_unread.unwrap_or(false),
            attachments,
            html: None,
        },
        repair,
        reactions,
    })
}

fn stored(ctx: &Context, account_id: &str, message_id: &str) -> bool {
    ctx.store.message(&birdsong_core::Store::identifier(&[account_id, message_id])).ok().flatten().is_some()
}

fn with_quoted_originals(ctx: &Context, account: &Account, page: &[BeeperMessage]) -> Vec<BeeperMessage> {
    let mut lookup = page.to_vec();
    for m in page {
        let Some(linked) = &m.linked_message_id else { continue };
        if lookup.iter().any(|x| &x.id == linked) {
            continue;
        }
        let Ok(Some(original)) = ctx.store.message(&birdsong_core::Store::identifier(&[&account.id, linked])) else { continue };
        lookup.push(BeeperMessage {
            id: linked.clone(),
            text: Some(text::split_reply(&original.body).1.to_string()),
            is_sender: Some(original.outbound),
            sender_name: Some(original.sender_name),
            ..Default::default()
        });
    }
    lookup
}

pub fn deliver_page(ctx: &Context, chat: &BeeperChat, page: &[BeeperMessage], account: &Account, repair: bool) -> anyhow::Result<()> {
    let lookup = with_quoted_originals(ctx, account, page);
    let converted: Vec<Converted> = page.iter().filter_map(|m| convert(m, chat, &lookup, account)).collect();
    // A message deleted (unsent) after it was stored goes, as a Matrix redaction does.
    for m in page.iter().filter(|m| m.is_deleted == Some(true)) {
        ctx.redact(&m.id);
    }
    let edited: HashSet<&str> = page.iter().filter(|m| m.edited_timestamp.is_some()).map(|m| m.id.as_str()).collect();
    for c in &converted {
        let id = c.message.external_id.as_str();
        if edited.contains(id) {
            ctx.amend(id, &c.message.body);
        } else if repair && let Some(body) = &c.repair {
            ctx.amend(id, body);
        }
    }
    let batch: Vec<IncomingMessage> = converted.iter().map(|c| c.message.clone()).collect();
    ctx.try_deliver_batch(&batch)?;
    for c in &converted {
        ctx.react(&c.message.external_id, &c.reactions);
    }
    Ok(())
}

fn register_avatars(chat: &BeeperChat) {
    for u in &chat.participants {
        if let (Some(id), Some(url)) = (&u.id, avatar_url(u.img_url.as_deref())) {
            avatars::register(id, &url, None);
        }
    }
    let chat_image = avatar_url(chat.img_url.as_deref()).or_else(|| {
        if chat.kind.as_deref() == Some("single") {
            chat.participants.iter().find(|p| p.is_self != Some(true)).and_then(|p| avatar_url(p.img_url.as_deref()))
        } else {
            None
        }
    });
    if let Some(url) = chat_image {
        avatars::register(&chat.id, &url, None);
    }
}

/// Most pages one chat may read per poll when catching up from its cursor.
/// A longer gap goes on from the saved cursor at the next poll.
const MAX_POLL_PAGES: usize = 5;

/// What one `catch_up` read.
struct CaughtUp {
    seen: HashSet<String>,
    /// The page cap stopped the read with pages still left after the cursor.
    more: bool,
}

/// Marks a chat's stored messages read when Beeper reports it has no unread
/// messages, after the user read it on another device. No receipt is sent.
///
/// Only messages up to the chat's last activity count, and none from
/// `unread_from` on: the earliest message this poll read that Beeper itself
/// still calls unread, which arrived after the chat list was taken. A chat
/// marked unread by hand, or without a last activity, is left alone.
pub(crate) fn import_read(ctx: &Context, chat: &BeeperChat, unread_from: Option<i64>) {
    if chat.unread_count != Some(0) || chat.is_marked_unread == Some(true) {
        return;
    }
    let Some(mut until) = parse_time(chat.last_activity.as_deref()) else { return };
    if let Some(first_unread) = unread_from {
        until = until.min(first_unread.saturating_sub(1));
    }
    readstate::mark_read_until(ctx, &chat.id, until);
}

/// The earliest inbound message of a page that Beeper reports unread.
fn first_unread(page: &[BeeperMessage]) -> Option<i64> {
    page.iter()
        .filter(|m| m.is_unread == Some(true) && m.is_sender != Some(true))
        .filter_map(|m| parse_time(m.timestamp.as_deref()))
        .min()
}

fn cursor_key(chat_id: &str) -> String {
    format!("beeper.cursor.{chat_id}")
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub struct BeeperConnector {
    inner: Arc<BeeperInner>,
}

struct BeeperInner {
    account: Account,
    client: BeeperClient,
    poll_interval: Duration,
    backfill_chats: usize,
    last_activity: Mutex<HashMap<String, Activity>>,
    chats: Mutex<HashMap<String, BeeperChat>>,
    people: Mutex<HashMap<String, HashSet<String>>>,
    ctx: Mutex<Option<Context>>,
    poll_failing: AtomicBool,
    /// Per chat, the earliest message read since its last read-state import that
    /// Beeper reports unread (see `import_read`).
    unread_from: Mutex<HashMap<String, i64>>,
}

type Activity = (Option<String>, Option<i64>);

fn activity(chat: &BeeperChat) -> Activity {
    (chat.last_activity.clone(), chat.unread_count)
}

#[derive(Default)]
struct ChatWork {
    meta: bool,
    messages: bool,
    unknown: bool,
    ids: HashSet<String>,
}

fn collect_work(events: Vec<Feed>, live: &mut bool, resync: &mut bool) -> HashMap<String, ChatWork> {
    let mut work: HashMap<String, ChatWork> = HashMap::new();
    for ev in events {
        match ev {
            Feed::Up => {
                *live = true;
                *resync = true;
            }
            Feed::Down => *live = false,
            Feed::Chat(id) => work.entry(id).or_default().meta = true,
            Feed::Messages(id, ids) => {
                let w = work.entry(id).or_default();
                w.messages = true;
                w.unknown |= ids.is_empty();
                w.ids.extend(ids);
            }
        }
    }
    work
}

impl BeeperConnector {
    async fn deliver(&self, conversation: &Conversation, body: &str, reply_to: Option<&str>) -> anyhow::Result<()> {
        self.inner.client.send(&conversation.external_id, body, reply_to).await?;
        let inner = self.inner.clone();
        let chat = conversation.external_id.clone();
        let body = body.to_string();
        tokio::spawn(async move { inner.refresh(&chat, &body).await });
        Ok(())
    }

    pub fn new(account: Account, client: BeeperClient) -> Self {
        Self::with_options(account, client, Duration::from_secs(20), 50)
    }

    pub fn with_options(account: Account, client: BeeperClient, poll_interval: Duration, backfill_chats: usize) -> Self {
        Self {
            inner: Arc::new(BeeperInner {
                account,
                client,
                poll_interval,
                backfill_chats,
                last_activity: Mutex::new(HashMap::new()),
                chats: Mutex::new(HashMap::new()),
                people: Mutex::new(HashMap::new()),
                ctx: Mutex::new(None),
                poll_failing: AtomicBool::new(false),
                unread_from: Mutex::new(HashMap::new()),
            }),
        }
    }

    pub fn client(&self) -> &BeeperClient {
        &self.inner.client
    }

    #[cfg(test)]
    pub(crate) async fn apply_events(&self, ctx: &Context, events: Vec<Feed>) {
        let (mut live, mut resync) = (false, false);
        let work = collect_work(events, &mut live, &mut resync);
        if resync {
            self.inner.poll_once(ctx).await;
        }
        for (id, w) in work {
            self.inner.apply(ctx, &id, w).await;
        }
    }

    #[cfg(test)]
    pub(crate) async fn poll(&self, ctx: &Context) {
        self.inner.poll_once(ctx).await;
    }
}

impl BeeperInner {
    async fn backfill(&self, ctx: &Context) -> anyhow::Result<()> {
        let chats = self.client.chats(self.backfill_chats, &[], None).await?;
        self.remember_chats(&chats.items);
        for chat in &chats.items {
            // One bad chat must not stop the rest; it stays out of
            // `last_activity`, so the next poll tries it again.
            if let Err(e) = self.backfill_chat(ctx, chat).await {
                tracing::warn!(chat = %chat.id, "Beeper backfill skipped a chat: {e:#}");
            }
        }
        avatars::persist();
        Ok(())
    }

    async fn backfill_chat(&self, ctx: &Context, chat: &BeeperChat) -> anyhow::Result<()> {
        let key = cursor_key(&chat.id);
        let page = self.client.messages(&chat.id, None, None).await?;
        let mut gap_open = false;
        if ctx.cursor(&key).is_some() && !self.reaches_stored(ctx, &page) {
            gap_open = self.catch_up(ctx, chat).await?.is_some_and(|c| c.more);
        }
        self.register_people(chat, &page.items).await;
        self.store_page(ctx, chat, &page.items, true)?;
        // While the gap is open the cursor stays inside it and the chat stays out
        // of `last_activity`, so the next poll reads on from there.
        if gap_open {
            return Ok(());
        }
        if let Some(c) = &page.newest_cursor {
            ctx.set_cursor(&key, c);
        }
        self.import_read(ctx, chat);
        self.last_activity.lock().insert(chat.id.clone(), activity(chat));
        Ok(())
    }

    /// `deliver_page`, noting the earliest message Beeper still reports unread.
    fn store_page(&self, ctx: &Context, chat: &BeeperChat, page: &[BeeperMessage], repair: bool) -> anyhow::Result<()> {
        deliver_page(ctx, chat, page, &self.account, repair)?;
        if let Some(at) = first_unread(page) {
            let mut from = self.unread_from.lock();
            let slot = from.entry(chat.id.clone()).or_insert(at);
            *slot = (*slot).min(at);
        }
        Ok(())
    }

    fn import_read(&self, ctx: &Context, chat: &BeeperChat) {
        let unread_from = self.unread_from.lock().remove(&chat.id);
        import_read(ctx, chat, unread_from);
    }

    fn reaches_stored(&self, ctx: &Context, page: &BeeperList<BeeperMessage>) -> bool {
        if page.has_more == Some(false) {
            return true;
        }
        let oldest = page.items.iter().min_by_key(|m| parse_time(m.timestamp.as_deref()).unwrap_or(i64::MAX));
        oldest.is_some_and(|m| stored(ctx, &self.account.id, &m.id))
    }

    fn remember_chats(&self, chats: &[BeeperChat]) {
        let mut cache = self.chats.lock();
        for c in chats {
            cache.insert(c.id.clone(), c.clone());
        }
    }

    async fn latest(&self, ctx: &Context, chat: &BeeperChat) -> anyhow::Result<()> {
        let page = self.client.messages(&chat.id, None, None).await?;
        self.register_people(chat, &page.items).await;
        self.store_page(ctx, chat, &page.items, false)?;
        if let Some(c) = &page.newest_cursor {
            ctx.set_cursor(&cursor_key(&chat.id), c);
        }
        Ok(())
    }

    /// Pages forward from the saved cursor (at most `MAX_POLL_PAGES` pages) and
    /// saves the new cursor once each page is stored. Without a saved cursor it
    /// reads the latest page. Only a cursor the API rejects (a 4xx) falls back to
    /// the latest page; any other failure keeps the cursor for the next poll.
    async fn catch_up(&self, ctx: &Context, chat: &BeeperChat) -> anyhow::Result<Option<CaughtUp>> {
        let key = cursor_key(&chat.id);
        let mut seen = HashSet::new();
        let mut more = false;
        let Some(mut cursor) = ctx.cursor(&key) else {
            self.latest(ctx, chat).await?;
            return Ok(None);
        };
        for _ in 0..MAX_POLL_PAGES {
            let page = match self.client.messages(&chat.id, Some(&cursor), Some("after")).await {
                Ok(p) => p,
                Err(e) if cursor_rejected(&e) => {
                    tracing::debug!(chat = %chat.id, "Beeper cursor rejected, reading the latest page: {e:#}");
                    self.latest(ctx, chat).await?;
                    return Ok(None);
                }
                Err(e) => return Err(e),
            };
            self.register_people(chat, &page.items).await;
            self.store_page(ctx, chat, &page.items, false)?;
            seen.extend(page.items.iter().map(|m| m.id.clone()));
            let next = page.newest_cursor.filter(|n| *n != cursor);
            if let Some(n) = &next {
                ctx.set_cursor(&key, n);
            }
            match next {
                Some(n) if page.has_more == Some(true) => {
                    cursor = n;
                    more = true;
                }
                _ => {
                    more = false;
                    break;
                }
            }
        }
        Ok(Some(CaughtUp { seen, more }))
    }

    async fn apply(&self, ctx: &Context, chat_id: &str, work: ChatWork) {
        let cached = self.chats.lock().get(chat_id).cloned();
        let chat = match (&cached, work.meta) {
            (Some(c), false) => c.clone(),
            _ => match self.client.chat(chat_id).await {
                Ok(c) => {
                    self.remember_chats(std::slice::from_ref(&c));
                    c
                }
                Err(_) => return,
            },
        };
        let retitled = cached.as_ref().is_some_and(|c| c.title != chat.title);
        let known = self.last_activity.lock().get(chat_id).cloned();
        if !work.messages && !retitled && known.as_ref() == Some(&activity(&chat)) {
            return;
        }
        let done = async {
            let Some(caught) = self.catch_up(ctx, &chat).await? else { return anyhow::Ok(true) };
            // With a gap still open, jumping to the latest page would move the cursor past it.
            if caught.more {
                return Ok(false);
            }
            let unseen = work.messages && (work.unknown || work.ids.iter().any(|id| !caught.seen.contains(id)));
            if retitled || unseen {
                self.latest(ctx, &chat).await?;
            }
            Ok(true)
        }
        .await;
        if matches!(done, Ok(true)) {
            self.import_read(ctx, &chat);
            self.last_activity.lock().insert(chat_id.to_string(), activity(&chat));
        }
        avatars::persist();
    }

    async fn poll_once(&self, ctx: &Context) {
        let chats = match self.client.chats(self.backfill_chats, &[], None).await {
            Ok(c) => c,
            Err(e) => {
                self.poll_failing.store(true, Ordering::SeqCst);
                ctx.status(ConnectorState::Error, Some(format!("Beeper Desktop is unreachable: {e:#}")));
                return;
            }
        };
        if self.poll_failing.swap(false, Ordering::SeqCst) {
            ctx.status(ConnectorState::Live, None);
        }
        self.remember_chats(&chats.items);
        for chat in &chats.items {
            let now = activity(chat);
            if self.last_activity.lock().get(&chat.id) == Some(&now) {
                continue;
            }
            match self.catch_up(ctx, chat).await {
                // A gap still open stays out of `last_activity`, so the next poll reads on.
                Ok(Some(CaughtUp { more: true, .. })) | Err(_) => {}
                Ok(_) => {
                    self.import_read(ctx, chat);
                    self.last_activity.lock().insert(chat.id.clone(), now);
                }
            }
        }
        avatars::persist();
    }

    async fn register_people(&self, chat: &BeeperChat, page: &[BeeperMessage]) {
        register_avatars(chat);
        let missing: Vec<String> = {
            let known = self.people.lock();
            let cached = known.get(&chat.id);
            let listed = |id: &str| {
                chat.participants.iter().any(|p| p.id.as_deref() == Some(id)) || cached.is_some_and(|c| c.contains(id))
            };
            page.iter()
                .filter(|m| m.is_sender != Some(true))
                .filter_map(|m| m.sender_id.clone())
                .filter(|id| !listed(id))
                .collect()
        };
        if missing.is_empty() {
            return;
        }
        if let Ok(full) = self.client.chat_with_members(&chat.id, FULL_MEMBERS).await {
            register_avatars(&full);
            let mut known = self.people.lock();
            let entry = known.entry(chat.id.clone()).or_default();
            entry.extend(full.participants.iter().filter_map(|p| p.id.clone()));
            entry.extend(missing);
        }
    }

    fn listen(self: &Arc<Self>) -> (tokio::sync::mpsc::UnboundedReceiver<Feed>, tokio::task::JoinHandle<()>) {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let client = self.client.clone();
        let task = tokio::spawn(async move {
            let mut backoff = Duration::from_secs(1);
            loop {
                let started = std::time::Instant::now();
                if let Err(e) = client.events(&tx).await {
                    tracing::debug!("Beeper events closed: {e:#}");
                }
                if tx.send(Feed::Down).is_err() {
                    return;
                }
                if started.elapsed() > Duration::from_secs(60) {
                    backoff = Duration::from_secs(1);
                }
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(30));
            }
        });
        (rx, task)
    }

    async fn refresh(&self, chat_id: &str, expecting: &str) {
        let Some(ctx) = self.ctx.lock().clone() else { return };
        let prefix: String = expecting.chars().take(40).collect();
        for delay in [400u64, 1000, 2000, 4000] {
            tokio::time::sleep(Duration::from_millis(delay)).await;
            let (Ok(chat), Ok(page)) = (self.client.chat(chat_id).await, self.client.messages(chat_id, None, None).await) else {
                continue;
            };
            if deliver_page(&ctx, &chat, &page.items, &self.account, false).is_ok() {
                self.last_activity.lock().insert(chat_id.to_string(), activity(&chat));
            }
            if page.items.iter().any(|m| m.is_sender == Some(true) && m.text.as_deref().unwrap_or("").contains(&prefix)) {
                return;
            }
        }
    }
}

#[async_trait]
impl birdsong_core::Connector for BeeperConnector {
    fn account(&self) -> &Account {
        &self.inner.account
    }

    async fn run(&self, ctx: Context) -> anyhow::Result<()> {
        *self.inner.ctx.lock() = Some(ctx.clone());
        ctx.status(ConnectorState::Connecting, None);
        self.inner.backfill(&ctx).await?;
        ctx.status(ConnectorState::Live, None);
        if self.inner.poll_interval.is_zero() {
            return Ok(());
        }
        let (mut feed, task) = self.inner.listen();
        let _stop = AbortOnDrop(task);
        let mut live = false;
        loop {
            let wait = if live { LIVE_POLL } else { self.inner.poll_interval };
            let first = tokio::select! {
                ev = feed.recv() => ev,
                _ = tokio::time::sleep(wait) => {
                    self.inner.poll_once(&ctx).await;
                    continue;
                }
            };
            let Some(first) = first else { anyhow::bail!("Beeper event feed stopped") };
            let mut events = vec![first];
            let settling = tokio::time::Instant::now();
            loop {
                tokio::time::sleep(EVENT_SETTLE).await;
                let before = events.len();
                while let Ok(ev) = feed.try_recv() {
                    events.push(ev);
                }
                if events.len() == before || settling.elapsed() >= MAX_SETTLE {
                    break;
                }
            }
            let mut resync = false;
            let work = collect_work(events, &mut live, &mut resync);
            if resync {
                self.inner.poll_once(&ctx).await;
            }
            for (id, w) in work {
                self.inner.apply(&ctx, &id, w).await;
            }
        }
    }

    async fn send(&self, conversation: &Conversation, body: &str, _envelope: Option<&MailEnvelope>) -> anyhow::Result<()> {
        self.deliver(conversation, body, None).await
    }

    async fn reply(&self, conversation: &Conversation, body: &str, to: &Message) -> anyhow::Result<()> {
        self.deliver(conversation, body, Some(&to.external_id)).await
    }

    fn threads_replies(&self) -> bool {
        true
    }

    fn supports_reactions(&self) -> bool {
        true
    }

    async fn react(&self, conversation: &Conversation, to: &Message, emoji: &str) -> anyhow::Result<()> {
        self.inner.client.react(&conversation.external_id, &to.external_id, emoji).await
    }

    async fn send_file(&self, conversation: &Conversation, path: &std::path::Path, caption: Option<&str>) -> anyhow::Result<()> {
        self.inner.client.send_file(&conversation.external_id, path, caption).await?;
        let inner = self.inner.clone();
        let chat = conversation.external_id.clone();
        let body = caption.filter(|c| !c.is_empty()).unwrap_or("\u{0}").to_string();
        tokio::spawn(async move { inner.refresh(&chat, &body).await });
        Ok(())
    }

    async fn mark_read(&self, conversation: &Conversation) -> anyhow::Result<()> {
        self.inner.client.mark_read(&conversation.external_id).await
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}
