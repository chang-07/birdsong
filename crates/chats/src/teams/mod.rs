//! Microsoft Teams connector, over Microsoft Graph.
//!
//! Covers 1:1, group and meeting chats (`/me/chats`); channel messages need
//! admin-consented scopes and are left out. Graph offers no push without a
//! public webhook, so the connector polls: one `/me/chats` call per round, and
//! `/chats/{id}/messages` only for chats whose last message changed, filtered
//! by `lastModifiedDateTime` past the chat's saved cursor. Edits, deletions and
//! reactions also bump `lastModifiedDateTime`, so the same query picks them up.
//!
//! Graph serves Teams chats only to work or school (Entra ID) accounts.

pub mod auth;
pub mod graph;
pub mod map;

#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use birdsong_core::{
    Account, AccountConfig, ConnectorState, Context, Conversation, IncomingMessage, MailEnvelope, Millis,
};
use birdsong_mail::credentials::{NeedsReauth, SecretStore};
use parking_lot::Mutex;
use serde_json::json;

use graph::{GraphClient, GraphError};
use map::{Chat, ChatMessage, Mapped, Me};

/// Chats read per round, newest first (Graph's page size for chats with members).
const CHAT_PAGE: &str = "50";
const CHAT_PAGES: usize = 1;
/// Messages per page; Graph allows at most 50.
const MESSAGE_PAGE: &str = "50";
/// First sync of a chat: its latest 50 messages.
const BACKFILL_PAGES: usize = 1;
/// Later syncs: changes since the cursor, at most this many pages.
const POLL_PAGES: usize = 5;
const POLL_INTERVAL: Duration = Duration::from_secs(20);
/// Wait after an error only the user can fix (sign-in, consent).
const USER_FIX_WAIT: Duration = Duration::from_secs(10 * 60);
const MAX_BACKOFF: Duration = Duration::from_secs(5 * 60);
/// Longest wait honoured from a `Retry-After`, so a bad header cannot stall the account.
const MAX_THROTTLE_WAIT: Duration = Duration::from_secs(60 * 60);
/// Stored messages looked at when the chat's read time is imported.
const READ_TAIL: i64 = 100;

pub fn connector(config: &AccountConfig) -> anyhow::Result<Arc<dyn birdsong_core::Connector>> {
    connector_with_secrets(config, birdsong_mail::credentials::core_secrets())
}

pub fn connector_with_secrets(
    config: &AccountConfig,
    secrets: Arc<dyn SecretStore>,
) -> anyhow::Result<Arc<dyn birdsong_core::Connector>> {
    if config.oauth_client_id.as_deref().is_none_or(str::is_empty) {
        anyhow::bail!("Teams account \"{}\" has no Microsoft app registration. Open Accounts and reconnect it.", config.label);
    }
    let tokens = Arc::new(auth::AccountTokens::new(config.clone(), secrets));
    let graph = GraphClient::new(tokens)?;
    Ok(Arc::new(TeamsConnector::new(config.account(), graph)))
}

/// The cursor key for one chat: the newest `lastModifiedDateTime` stored.
pub fn cursor_key(chat_id: &str) -> String {
    format!("teams.modified.{chat_id}")
}

/// A stretch of a chat not read yet, stored as "after before" times, after a
/// poll ran out of pages. Empty means none.
pub fn gap_key(chat_id: &str) -> String {
    format!("teams.gap.{chat_id}")
}

/// Each message's `lastModifiedDateTime`, parsed and raw.
fn modified_times(messages: &[ChatMessage]) -> Vec<(Millis, String)> {
    messages
        .iter()
        .filter_map(|m| {
            let raw = m.last_modified_date_time.as_deref()?;
            Some((map::parse_time(Some(raw))?, raw.to_string()))
        })
        .collect()
}

