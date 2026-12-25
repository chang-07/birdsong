//! Pure mapping from Google Chat resources to Birdsong's model.

use std::collections::HashMap;

use birdsong_core::{IncomingMessage, Millis};

use super::api::{ChatMessage, Membership, Space, User};

/// Display names by Chat user resource name (`users/123`).
pub type Names = HashMap<String, String>;

pub fn parse_time(value: &str) -> Option<Millis> {
    chrono::DateTime::parse_from_rfc3339(value).ok().map(|t| t.timestamp_millis())
}

pub fn rfc3339(millis: Millis) -> String {
    chrono::DateTime::from_timestamp_millis(millis)
        .unwrap_or_default()
        .to_rfc3339_opts(chrono::SecondsFormat::Micros, true)
}

fn nonempty(s: Option<&str>) -> Option<&str> {
    s.map(str::trim).filter(|s| !s.is_empty())
}

/// Records every display name a user resource carries.
pub fn learn_user(names: &mut Names, user: &User) {
    if let Some(n) = nonempty(user.display_name.as_deref())
        && !user.name.is_empty()
    {
        names.insert(user.name.clone(), n.to_string());
    }
}

pub fn learn_members(names: &mut Names, members: &[Membership]) {
    for m in members {
        if let Some(u) = &m.member {
            learn_user(names, u);
        }
    }
}

pub fn learn_messages(names: &mut Names, messages: &[ChatMessage]) {
    for m in messages {
        if let Some(u) = &m.sender {
            learn_user(names, u);
        }
    }
}

/// The name to show for a user: their display name, else a neutral label.
pub fn user_label(names: &Names, user: &User) -> String {
    if let Some(n) = nonempty(user.display_name.as_deref()) {
        return n.to_string();
    }
    if let Some(n) = names.get(&user.name) {
        return n.clone();
    }
    if user.kind.as_deref() == Some("BOT") { "Chat app".into() } else { "Unknown person".into() }
}

/// Members of the space other than the signed-in user, as display names.
pub fn participants(members: &[Membership], names: &Names, self_id: &str) -> Vec<String> {
    let mut out: Vec<String> = members
        .iter()
        .filter(|m| m.state.as_deref().is_none_or(|s| s == "JOINED"))
        .filter_map(|m| m.member.as_ref())
        .filter(|u| u.name != self_id)
        .map(|u| user_label(names, u))
        .collect();
    out.dedup();
    out
}

/// The conversation title. A named space keeps its name; a direct message or
/// an unnamed group chat is named after the other people in it.
pub fn space_title(space: &Space, others: &[String], fallback_sender: Option<&str>) -> String {
    if let Some(n) = nonempty(space.display_name.as_deref()) {
        return n.to_string();
    }
    let known: Vec<&str> = others.iter().map(String::as_str).filter(|n| *n != "Unknown person").collect();
    if !known.is_empty() {
        return known.join(", ");
    }
    if let Some(s) = fallback_sender {
        return s.to_string();
    }
    match space.space_type.as_deref() {
        Some("DIRECT_MESSAGE") => "Direct message".into(),
        Some("GROUP_CHAT") => "Group chat".into(),
        _ => "Google Chat space".into(),
    }
}

/// The first named person who wrote in the batch, for untitled DMs.
pub fn first_other_sender(messages: &[ChatMessage], names: &Names, self_id: &str) -> Option<String> {
    messages
        .iter()
        .filter_map(|m| m.sender.as_ref())
        .filter(|u| u.name != self_id)
        .map(|u| user_label(names, u))
        .find(|n| n != "Unknown person")
}

fn body_of(m: &ChatMessage) -> String {
    let mut body = m.text.clone().unwrap_or_default();
    for a in &m.attachment {
        let name = nonempty(a.content_name.as_deref()).unwrap_or("attachment");
        if !body.is_empty() {
            body.push('\n');
        }
        body.push_str(&format!("📎 {name}"));
    }
    if body.trim().is_empty() && !m.cards_v2.is_empty() {
        body = "(card message — open Google Chat to see it)".into();
    }
    body
}

pub struct SpaceView<'a> {
    pub space: &'a Space,
    pub title: &'a str,
    pub participants: &'a [String],
    pub self_id: &'a str,
    pub names: &'a Names,
    /// Messages at or before this time count as read.
    pub last_read: Option<Millis>,
}

/// Maps a message, or returns `None` for a deleted or empty one.
pub fn to_incoming(m: &ChatMessage, view: &SpaceView<'_>) -> Option<IncomingMessage> {
    if m.name.is_empty() || m.delete_time.is_some() {
        return None;
    }
    let sent_at = parse_time(m.create_time.as_deref()?)?;
    let body = body_of(m);
    if body.trim().is_empty() {
        return None;
    }
    let sender = m.sender.clone().unwrap_or_default();
    let outbound = !view.self_id.is_empty() && sender.name == view.self_id;
    let read = outbound || view.last_read.is_some_and(|r| sent_at <= r);
    Some(IncomingMessage {
        external_id: m.name.clone(),
        thread_key: view.space.name.clone(),
        thread_title: view.title.to_string(),
        participants: view.participants.to_vec(),
        sender_name: if outbound { "Me".into() } else { user_label(view.names, &sender) },
        sender_handle: sender.name,
        sent_at,
        subject: None,
        body,
        outbound,
        read,
        attachments: Vec::new(),
        html: None,
    })
}

/// The new text of an edited message, or `None` when the message was never
/// edited, is deleted, or has no text to show.
pub fn edited_body(m: &ChatMessage) -> Option<String> {
    if m.name.is_empty() || m.delete_time.is_some() || m.last_update_time.is_none() {
        return None;
    }
    let body = body_of(m);
    (!body.trim().is_empty()).then_some(body)
}

/// External ids of unread inbound messages sent at or before `last_read`.
pub fn read_up_to(unread: &[(String, Millis)], last_read: Millis) -> Vec<String> {
    unread.iter().filter(|(_, at)| *at <= last_read).map(|(id, _)| id.clone()).collect()
}

/// The time to resume from: the newest create time in the batch.
pub fn newest_time(messages: &[ChatMessage]) -> Option<String> {
    messages
        .iter()
        .filter_map(|m| m.create_time.as_deref().and_then(|t| parse_time(t).map(|ms| (ms, t))))
        .max_by_key(|(ms, _)| *ms)
        .map(|(_, t)| t.to_string())
}

/// Spaces with the most recent activity first; spaces with no time go last.
pub fn by_activity(spaces: &mut [Space]) {
    spaces.sort_by_key(|s| std::cmp::Reverse(s.last_active_time.as_deref().and_then(parse_time).unwrap_or(i64::MIN)));
}

/// True for a personal Google account, which the Chat API does not serve.
pub fn is_consumer_address(email: &str) -> bool {
    let domain = email.rsplit('@').next().unwrap_or_default().trim().to_lowercase();
    domain == "gmail.com" || domain == "googlemail.com"
}
