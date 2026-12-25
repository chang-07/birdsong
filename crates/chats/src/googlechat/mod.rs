//! Google Chat connector, over the Chat REST API v1 with user authentication.
//!
//! Google Chat has no push channel for user-auth clients, so the connector
//! polls: it lists spaces, and for each space whose `lastActiveTime` moved, it
//! reads messages with `createTime > cursor`. A space seen for the first time
//! gets its newest `backfill` messages. The cursor (the newest create time
//! stored) is saved per space, so a restart resumes where it stopped.
//! When a space moves, its newest messages are read again to apply edits,
//! and spaces with unread messages import `spaceReadState` on each poll.
//!
//! Scopes: see `setup::SCOPES`. Sender names come from `sender.displayName`,
//! which Google fills for user auth when the sender shares a space with the
//! user, and from the space's memberships otherwise.

pub mod api;
pub mod map;
pub mod setup;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use birdsong_core::{Account, AccountConfig, ConfigKind, ConnectorState, Context, Conversation, MailEnvelope, Message, now_millis};
use parking_lot::Mutex;

use api::{Api, ChatMessage, HttpTransport, Membership, Space, TokenSource, Transport};
use map::{Names, SpaceView};

pub const DEFAULT_BACKFILL: usize = 50;
/// Spaces that get a backfill on the first sync, newest activity first. The
/// rest load when they next see activity.
const BACKFILL_SPACES: usize = 60;
const SPACE_PAGES: usize = 5;
const MESSAGE_PAGE: usize = 200;
/// Pages read per space per poll. A longer gap leaves the space unmarked, so the next poll reads on.
const MESSAGE_PAGES: usize = 5;
const MEMBER_PAGES: usize = 3;
/// Newest messages read again when a space moves, to pick up edits. The list
/// filter only knows `createTime`, so an edit is not in the cursor read.
const EDIT_WINDOW: usize = 25;
/// Spaces with unread messages whose read state is checked per poll.
const READ_CHECKS: usize = 20;
/// Stored messages looked at when the read state is imported.
const READ_TAIL: i64 = 100;
const DEFAULT_POLL: Duration = Duration::from_secs(30);
const MIN_POLL: Duration = Duration::from_secs(10);

pub fn connector(config: &AccountConfig) -> anyhow::Result<Arc<dyn birdsong_core::Connector>> {
    if config.kind != ConfigKind::Googlechat {
        anyhow::bail!("account \"{}\" is not a Google Chat account", config.label);
    }
    let resolver = birdsong_mail::CredentialResolver::new(config.clone(), birdsong_mail::credentials::core_secrets())
        .with_provider(setup::provider());
    Ok(Arc::new(GoogleChatConnector::new(config, Arc::new(HttpTransport::new()), Arc::new(resolver))))
}

fn cursor_key(space: &str) -> String {
    format!("googlechat:{space}")
}

#[derive(Default)]
struct State {
    self_id: Option<String>,
    names: Names,
    /// `lastActiveTime` of each space at its last good sync.
    activity: HashMap<String, Option<String>>,
    spaces: HashMap<String, Space>,
    members: HashMap<String, Vec<Membership>>,
    titles: HashMap<String, String>,
    /// Spaces that may hold unread messages, so a read in another client
    /// can be imported.
    unread: HashSet<String>,
}

pub struct GoogleChatConnector {
    account: Account,
    api: Api,
    backfill: usize,
    poll: Duration,
    state: Mutex<State>,
    ctx: Mutex<Option<Context>>,
}

impl GoogleChatConnector {
    pub fn new(config: &AccountConfig, transport: Arc<dyn Transport>, tokens: Arc<dyn TokenSource>) -> Self {
        Self::with_api(config, Api::new(transport, tokens))
    }

    pub fn with_api(config: &AccountConfig, api: Api) -> Self {
        let backfill = config.backfill.and_then(|b| usize::try_from(b).ok()).filter(|b| *b > 0).unwrap_or(DEFAULT_BACKFILL);
        let poll = config
            .live_interval
            .filter(|s| s.is_finite() && *s > 0.0)
            .map(Duration::from_secs_f64)
            .map_or(DEFAULT_POLL, |d| d.max(MIN_POLL));
        Self { account: config.account(), api, backfill, poll, state: Mutex::default(), ctx: Mutex::new(None) }
    }

    async fn self_id(&self) -> anyhow::Result<String> {
        if let Some(id) = self.state.lock().self_id.clone() {
            return Ok(id);
        }
        let me = self.api.user_info().await?;
        if me.sub.is_empty() {
            anyhow::bail!("Google did not return a user id for {}", self.account.self_handle);
        }
        let id = format!("users/{}", me.sub);
        self.state.lock().self_id = Some(id.clone());
        Ok(id)
    }