/// A chat id as one URL path segment (ids look like `19:abc@thread.v2`).
pub fn segment(id: &str) -> String {
    let mut out = String::with_capacity(id.len());
    for b in id.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~:@!$'()*+,;=".contains(&b) {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[derive(Default)]
struct State {
    me: Option<Me>,
    chats: HashMap<String, Chat>,
    /// `Chat::activity` as of the last successful sync of each chat.
    synced: HashMap<String, String>,
}

pub struct TeamsConnector {
    account: Account,
    graph: GraphClient,
    poll_interval: Duration,
    state: Mutex<State>,
    ctx: Mutex<Option<Context>>,
}

/// True when retrying soon cannot help: the user has to reconnect or get consent.
pub fn needs_user(e: &anyhow::Error) -> bool {
    e.downcast_ref::<NeedsReauth>().is_some() || e.downcast_ref::<GraphError>().is_some_and(GraphError::needs_user)
}

impl TeamsConnector {
    pub fn new(account: Account, graph: GraphClient) -> Self {
        Self::with_interval(account, graph, POLL_INTERVAL)
    }

    pub fn with_interval(account: Account, graph: GraphClient, poll_interval: Duration) -> Self {
        Self { account, graph, poll_interval, state: Mutex::default(), ctx: Mutex::default() }
    }

    async fn me(&self) -> anyhow::Result<Me> {
        if let Some(me) = self.state.lock().me.clone() {
            return Ok(me);
        }
        let me: Me = self.graph.get("me", &[("$select", "id,displayName,mail,userPrincipalName")]).await?;
        self.state.lock().me = Some(me.clone());
        Ok(me)
    }

    async fn list_chats(&self) -> anyhow::Result<Vec<Chat>> {
        let full = [
            ("$expand", "members,lastMessagePreview"),
            ("$orderby", "lastMessagePreview/createdDateTime desc"),
            ("$top", CHAT_PAGE),
        ];
        match self.graph.pages::<Chat>("me/chats", &full, CHAT_PAGES).await {
            Ok((chats, _)) => Ok(chats),
            // Some tenants reject the combined expand; members alone still gives titles.
            Err(e) if e.downcast_ref::<GraphError>().is_some_and(|g| g.status == 400) => {
                tracing::debug!("Teams: falling back to a plain chat list: {e:#}");
                let plain = [("$expand", "members"), ("$top", CHAT_PAGE)];
                Ok(self.graph.pages::<Chat>("me/chats", &plain, CHAT_PAGES).await?.0)
            }
            Err(e) => Err(e),
        }
    }

    /// One round: list chats, then sync each chat that changed.
    pub async fn sync(&self, ctx: &Context) -> anyhow::Result<()> {
        let me = self.me().await?;
        let chats = self.list_chats().await?;
        for chat in &chats {
            let activity = chat.activity();
            let (known, old_title) = {
                let mut s = self.state.lock();
                let old = s.chats.insert(chat.id.clone(), chat.clone()).map(|c| c.title(&me.id));
                // Without a message preview (the fallback list), `activity`
                // does not move on new messages, so it cannot skip a chat.
                let comparable = chat.last_message_preview.is_some();
                let gap_open = ctx.cursor(&gap_key(&chat.id)).is_some_and(|g| !g.is_empty());
                (comparable && !gap_open && s.synced.get(&chat.id) == Some(&activity), old)
            };
            let title = chat.title(&me.id);
            if old_title.is_some_and(|t| t != title) {
                ctx.rename(&chat.id, &title);
            }
            // A read in another client moves only the viewpoint, not the
            // chat's activity, so this runs for quiet chats too.
            self.import_read(ctx, chat);
            if known {
                continue;
            }
            match self.sync_chat(ctx, chat, &me).await {
                Ok(()) => {
                    self.state.lock().synced.insert(chat.id.clone(), activity);
                }
                // One chat we may not read (left, or a meeting chat without access)
                // must not stop the others, nor be retried every round.
                Err(e) if e.downcast_ref::<GraphError>().is_some_and(|g| g.status == 403 || g.status == 404) => {
                    tracing::warn!(chat = %chat.id, "Teams: skipping a chat: {e:#}");
                    self.state.lock().synced.insert(chat.id.clone(), activity);
                }
                Err(e) if needs_user(&e) || e.downcast_ref::<graph::Throttled>().is_some() => return Err(e),
                Err(e) => tracing::warn!(chat = %chat.id, "Teams: chat sync failed, will retry: {e:#}"),
            }
        }
        Ok(())
    }

    async fn sync_chat(&self, ctx: &Context, chat: &Chat, me: &Me) -> anyhow::Result<()> {
        let key = cursor_key(&chat.id);
        let cursor = ctx.cursor(&key);
        let path = format!("chats/{}/messages", segment(&chat.id));
        // Finish an older gap first, so a long absence fills over several rounds.
        let old_gap = self.fill_gap(ctx, chat, me, &path).await?;
        let filter = cursor.as_ref().map(|c| format!("lastModifiedDateTime gt {c}"));
        let mut query = vec![("$top", MESSAGE_PAGE), ("$orderby", "lastModifiedDateTime desc")];
        if let Some(f) = &filter {
            query.push(("$filter", f.as_str()));
        }
        let pages = if cursor.is_some() { POLL_PAGES } else { BACKFILL_PAGES };
        let (messages, more) = self.graph.pages::<ChatMessage>(&path, &query, pages).await?;
        self.store(ctx, chat, me, &messages, cursor.is_some())?;
        let times = modified_times(&messages);
        if more
            && let Some(c) = &cursor
            && let Some((_, oldest)) = times.iter().min_by_key(|(t, _)| *t)
        {
            // Pages remain between the cursor and the oldest change read: keep
            // that stretch as a gap for the next rounds.
            let low = old_gap.map_or_else(|| c.clone(), |(low, _)| low);
            ctx.set_cursor(&gap_key(&chat.id), &format!("{low} {oldest}"));
        }
        let saved: Option<Millis> = cursor.as_deref().and_then(|c| map::parse_time(Some(c)));
        if let Some((t, raw)) = times.iter().max_by_key(|(t, _)| *t)
            && saved.is_none_or(|s| *t > s)
        {
            ctx.set_cursor(&key, raw);
        }
        Ok(())
    }

    /// Reads up to `POLL_PAGES` pages of a stored gap and returns the gap
    /// still open afterwards.
    async fn fill_gap(&self, ctx: &Context, chat: &Chat, me: &Me, path: &str) -> anyhow::Result<Option<(String, String)>> {
        let gkey = gap_key(&chat.id);
        let Some(stored) = ctx.cursor(&gkey).filter(|g| !g.is_empty()) else { return Ok(None) };
        let Some((low, high)) = stored.split_once(' ').map(|(l, h)| (l.to_string(), h.to_string())) else {
            ctx.set_cursor(&gkey, "");
            return Ok(None);
        };
        // Graph's filter has only `gt` and `lt`: one millisecond past the
        // bound keeps changes that share its time.
        let Some(until) = map::parse_time(Some(&high)).and_then(|t| chrono::DateTime::from_timestamp_millis(t + 1)) else {
            ctx.set_cursor(&gkey, "");
            return Ok(None);
        };
        let until = until.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let filter = format!("lastModifiedDateTime gt {low} and lastModifiedDateTime lt {until}");
        let query = [("$top", MESSAGE_PAGE), ("$orderby", "lastModifiedDateTime desc"), ("$filter", filter.as_str())];
        let (messages, more) = self.graph.pages::<ChatMessage>(path, &query, POLL_PAGES).await?;
        self.store(ctx, chat, me, &messages, true)?;
        let oldest = modified_times(&messages).into_iter().min_by_key(|(t, _)| *t).map(|(_, raw)| raw);
        match oldest {
            Some(o) if more && o != high => {
                ctx.set_cursor(&gkey, &format!("{low} {o}"));
                Ok(Some((low, o)))
            }
            _ => {
                ctx.set_cursor(&gkey, "");
                Ok(None)
            }
        }
    }

    /// Maps and stores one batch. `changes` is set for polls, where a listed
    /// message may be an edit or a reaction rather than a new one.
    fn store(&self, ctx: &Context, chat: &Chat, me: &Me, messages: &[ChatMessage], changes: bool) -> anyhow::Result<()> {
        let self_name = me.display_name.clone().unwrap_or_else(|| "You".into());
        let mut batch: Vec<IncomingMessage> = Vec::new();
        let mut edits = Vec::new();
        let mut reactions = Vec::new();
        let mut deleted = Vec::new();
        for m in messages.iter().rev() {
            match map::map_message(m, chat, &me.id, &self_name) {
                Mapped::Message { message, edited, reactions: r } => {
                    if edited {
                        edits.push((message.external_id.clone(), message.body.clone()));
                    }
                    if changes || !r.is_empty() {
                        reactions.push((message.external_id.clone(), r));
                    }
                    batch.push(*message);
                }
                Mapped::Deleted(id) => deleted.push(id),
                Mapped::Skip => {}
            }
        }
        ctx.try_deliver_batch(&batch)?;
        for (id, body) in edits {
            ctx.amend(&id, &body);
        }
        for (id, r) in reactions {
            ctx.react(&id, &r);
        }
        for id in deleted {
            ctx.redact(&id);
        }
        Ok(())
    }

    /// Marks stored messages read up to the chat's `viewpoint` read time.
    fn import_read(&self, ctx: &Context, chat: &Chat) {
        let Some(until) = chat.read_until() else { return };
        let Ok(Some(conv)) = ctx.store.conversation_by_external(&self.account.id, &chat.id) else { return };
        if conv.unread_count == 0 {
            return;
        }
        let Ok(Some((_, messages))) = ctx.store.conversation_tail(&conv.id, READ_TAIL) else { return };
        for m in messages.iter().filter(|m| !m.read && !m.outbound && m.sent_at <= until) {
            ctx.set_read(&m.external_id, true);
        }
    }

    fn chat_for(&self, conversation: &Conversation) -> Chat {
        self.state.lock().chats.get(&conversation.external_id).cloned().unwrap_or_else(|| Chat {
            id: conversation.external_id.clone(),
            topic: Some(conversation.title.clone()),
            ..Chat::default()
        })
    }
}

#[async_trait]
impl birdsong_core::Connector for TeamsConnector {
    fn account(&self) -> &Account {
        &self.account
    }

    async fn run(&self, ctx: Context) -> anyhow::Result<()> {
        *self.ctx.lock() = Some(ctx.clone());
        ctx.status(ConnectorState::Connecting, None);
        let mut backoff = Duration::from_secs(5);
        loop {
            let wait = match self.sync(&ctx).await {
                Ok(()) => {
                    ctx.status(ConnectorState::Live, None);
                    backoff = Duration::from_secs(5);
                    self.poll_interval
                }
                Err(e) => {
                    tracing::warn!(account = %self.account.id, "Teams: {e:#}");
                    ctx.status(ConnectorState::Error, Some(format!("{e:#}")));
                    if needs_user(&e) {
                        // A new sign-in may have been saved meanwhile; ask again later.
                        self.state.lock().me = None;
                        USER_FIX_WAIT
                    } else if let Some(t) = e.downcast_ref::<graph::Throttled>() {
                        // Graph said how long to stay away; asking sooner only extends it.
                        t.wait.clamp(backoff, MAX_THROTTLE_WAIT)
                    } else {
                        let w = backoff;
                        backoff = (backoff * 2).min(MAX_BACKOFF);
                        w
                    }
                }
            };
            if self.poll_interval.is_zero() {
                return Ok(());
            }
            tokio::time::sleep(wait).await;
        }
    }

    fn finite(&self) -> bool {
        self.poll_interval.is_zero()
    }

    async fn send(&self, conversation: &Conversation, body: &str, _envelope: Option<&MailEnvelope>) -> anyhow::Result<()> {
        let path = format!("chats/{}/messages", segment(&conversation.external_id));
        let reply = self
            .graph
            .post(&path, &json!({ "body": { "contentType": "html", "content": map::text_to_html(body) } }))
            .await?;
        // Show the sent message now instead of on the next poll.
        let ctx = self.ctx.lock().clone();
        if let (Some(ctx), Ok(sent)) = (ctx, serde_json::from_value::<ChatMessage>(reply)) {
            // The message is out; a failure here only delays it to the next poll.
            let shown = match self.me().await {
                Ok(me) => self.store(&ctx, &self.chat_for(conversation), &me, std::slice::from_ref(&sent), false),
                Err(e) => Err(e),
            };
            if let Err(e) = shown {
                tracing::warn!("Teams: sent, but could not show the sent message yet: {e:#}");
            }
        }
        Ok(())
    }

    async fn mark_read(&self, conversation: &Conversation) -> anyhow::Result<()> {
        let chat = self.chat_for(conversation);
        let Some(tenant) = chat.tenant_id.filter(|t| !t.is_empty()) else { return Ok(()) };
        let me = self.me().await?;
        let path = format!("chats/{}/markChatReadForUser", segment(&chat.id));
        self.graph.post(&path, &json!({ "user": { "id": me.id, "tenantId": tenant } })).await?;
        Ok(())
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}
