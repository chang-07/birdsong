//! Graph JSON shapes for chats and chat messages, and their mapping to
//! Birdsong's `IncomingMessage`.

use std::sync::LazyLock;

use birdsong_core::{Attachment, IncomingMessage, Millis, text};
use regex::Regex;
use serde::{Deserialize, Deserializer};

/// Graph sends `null` for some empty collections; treat it as empty.
fn nullable<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Me {
    pub id: String,
    pub display_name: Option<String>,
    pub mail: Option<String>,
    pub user_principal_name: Option<String>,
}

impl Me {
    /// The address shown for the account: `mail`, else the sign-in name.
    pub fn address(&self) -> String {
        self.mail
            .clone()
            .filter(|m| !m.is_empty())
            .or_else(|| self.user_principal_name.clone())
            .unwrap_or_default()
            .to_lowercase()
    }
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct Member {
    pub user_id: Option<String>,
    pub display_name: Option<String>,
    pub email: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct Preview {
    pub id: Option<String>,
    pub created_date_time: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct Viewpoint {
    pub last_message_read_date_time: Option<String>,
    pub is_hidden: Option<bool>,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct Chat {
    pub id: String,
    pub topic: Option<String>,
    pub chat_type: Option<String>,
    pub tenant_id: Option<String>,
    pub last_updated_date_time: Option<String>,
    #[serde(deserialize_with = "nullable")]
    pub members: Vec<Member>,
    pub last_message_preview: Option<Preview>,
    pub viewpoint: Option<Viewpoint>,
}

impl Chat {
    /// Changes whenever a message arrives or the chat itself changes.
    pub fn activity(&self) -> String {
        let preview = self.last_message_preview.as_ref();
        format!(
            "{}|{}|{}",
            self.last_updated_date_time.as_deref().unwrap_or(""),
            preview.and_then(|p| p.id.as_deref()).unwrap_or(""),
            preview.and_then(|p| p.created_date_time.as_deref()).unwrap_or("")
        )
    }

    fn others<'a>(&'a self, self_id: &'a str) -> impl Iterator<Item = &'a Member> + 'a {
        self.members.iter().filter(move |m| m.user_id.as_deref() != Some(self_id))
    }

    /// The topic, else the other members' names, else the chat kind.
    pub fn title(&self, self_id: &str) -> String {
        if let Some(t) = self.topic.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
            return t.to_string();
        }
        let names: Vec<&str> = self
            .others(self_id)
            .filter_map(|m| m.display_name.as_deref().or(m.email.as_deref()))
            .filter(|n| !n.is_empty())
            .collect();
        match names.len() {
            0 => match self.chat_type.as_deref() {
                Some("meeting") => "Teams meeting".into(),
                Some("group") => "Teams group chat".into(),
                _ => "Teams chat".into(),
            },
            1..=4 => names.join(", "),
            n => format!("{}, and {} others", names.iter().take(3).copied().collect::<Vec<_>>().join(", "), n - 3),
        }
    }

    pub fn participants(&self) -> Vec<String> {
        self.members
            .iter()
            .filter_map(|m| m.display_name.clone().or_else(|| m.email.clone()))
            .filter(|n| !n.is_empty())
            .collect()
    }

    /// The time up to which the user read the chat, in any client.
    pub fn read_until(&self) -> Option<Millis> {
        parse_time(self.viewpoint.as_ref()?.last_message_read_date_time.as_deref())
    }
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct Identity {
    pub id: Option<String>,
    pub display_name: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct From {
    pub user: Option<Identity>,
    pub application: Option<Identity>,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct Body {
    pub content_type: Option<String>,
    pub content: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct GraphAttachment {
    pub id: Option<String>,
    pub content_type: Option<String>,
    pub content_url: Option<String>,
    pub content: Option<String>,
    pub name: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct Reaction {
    pub reaction_type: Option<String>,
    pub display_name: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct ChatMessage {
    pub id: String,
    pub chat_id: Option<String>,
    pub message_type: Option<String>,
    pub created_date_time: Option<String>,
    pub last_modified_date_time: Option<String>,
    pub last_edited_date_time: Option<String>,
    pub deleted_date_time: Option<String>,
    pub from: Option<From>,
    pub body: Option<Body>,
    #[serde(deserialize_with = "nullable")]
    pub attachments: Vec<GraphAttachment>,
    #[serde(deserialize_with = "nullable")]
    pub reactions: Vec<Reaction>,
}

pub fn parse_time(s: Option<&str>) -> Option<Millis> {
    chrono::DateTime::parse_from_rfc3339(s?).ok().map(|d| d.timestamp_millis())
}

/// File hosts a Teams file attachment may point at.
const FILE_HOSTS: &[&str] = &["sharepoint.com", "sharepoint.us", "onedrive.com", "1drv.ms", "graph.microsoft.com", "graph.microsoft.us"];

/// True for an https link to SharePoint, OneDrive or Graph. Anything else
/// (file:, http:, other hosts) came from message content we do not trust.
pub fn safe_content_url(raw: &str) -> bool {
    let Ok(u) = url::Url::parse(raw) else { return false };
    let Some(host) = u.host_str().map(str::to_ascii_lowercase) else { return false };
    u.scheme() == "https"
        && u.username().is_empty()
        && u.password().is_none()
        && FILE_HOSTS.iter().any(|h| host == *h || host.ends_with(&format!(".{h}")))
}

/// Teams message ids are only unique inside a chat, so the stored id carries both.
pub fn external_id(chat_id: &str, message_id: &str) -> String {
    format!("{chat_id}/{message_id}")
}

static EMOJI: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r#"(?is)<emoji\b[^>]*?\balt="([^"]*)"[^>]*>(?:\s*</emoji>)?"#).ok());
static IMG: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"(?is)<img\b[^>]*>").ok());
static BLOCK_END: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"(?i)</(div|li|tr|h[1-6])\s*>").ok());

/// Teams HTML to plain text: emoji become their characters, inline images a
/// marker, and the mail crate's converter does the rest.
pub fn html_to_text(html: &str) -> String {
    let mut s = html.to_string();
    if let Some(re) = EMOJI.as_ref() {
        s = re.replace_all(&s, "$1").into_owned();
    }
    if let Some(re) = IMG.as_ref() {
        s = re.replace_all(&s, "[image]").into_owned();
    }
    if let Some(re) = BLOCK_END.as_ref() {
        s = re.replace_all(&s, "\n").into_owned();
    }
    birdsong_mail::mime::html_to_text(&s)
}

pub fn reaction_emoji(kind: &str) -> String {
    match kind {
        "like" => "👍".into(),
        "heart" => "❤️".into(),
        "laugh" => "😆".into(),
        "surprised" => "😮".into(),
        "sad" => "😢".into(),
        "angry" => "😡".into(),
        k if !k.is_ascii() => k.into(),
        k => format!(":{k}:"),
    }
}

/// What one Graph message means for the local store.
#[derive(Debug, Clone)]
pub enum Mapped {
    Message { message: Box<IncomingMessage>, edited: bool, reactions: Vec<String> },
    Deleted(String),
    Skip,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct QuotedReference {
    message_preview: Option<String>,
    message_sender: Option<From>,
}

fn sender_name(from: Option<&From>) -> Option<String> {
    let from = from?;
    from.user.as_ref().or(from.application.as_ref())?.display_name.clone().filter(|n| !n.is_empty())
}

pub fn map_message(msg: &ChatMessage, chat: &Chat, self_id: &str, self_name: &str) -> Mapped {
    let chat_id = msg.chat_id.as_deref().filter(|c| !c.is_empty()).unwrap_or(&chat.id);
    let external = external_id(chat_id, &msg.id);
    if msg.deleted_date_time.is_some() {
        return Mapped::Deleted(external);
    }
    if msg.message_type.as_deref().is_some_and(|t| t != "message") {
        return Mapped::Skip;
    }
    let raw = msg.body.as_ref().and_then(|b| b.content.as_deref()).unwrap_or("");
    let is_html = msg.body.as_ref().and_then(|b| b.content_type.as_deref()).is_some_and(|t| t.eq_ignore_ascii_case("html"));
    let mut body = if is_html { html_to_text(raw) } else { raw.trim().to_string() };

    let mut attachments = Vec::new();
    let mut cards = 0;
    for a in &msg.attachments {
        match a.content_type.as_deref().unwrap_or("") {
            "messageReference" => {
                let quoted: QuotedReference = a.content.as_deref().and_then(|c| serde_json::from_str(c).ok()).unwrap_or_default();
                if let Some(preview) = quoted.message_preview.filter(|p| !p.is_empty()) {
                    let who = sender_name(quoted.message_sender.as_ref()).unwrap_or_else(|| "?".into());
                    body = text::with_reply(&body, &who, &preview);
                }
            }
            "reference" => attachments.push(Attachment {
                filename: a.name.clone().or_else(|| a.id.clone()).unwrap_or_else(|| "attachment".into()),
                mime_type: "application/octet-stream".into(),
                size: 0,
                url: a.content_url.clone().filter(|u| safe_content_url(u)),
                key: None,
                iv: None,
            }),
            _ => cards += 1,
        }
    }
    if body.is_empty() && attachments.is_empty() {
        if cards == 0 {
            return Mapped::Skip;
        }
        body = "[card]".into();
    }

    let user_id = msg.from.as_ref().and_then(|f| f.user.as_ref()).and_then(|u| u.id.clone()).unwrap_or_default();
    let outbound = !self_id.is_empty() && user_id == self_id;
    let sent_at = parse_time(msg.created_date_time.as_deref()).unwrap_or_else(birdsong_core::now_millis);
    let read = outbound || chat.read_until().is_some_and(|r| r >= sent_at);
    let member_name = || {
        chat.members
            .iter()
            .find(|m| !user_id.is_empty() && m.user_id.as_deref() == Some(user_id.as_str()))
            .and_then(|m| m.display_name.clone().or_else(|| m.email.clone()))
    };
    let sender = if outbound {
        self_name.to_string()
    } else {
        sender_name(msg.from.as_ref()).or_else(member_name).unwrap_or_else(|| "Unknown".into())
    };
    let reactions = msg.reactions.iter().filter_map(|r| r.reaction_type.as_deref()).map(reaction_emoji).collect();
    Mapped::Message {
        message: Box::new(IncomingMessage {
            external_id: external,
            thread_key: chat.id.clone(),
            thread_title: chat.title(self_id),
            participants: chat.participants(),
            sender_name: sender,
            sender_handle: user_id,
            sent_at,
            subject: None,
            body,
            outbound,
            read,
            attachments,
            html: None,
        }),
        edited: msg.last_edited_date_time.is_some(),
        reactions,
    }
}

/// Escapes text for a Graph `html` body, keeping line breaks.
pub fn text_to_html(body: &str) -> String {
    body.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\n', "<br>")
}