    /// One pass over all spaces. `first` limits the backfill to the most
    /// recently active spaces.
    pub async fn sync(&self, ctx: &Context, first: bool) -> anyhow::Result<()> {
        let self_id = self.self_id().await?;
        let mut spaces = self.api.spaces(SPACE_PAGES).await?.items;
        map::by_activity(&mut spaces);
        if first {
            let seeded: Vec<String> = spaces.iter().filter(|s| !self.unread_in_store(ctx, &s.name).is_empty()).map(|s| s.name.clone()).collect();
            self.state.lock().unread.extend(seeded);
        }
        let (mut tried, mut failed) = (0usize, None);
        for (i, space) in spaces.iter().enumerate() {
            let known = self.state.lock().activity.get(&space.name).cloned();
            self.state.lock().spaces.insert(space.name.clone(), space.clone());
            let moved = space.last_active_time.is_none() || known.as_ref() != Some(&space.last_active_time);
            if !moved {
                continue;
            }
            if first && i >= BACKFILL_SPACES && ctx.cursor(&cursor_key(&space.name)).is_none() {
                self.state.lock().activity.insert(space.name.clone(), space.last_active_time.clone());
                continue;
            }
            tried += 1;
            match self.sync_space(ctx, space, &self_id).await {
                Ok(true) => {
                    self.state.lock().activity.insert(space.name.clone(), space.last_active_time.clone());
                }
                // More is left: leave the space unmarked so the next poll reads on.
                Ok(false) => {}
                Err(e) => {
                    let rate_limited = e.downcast_ref::<api::ApiError>().is_some_and(api::ApiError::is_rate_limit);
                    tracing::warn!(space = %space.name, "Google Chat skipped a space: {e:#}");
                    if rate_limited {
                        return Err(e);
                    }
                    failed.get_or_insert((0usize, e)).0 += 1;
                }
            }
        }
        self.import_read_states(ctx).await;
        // One bad space must not stop the rest; report only when all failed.
        match failed {
            Some((n, e)) if n == tried => Err(e),
            _ => Ok(()),
        }
    }

    /// Unread inbound messages stored for a space, as (external id, sent at).
    fn unread_in_store(&self, ctx: &Context, space: &str) -> Vec<(String, birdsong_core::Millis)> {
        let Ok(Some(conv)) = ctx.store.conversation_by_external(&self.account.id, space) else { return Vec::new() };
        if conv.unread_count == 0 {
            return Vec::new();
        }
        let Ok(Some((_, messages))) = ctx.store.conversation_tail(&conv.id, READ_TAIL) else { return Vec::new() };
        messages.into_iter().filter(|m| !m.read && !m.outbound).map(|m| (m.external_id, m.sent_at)).collect()
    }

    /// Marks messages read that the user read in another Google Chat client.
    /// Only spaces with unread messages are asked, at most `READ_CHECKS` per poll.
    async fn import_read_states(&self, ctx: &Context) {
        let spaces: Vec<String> = self.state.lock().unread.iter().take(READ_CHECKS).cloned().collect();
        for space in spaces {
            let unread = self.unread_in_store(ctx, &space);
            if unread.is_empty() {
                self.state.lock().unread.remove(&space);
                continue;
            }
            let last_read = match self.api.read_state(&space).await {
                Ok(r) => r.last_read_time.as_deref().and_then(map::parse_time),
                Err(e) => {
                    tracing::debug!(space = %space, "Google Chat read state unavailable: {e:#}");
                    continue;
                }
            };
            let Some(last_read) = last_read else { continue };
            let read = map::read_up_to(&unread, last_read);
            for id in &read {
                ctx.set_read(id, true);
            }
            if read.len() == unread.len() {
                self.state.lock().unread.remove(&space);
            }
        }
    }

    /// Applies edits to recent messages already stored.
    async fn apply_edits(&self, ctx: &Context, space: &str) {
        let recent = match self.api.latest_messages(space, EDIT_WINDOW).await {
            Ok(m) => m,
            Err(e) => {
                tracing::debug!(space = %space, "Google Chat edit check failed: {e:#}");
                return;
            }
        };
        for m in &recent {
            if let Some(body) = map::edited_body(m) {
                ctx.amend(&m.name, &body);
            }
        }
    }

    async fn members(&self, space: &Space) -> Vec<Membership> {
        if let Some(m) = self.state.lock().members.get(&space.name) {
            return m.clone();
        }
        // A named space with many members only needs names for senders,
        // which messages usually carry; skip the listing there.
        let needed = space.display_name.as_deref().is_none_or(str::is_empty);
        let members = if needed {
            match self.api.members(&space.name, MEMBER_PAGES).await {
                Ok(m) => m,
                Err(e) => {
                    tracing::debug!(space = %space.name, "Google Chat members unavailable: {e:#}");
                    Vec::new()
                }
            }
        } else {
            Vec::new()
        };
        let mut st = self.state.lock();
        map::learn_members(&mut st.names, &members);
        st.members.insert(space.name.clone(), members.clone());
        members
    }

    /// `Ok(false)` when the page cap stopped the read and more messages are left.
    async fn sync_space(&self, ctx: &Context, space: &Space, self_id: &str) -> anyhow::Result<bool> {
        let key = cursor_key(&space.name);
        let members = self.members(space).await;
        let (messages, complete): (Vec<ChatMessage>, bool) = match ctx.cursor(&key) {
            Some(after) => {
                let page = self.api.messages_after(&space.name, &after, MESSAGE_PAGE, MESSAGE_PAGES).await?;
                self.apply_edits(ctx, &space.name).await;
                (page.items, page.complete)
            }
            None => (self.api.latest_messages(&space.name, self.backfill).await?, true),
        };
        let last_read = if messages.is_empty() {
            None
        } else {
            match self.api.read_state(&space.name).await {
                Ok(r) => r.last_read_time.as_deref().and_then(map::parse_time),
                Err(e) => {
                    tracing::debug!(space = %space.name, "Google Chat read state unavailable: {e:#}");
                    None
                }
            }
        };
        let (batch, renamed) = {
            let mut st = self.state.lock();
            map::learn_messages(&mut st.names, &messages);
            let others = map::participants(&members, &st.names, self_id);
            let previous = st.titles.get(&space.name).cloned();
            let fallback = map::first_other_sender(&messages, &st.names, self_id).or_else(|| previous.clone());
            let title = map::space_title(space, &others, fallback.as_deref());
            let renamed = previous.as_ref().is_some_and(|p| *p != title);
            st.titles.insert(space.name.clone(), title.clone());
            let view = SpaceView { space, title: &title, participants: &others, self_id, names: &st.names, last_read };
            let batch: Vec<_> = messages.iter().filter_map(|m| map::to_incoming(m, &view)).collect();
            if batch.iter().any(|m| !m.read) {
                st.unread.insert(space.name.clone());
            }
            (batch, renamed.then_some(title))
        };
        ctx.try_deliver_batch(&batch)?;
        if let Some(t) = renamed {
            ctx.rename(&space.name, &t);
        }
        if let Some(newest) = map::newest_time(&messages) {
            ctx.set_cursor(&key, &newest);
        }
        Ok(complete)
    }

    /// Stores a message we just sent, so it shows before the next poll.
    fn echo(&self, space_name: &str, sent: &ChatMessage) {
        let Some(ctx) = self.ctx.lock().clone() else { return };
        let st = self.state.lock();
        let Some(self_id) = st.self_id.clone() else { return };
        let space = st.spaces.get(space_name).cloned().unwrap_or_else(|| Space { name: space_name.into(), ..Space::default() });
        let title = st.titles.get(space_name).cloned().unwrap_or_else(|| map::space_title(&space, &[], None));
        let others = st.members.get(space_name).map(|m| map::participants(m, &st.names, &self_id)).unwrap_or_default();
        let view = SpaceView { space: &space, title: &title, participants: &others, self_id: &self_id, names: &st.names, last_read: None };
        let incoming = map::to_incoming(sent, &view);
        drop(st);
        if let Some(m) = incoming {
            ctx.deliver(m);
        }
    }

    async fn post(&self, conversation: &Conversation, body: &str, thread: Option<&str>) -> anyhow::Result<()> {
        // One id per send: the retries inside `create_message` reuse it, so
        // Google makes the message at most once.
        let request_id = format!("birdsong-{}", uuid::Uuid::new_v4().simple());
        let sent = self.api.create_message(&conversation.external_id, body, thread, &request_id).await?;
        // A message sent from here has our own sender id; make sure we know it.
        if let Some(sender) = &sent.sender {
            self.state.lock().self_id.get_or_insert_with(|| sender.name.clone());
        }
        self.echo(&conversation.external_id, &sent);
        Ok(())
    }
}

#[async_trait]
impl birdsong_core::Connector for GoogleChatConnector {
    fn account(&self) -> &Account {
        &self.account
    }

    async fn run(&self, ctx: Context) -> anyhow::Result<()> {
        *self.ctx.lock() = Some(ctx.clone());
        ctx.status(ConnectorState::Connecting, None);
        self.sync(&ctx, true).await?;
        ctx.status(ConnectorState::Live, None);
        loop {
            tokio::time::sleep(self.poll).await;
            match self.sync(&ctx, false).await {
                Ok(()) => ctx.status(ConnectorState::Live, None),
                Err(e) if e.downcast_ref::<birdsong_mail::credentials::NeedsReauth>().is_some() => return Err(e),
                Err(e) => ctx.status(ConnectorState::Error, Some(format!("{e:#}"))),
            }
        }
    }

    async fn send(&self, conversation: &Conversation, body: &str, _envelope: Option<&MailEnvelope>) -> anyhow::Result<()> {
        self.post(conversation, body, None).await
    }

    async fn reply(&self, conversation: &Conversation, body: &str, to: &Message) -> anyhow::Result<()> {
        let original = self.api.message(&to.external_id).await?;
        let thread = original.thread.map(|t| t.name).filter(|t| !t.is_empty());
        self.post(conversation, body, thread.as_deref()).await
    }

    fn threads_replies(&self) -> bool {
        true
    }

    async fn mark_read(&self, conversation: &Conversation) -> anyhow::Result<()> {
        self.api.mark_read(&conversation.external_id, &map::rfc3339(now_millis())).await?;
        Ok(())
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

#[cfg(test)]
mod tests;
