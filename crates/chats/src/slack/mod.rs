//! Slack connector: the official Web API with a user token (`xoxp-…`).
//!
//! Each workspace is one account. The user makes a small Slack app in their
//! own workspace from [`MANIFEST`], installs it, and pastes the *User OAuth
//! Token*. An internal app like this keeps Slack's normal rate limits
//! (`conversations.history` at Tier 3); apps distributed to other workspaces
//! outside the Marketplace are cut to one history call a minute.
//!
//! Sync: the conversations the user is in (DMs, group DMs, private and public
//! channels), newest first, with a bounded backfill per conversation. Live
//! updates come over Socket Mode when the user also pastes an app-level token
//! (`xapp-…`); without one the connector polls `conversations.history`, busy
//! conversations more often than quiet ones, and waits out `Retry-After`.
//!
//! Thread replies show in their channel with a quote line naming the parent.
//! Replying to a message in Birdsong replies in its Slack thread.
//!
//! Tokens are kept in `birdsong_core::secrets`: the user token under
//! `Purpose::ChatToken` and the app-level token under `Purpose::ChatAppToken`,
//! so `secrets::delete_all` removes both with the account.

pub mod api;
pub mod model;
pub mod socket;

#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use birdsong_core::secrets::{self, Purpose};
use birdsong_core::{
    Account, AccountConfig, ConfigKind, Connector, ConnectorState, Context, Conversation, IncomingMessage, MailEnvelope, Message, Store, now_millis,
    text,
};
use parking_lot::Mutex;
use serde_json::Value;

pub use api::{ApiError, Identity, SlackClient};
use model::{Chan, MapContext, SlackMessage, external_id, split_external_id, ts_cmp, ts_millis};
use socket::Event;

/// User token scopes the connector cannot work without.
pub const REQUIRED_SCOPES: &[&str] = &[
    "channels:history",
    "channels:read",
    "groups:history",
    "groups:read",
    "im:history",
    "im:read",
    "mpim:history",
    "mpim:read",
    "users:read",
    "chat:write",
];

/// User token scopes that turn on extras: reactions (read and send), and
/// `conversations.mark` (the four `*:write` scopes) to send read state back.
pub const OPTIONAL_SCOPES: &[&str] =
    &["reactions:read", "reactions:write", "channels:write", "groups:write", "im:write", "mpim:write"];

/// A Slack app manifest (JSON) to paste at api.slack.com/apps → Create New
/// App → From a manifest. It asks only for user scopes, has no bot user, and
/// turns on Socket Mode with the user events Birdsong listens to.
pub const MANIFEST: &str = r#"{
  "display_information": {
    "name": "Birdsong",
    "description": "Read and answer your Slack messages in Birdsong."
  },
  "oauth_config": {
    "scopes": {
      "user": [
        "channels:history",
        "channels:read",
        "groups:history",
        "groups:read",
        "im:history",
        "im:read",
        "mpim:history",
        "mpim:read",
        "users:read",
        "chat:write",
        "reactions:read",
        "reactions:write",
        "channels:write",
        "groups:write",
        "im:write",
        "mpim:write"
      ]
    }
  },
  "settings": {
    "event_subscriptions": {
      "user_events": [
        "message.channels",
        "message.groups",
        "message.im",
        "message.mpim",
        "reaction_added",
        "reaction_removed"
      ]
    },
    "org_deploy_enabled": false,
    "socket_mode_enabled": true,
    "token_rotation_enabled": false
  }
}"#;

pub const CREATE_APP_URL: &str = "https://api.slack.com/apps?new_app=1";

/// Most pages of `users.conversations` (200 each) read per refresh.
const MAX_CHANNEL_PAGES: usize = 25;
/// Most extra history pages one conversation reads to close a gap.
const MAX_GAP_PAGES: usize = 4;
/// Most thread reply pages read for one thread.
const MAX_THREAD_PAGES: usize = 3;
/// Messages read per poll of one conversation.
const POLL_PAGE: usize = 50;
/// Most conversations polled in one tick, so one tick stays short.
const POLL_BATCH: usize = 20;
/// How often the conversation list is read again.
const CHANNEL_REFRESH: Duration = Duration::from_secs(10 * 60);
/// While Socket Mode is up: how often every conversation is checked anyway,
/// to catch an event the socket dropped.
const SAFETY_PASS: Duration = Duration::from_secs(30 * 60);
/// How long a batch of socket events may gather before it is applied.
const EVENT_SETTLE: Duration = Duration::from_millis(150);
/// A thread with a reply this recent is checked for new replies on each poll
/// of its conversation, even when its parent is no longer on the newest page.
const ACTIVE_THREAD_WINDOW: i64 = 3 * 24 * 3_600_000;
/// Most older active threads checked per poll of one conversation.
const ACTIVE_THREAD_CHECKS: usize = 3;
/// After a socket reconnect, conversations active this recently (and all
/// direct messages) are read at once; the rest wait for the safety pass.
const CATCH_UP_WINDOW: i64 = 24 * 3_600_000;
/// Stored messages looked at when the read marker is imported.
const READ_TAIL: i64 = 100;

#[derive(Debug, Clone, Copy)]
pub struct Options {
    /// Poll interval for a busy conversation when there is no Socket Mode.
    /// Zero stops after the first sync (tests).
    pub poll: Duration,
    /// Messages read per conversation on the first sync.
    pub backfill: usize,
    /// Most threads whose replies one sync of a conversation reads.
    pub max_threads: usize,
}

impl Default for Options {
    fn default() -> Self {
        Self { poll: Duration::from_secs(30), backfill: 50, max_threads: 10 }
    }
}

impl Options {
    pub fn from_config(config: &AccountConfig) -> Self {
        let mut o = Self::default();
        if let Some(n) = config.backfill.and_then(|n| usize::try_from(n).ok()).filter(|n| *n > 0) {
            o.backfill = n.min(1000);
        }
        if let Some(s) = config.live_interval.filter(|s| s.is_finite() && *s >= 5.0) {
            o.poll = Duration::from_secs_f64(s.min(3600.0));
        }
        o
    }
}

/// The poll interval for a conversation, from how long ago it was active.
pub fn poll_interval(base: Duration, last_activity: i64, now: i64, direct: bool) -> Duration {
    let age = now.saturating_sub(last_activity);
    const HOUR: i64 = 3_600_000;
    let factor = if age < HOUR {
        1
    } else if age < 24 * HOUR {
        4
    } else if age < 7 * 24 * HOUR {
        20
    } else {
        60
    };
    let d = base * factor;
    if direct { d / 2 } else { d }
}

fn cursor_key(chan: &str) -> String {
    format!("slack.ts.{chan}")
}

/// An unfilled stretch of history, stored as "oldest latest": messages after
/// `oldest` and before `latest` are not read yet. Empty means none.
fn gap_key(chan: &str) -> String {
    format!("slack.gap.{chan}")
}

fn thread_key(chan: &str, parent: &str) -> String {
    format!("slack.thread.{chan}.{parent}")
}

struct ChanState {
    chan: Chan,
    title: String,
    last_activity: i64,
    next_poll: Instant,
}

struct Me {
    id: String,
    handle: String,
}

pub struct SlackConnector {
    inner: Arc<Inner>,
}

struct Inner {
    account: Account,
    client: SlackClient,
    app: Option<SlackClient>,
    options: Options,
    me: Mutex<Me>,
    chans: Mutex<HashMap<String, ChanState>>,
    names: Mutex<HashMap<String, String>>,
    /// Thread replies seen: message external ID → parent `ts`.
    parents: Mutex<HashMap<String, String>>,
    /// Threads with replies, per conversation: parent `ts` → newest reply `ts`.
    threads: Mutex<HashMap<String, HashMap<String, String>>>,
    /// Reactions the user just added from Birdsong: (external ID, emoji). The
    /// engine stores these itself, so their socket echo must not add them again.
    own_reactions: Mutex<HashSet<(String, String)>>,
    ctx: Mutex<Option<Context>>,
    socket_live: Mutex<bool>,
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub fn connector(config: &AccountConfig) -> anyhow::Result<Arc<dyn Connector>> {
    let token = secrets::get_for(&config.id, Purpose::ChatToken)
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .ok_or_else(|| anyhow::anyhow!("No Slack token is saved for \"{}\". Remove the account and set it up again.", config.label))?;
    let app = secrets::get_for(&config.id, Purpose::ChatAppToken).map(|t| t.trim().to_string()).filter(|t| t.starts_with("xapp-"));
    let client = SlackClient::new(&token);
    let app = app.map(|t| SlackClient::new(&t));
    Ok(Arc::new(SlackConnector::new(config.account(), client, app, Options::from_config(config))))
}

impl SlackConnector {
    pub fn new(account: Account, client: SlackClient, app: Option<SlackClient>, options: Options) -> Self {
        let me = Me { id: account.self_handle.clone(), handle: String::new() };
        Self {
            inner: Arc::new(Inner {
                account,
                client,
                app,
                options,
                me: Mutex::new(me),
                chans: Mutex::new(HashMap::new()),
                names: Mutex::new(HashMap::new()),
                parents: Mutex::new(HashMap::new()),
                threads: Mutex::new(HashMap::new()),
                own_reactions: Mutex::new(HashSet::new()),
                ctx: Mutex::new(None),
                socket_live: Mutex::new(false),
            }),
        }
    }

    #[cfg(test)]
    pub(crate) async fn apply_event(&self, ctx: &Context, ev: Event) {
        self.inner.apply(ctx, ev).await;
    }

    #[cfg(test)]
    pub(crate) async fn poll_chan(&self, ctx: &Context, id: &str) -> anyhow::Result<()> {
        self.inner.sync_chan(ctx, id).await
    }

    #[cfg(test)]
    pub(crate) async fn catch_up(&self, ctx: &Context) -> anyhow::Result<()> {
        self.inner.catch_up(ctx).await
    }
}

impl Inner {
    fn me_id(&self) -> String {
        self.me.lock().id.clone()
    }

    async fn start(&self, ctx: &Context) -> anyhow::Result<()> {
        let id = self.client.auth_test().await.map_err(|e| anyhow::anyhow!(api::describe(&e)))?;
        let missing = missing_scopes(&id.scopes);
        if !missing.is_empty() {
            anyhow::bail!(
                "The Slack token lacks these scopes: {}. Add them under OAuth & Permissions → User Token Scopes, reinstall the app, and paste the new token.",
                missing.join(", ")
            );
        }
        {
            let mut me = self.me.lock();
            me.id = id.user_id.clone();
            me.handle = id.user.clone();
        }
        self.resolve(std::slice::from_ref(&id.user_id)).await;
        self.refresh_chans(ctx).await?;
        Ok(())
    }

    /// Reads the conversation list again. New conversations are synced by
    /// the next poll (they start due).
    async fn refresh_chans(&self, ctx: &Context) -> anyhow::Result<Vec<String>> {
        let params = [
            ("types", "im,mpim,private_channel,public_channel".to_string()),
            ("exclude_archived", "true".to_string()),
            ("limit", "200".to_string()),
        ];
        let list = self.client.paginate("users.conversations", &params, "channels", MAX_CHANNEL_PAGES).await?;
        let chans: Vec<Chan> = list.iter().filter_map(Chan::from_json).collect();
        let users: Vec<String> = chans.iter().filter_map(|c| c.user.clone()).collect();
        self.resolve(&users).await;
        let handle = self.me.lock().handle.clone();
        let now = Instant::now();
        let mut map = self.chans.lock();
        let names = self.names.lock();
        let lookup = |id: &str| names.get(id).cloned();
        let keep: HashSet<&str> = chans.iter().map(|c| c.id.as_str()).collect();
        map.retain(|id, _| keep.contains(id.as_str()));
        let mut added = Vec::new();
        for c in chans {
            let title = c.title(&handle, &lookup);
            match map.get_mut(&c.id) {
                Some(state) => {
                    if state.title != title {
                        ctx.rename(&c.id, &title);
                    }
                    state.title = title;
                    state.chan = c;
                }
                None => {
                    let last = ctx.cursor(&cursor_key(&c.id)).and_then(|t| ts_millis(&t)).unwrap_or(0);
                    added.push(c.id.clone());
                    map.insert(c.id.clone(), ChanState { chan: c, title, last_activity: last, next_poll: now });
                }
            }
        }
        Ok(added)
    }

    /// Reads the conversation list again and syncs conversations that are new.
    async fn refresh_and_sync(&self, ctx: &Context) -> anyhow::Result<()> {
        for id in self.refresh_chans(ctx).await? {
            if let Err(e) = self.sync_chan(ctx, &id).await {
                tracing::debug!(chan = %id, "Slack could not sync a new conversation: {e:#}");
            }
        }
        Ok(())
    }

    /// Looks up display names for user IDs not seen yet (`users.info`).
    async fn resolve(&self, ids: &[String]) {
        let missing: Vec<String> = {
            let names = self.names.lock();
            let mut seen = HashSet::new();
            ids.iter()
                .filter(|id| !id.is_empty() && !names.contains_key(*id) && (id.starts_with('U') || id.starts_with('W')))
                .filter(|id| seen.insert((*id).clone()))
                .cloned()
                .collect()
        };
        for id in missing {
            let name = match self.client.call("users.info", &[("user", id.clone())]).await {
                Ok(v) => v.get("user").and_then(model::user_display_name).unwrap_or_else(|| id.clone()),
                Err(e) => {
                    tracing::debug!("Slack users.info {id} failed: {e:#}");
                    id.clone()
                }
            };
            self.names.lock().insert(id, name);
        }
    }

    fn name_of(&self, id: &str) -> Option<String> {
        self.names.lock().get(id).cloned()
    }

    fn channel_name(&self, id: &str) -> Option<String> {
        self.chans.lock().get(id).map(|c| c.chan.name.clone()).filter(|n| !n.is_empty())
    }

    fn chan(&self, id: &str) -> Option<(Chan, String)> {
        self.chans.lock().get(id).map(|s| (s.chan.clone(), s.title.clone()))
    }

    async fn resolve_messages(&self, msgs: &[SlackMessage]) {
        let mut ids = Vec::new();
        for m in msgs {
            if let Some(u) = &m.user {
                ids.push(u.clone());
            }
            ids.extend(m.mentions());
        }
        self.resolve(&ids).await;
    }

    fn map(&self, msg: &SlackMessage, chan: &Chan, title: &str, parent: Option<(&str, &str)>, read: bool) -> Option<IncomingMessage> {
        let me = self.me_id();
        let names = |id: &str| self.name_of(id);
        let channels = |id: &str| self.channel_name(id);
        let cx = MapContext { chan, title, me: &me, names: &names, channels: &channels, parent, read };
        model::to_incoming(msg, &cx)
    }

    /// The `(sender, text)` of a stored message, for a reply's quote line.
    fn stored_quote(&self, ctx: &Context, chan: &str, ts: &str) -> Option<(String, String)> {
        let id = Store::identifier(&[&self.account.id, &external_id(chan, ts)]);
        let m = ctx.store.message(&id).ok().flatten()?;
        Some((m.sender_name.clone(), text::split_reply(&m.body).1.to_string()))
    }

    fn stored(&self, ctx: &Context, ext: &str) -> Option<Message> {
        ctx.store.message(&Store::identifier(&[&self.account.id, ext])).ok().flatten()
    }

    /// Delivers a page of messages from one conversation. Messages older than
    /// `read_before` (a Slack ts) arrive read. Edits and reaction changes to
    /// messages already stored are applied too.
    fn deliver(&self, ctx: &Context, chan: &Chan, title: &str, msgs: &[SlackMessage], read_before: Option<&str>, parent: Option<&SlackMessage>) -> anyhow::Result<()> {
        let quote = parent.map(|p| {
            let names = |id: &str| self.name_of(id);
            let channels = |id: &str| self.channel_name(id);
            let who = if p.user.as_deref() == Some(self.me_id().as_str()) { "You".to_string() } else { model::sender_name(p, &MapContext { chan, title, me: "", names: &names, channels: &channels, parent: None, read: true }) };
            (who, model::render_text(&p.text, &names, &channels))
        });
        let mut batch = Vec::new();
        let mut extras = Vec::new();
        for m in msgs {
            let read = read_before.is_some_and(|r| ts_cmp(&m.ts, r) != std::cmp::Ordering::Greater);
            let q = if m.is_reply() {
                quote.clone().or_else(|| m.thread_ts.as_deref().and_then(|t| self.stored_quote(ctx, &chan.id, t)))
            } else {
                None
            };
            let Some(inc) = self.map(m, chan, title, q.as_ref().map(|(a, b)| (a.as_str(), b.as_str())), read) else { continue };
            if let Some(t) = m.thread_ts.as_deref().filter(|_| m.is_reply()) {
                self.parents.lock().insert(inc.external_id.clone(), t.to_string());
            }
            match self.stored(ctx, &inc.external_id) {
                Some(existing) => {
                    if m.edited.is_some() && existing.body != inc.body {
                        ctx.amend(&inc.external_id, &inc.body);
                    }
                    let r = model::reactions(m);
                    if existing.reactions != r {
                        ctx.react(&inc.external_id, &r);
                    }
                }
                None => {
                    let r = model::reactions(m);
                    if !r.is_empty() {
                        extras.push((inc.external_id.clone(), r));
                    }
                    batch.push(inc);
                }
            }
        }
        ctx.try_deliver_batch(&batch)?;
        for (id, r) in extras {
            ctx.react(&id, &r);
        }
        Ok(())
    }

    async fn history(&self, chan: &str, params: &[(&str, String)]) -> anyhow::Result<(Vec<SlackMessage>, bool)> {
        let mut p = vec![("channel", chan.to_string())];
        p.extend_from_slice(params);
        let v = self.client.call("conversations.history", &p).await?;
        let has_more = v.get("has_more").and_then(Value::as_bool).unwrap_or(false);
        Ok((SlackMessage::list(&v, "messages"), has_more))
    }

    /// The user's read marker in a conversation, from `conversations.info`.
    async fn last_read(&self, chan: &str) -> Option<String> {
        let v = self.client.call("conversations.info", &[("channel", chan.to_string())]).await.ok()?;
        v.get("channel").and_then(|c| c.get("last_read")).and_then(Value::as_str).filter(|t| !t.is_empty()).map(str::to_string)
    }

    /// Marks stored messages read up to the user's Slack read marker, so a
    /// read in another Slack client shows here. Asks Slack only when the
    /// conversation has unread messages.
    async fn import_read(&self, ctx: &Context, chan: &str) {
        let Ok(Some(conv)) = ctx.store.conversation_by_external(&self.account.id, chan) else { return };
        if conv.unread_count == 0 {
            return;
        }
        let Some(marker) = self.last_read(chan).await else { return };
        let Ok(Some((_, messages))) = ctx.store.conversation_tail(&conv.id, READ_TAIL) else { return };
        for m in messages.iter().filter(|m| !m.read && !m.outbound) {
            if let Some((_, ts)) = split_external_id(&m.external_id)
                && ts_cmp(ts, &marker) != std::cmp::Ordering::Greater
            {
                ctx.set_read(&m.external_id, true);
            }
        }
    }

    /// Remembers a thread and its newest reply.
    fn track_thread(&self, chan: &str, parent: &str, latest: &str) {
        let mut all = self.threads.lock();
        let entry = all.entry(chan.to_string()).or_default().entry(parent.to_string()).or_insert_with(|| latest.to_string());
        if ts_cmp(latest, entry) == std::cmp::Ordering::Greater {
            *entry = latest.to_string();
        }
    }

    /// Reads new replies of threads active lately whose parent was not on
    /// the page just read: a reply to an older thread does not bring the
    /// parent back to the newest page.
    async fn sync_active_threads(&self, ctx: &Context, chan: &Chan, title: &str, on_page: &HashSet<String>) {
        let picked = {
            let mut all = self.threads.lock();
            let tracked = all.entry(chan.id.clone()).or_default();
            pick_active_threads(tracked, on_page, now_millis())
        };
        for parent in picked {
            if let Err(e) = self.sync_thread(ctx, chan, title, &parent, None, None).await {
                tracing::debug!(chan = %chan.id, "Slack thread {parent} skipped: {e:#}");
            }
        }
    }

    /// Reads one conversation: the newest page, and older pages back to the
    /// saved cursor when there is a gap. On the first sync the page size is
    /// the backfill size and messages before the read marker arrive read.
    async fn sync_chan(&self, ctx: &Context, id: &str) -> anyhow::Result<()> {
        let Some((chan, title)) = self.chan(id) else { return Ok(()) };
        let key = cursor_key(id);
        let cursor = ctx.cursor(&key);
        let first = cursor.is_none();
        // An older gap left by an earlier poll continues first, so a long
        // absence fills over several polls instead of being dropped.
        let old_gap = self.fill_gap(ctx, &chan, &title).await?;
        let limit = if first { self.options.backfill } else { POLL_PAGE };
        let (mut msgs, mut has_more) = self.history(id, &[("limit", limit.to_string())]).await?;
        let mut new_gap = None;
        if let Some(c) = &cursor {
            // Every message on the page is new and there are more: page back
            // (`latest` = the oldest seen) until the saved cursor.
            let mut pages = 0;
            while has_more && msgs.iter().all(|m| ts_cmp(&m.ts, c) == std::cmp::Ordering::Greater) {
                let Some(oldest_seen) = msgs.iter().map(|m| m.ts.clone()).min_by(|a, b| ts_cmp(a, b)) else { break };
                if pages >= MAX_GAP_PAGES {
                    // Out of pages for this poll: remember where to go on.
                    new_gap = Some((old_gap.clone().map_or_else(|| c.clone(), |(low, _)| low), oldest_seen));
                    break;
                }
                let params = [("limit", "200".to_string()), ("oldest", c.clone()), ("latest", oldest_seen)];
                let (more, more_left) = self.history(id, &params).await?;
                if more.is_empty() {
                    break;
                }
                msgs.extend(more);
                has_more = more_left;
                pages += 1;
            }
        }
        let read_before = if first {
            let marker = if chan.kind.is_direct() || chan.kind == model::ChanKind::Private { self.last_read(id).await } else { None };
            // A channel without a read marker starts read, so joining a busy
            // channel does not flood the inbox.
            marker.or_else(|| (!chan.kind.is_direct()).then(|| "9999999999.999999".to_string()))
        } else {
            cursor.clone()
        };
        msgs.sort_by(|a, b| ts_cmp(&a.ts, &b.ts));
        self.resolve_messages(&msgs).await;
        self.deliver(ctx, &chan, &title, &msgs, read_before.as_deref(), None)?;
        self.sync_threads(ctx, &chan, &title, &msgs, read_before.as_deref()).await;
        if !first {
            let on_page: HashSet<String> = msgs.iter().filter(|m| m.is_parent()).map(|m| m.ts.clone()).collect();
            self.sync_active_threads(ctx, &chan, &title, &on_page).await;
            self.import_read(ctx, id).await;
        }
        if let Some((low, high)) = &new_gap {
            ctx.set_cursor(&gap_key(id), &format!("{low} {high}"));
        }
        if let Some(newest) = msgs.iter().filter(|m| !m.is_reply()).map(|m| m.ts.clone()).max_by(|a, b| ts_cmp(a, b))
            && cursor.as_deref().is_none_or(|c| ts_cmp(&newest, c) == std::cmp::Ordering::Greater)
        {
            ctx.set_cursor(&key, &newest);
            if let Some(ms) = ts_millis(&newest)
                && let Some(s) = self.chans.lock().get_mut(id)
            {
                s.last_activity = s.last_activity.max(ms);
            }
        } else if first {
            // An empty conversation: remember that it was read once.
            ctx.set_cursor(&key, "0");
        }
        Ok(())
    }

    /// Reads up to `MAX_GAP_PAGES` pages of a stored gap, newest first.
    /// Returns the gap that is still open afterwards.
    async fn fill_gap(&self, ctx: &Context, chan: &Chan, title: &str) -> anyhow::Result<Option<(String, String)>> {
        let gkey = gap_key(&chan.id);
        let Some(stored) = ctx.cursor(&gkey).filter(|g| !g.is_empty()) else { return Ok(None) };
        let Some((low, mut high)) = stored.split_once(' ').map(|(l, h)| (l.to_string(), h.to_string())) else {
            ctx.set_cursor(&gkey, "");
            return Ok(None);
        };
        let mut msgs = Vec::new();
        let mut open = true;
        for _ in 0..MAX_GAP_PAGES {
            let params = [("limit", "200".to_string()), ("oldest", low.clone()), ("latest", high.clone())];
            let (more, more_left) = self.history(&chan.id, &params).await?;
            let oldest = more.iter().map(|m| m.ts.clone()).min_by(|a, b| ts_cmp(a, b));
            msgs.extend(more);
            match oldest {
                Some(o) if more_left => high = o,
                _ => {
                    open = false;
                    break;
                }
            }
        }
        msgs.sort_by(|a, b| ts_cmp(&a.ts, &b.ts));
        self.resolve_messages(&msgs).await;
        // Everything in the gap is newer than the cursor it started from.
        self.deliver(ctx, chan, title, &msgs, Some(&low), None)?;
        self.sync_threads(ctx, chan, title, &msgs, Some(&low)).await;
        if open {
            ctx.set_cursor(&gkey, &format!("{low} {high}"));
            Ok(Some((low, high)))
        } else {
            ctx.set_cursor(&gkey, "");
            Ok(None)
        }
    }

    /// Reads replies of the thread parents in `msgs` that have new replies.
    async fn sync_threads(&self, ctx: &Context, chan: &Chan, title: &str, msgs: &[SlackMessage], read_before: Option<&str>) {
        for m in msgs.iter().filter(|m| m.is_parent()) {
            if let Some(l) = &m.latest_reply {
                self.track_thread(&chan.id, &m.ts, l);
            }
        }
        let threads: Vec<SlackMessage> = msgs
            .iter()
            .filter(|m| m.is_parent())
            .filter(|m| {
                let seen = ctx.cursor(&thread_key(&chan.id, &m.ts));
                match (&m.latest_reply, &seen) {
                    (Some(l), Some(s)) => ts_cmp(l, s) == std::cmp::Ordering::Greater,
                    (Some(_), None) => true,
                    _ => false,
                }
            })
            .rev()
            .take(self.options.max_threads)
            .cloned()
            .collect();
        for parent in threads {
            if let Err(e) = self.sync_thread(ctx, chan, title, &parent.ts, Some(&parent), read_before).await {
                tracing::debug!(chan = %chan.id, "Slack thread {} skipped: {e:#}", parent.ts);
            }
        }
    }

    /// Reads the replies of one thread after its saved cursor. Without
    /// `parent`, the parent comes from the `conversations.replies` answer.
    async fn sync_thread(
        &self,
        ctx: &Context,
        chan: &Chan,
        title: &str,
        parent_ts: &str,
        parent: Option<&SlackMessage>,
        read_before: Option<&str>,
    ) -> anyhow::Result<()> {
        let key = thread_key(&chan.id, parent_ts);
        let seen = ctx.cursor(&key);
        let mut params = vec![("channel", chan.id.clone()), ("ts", parent_ts.to_string()), ("limit", "200".to_string())];
        if let Some(s) = &seen {
            params.push(("oldest", s.clone()));
        }
        let all = self.client.paginate("conversations.replies", &params, "messages", MAX_THREAD_PAGES).await?;
        let msgs: Vec<SlackMessage> = all.iter().filter_map(SlackMessage::from_json).collect();
        let head = parent.cloned().or_else(|| msgs.iter().find(|m| m.ts == parent_ts && !m.is_reply()).cloned());
        let mut replies: Vec<SlackMessage> = msgs.into_iter().filter(SlackMessage::is_reply).collect();
        replies.sort_by(|a, b| ts_cmp(&a.ts, &b.ts));
        if let Some(last) = replies.last() {
            self.track_thread(&chan.id, parent_ts, &last.ts);
        }
        self.resolve_messages(&replies).await;
        let mut parent_list: Vec<SlackMessage> = head.into_iter().collect();
        self.resolve_messages(&parent_list).await;
        let read = read_before.map(str::to_string).or(seen.clone());
        let head = parent_list.pop();
        self.deliver(ctx, chan, title, &replies, read.as_deref(), head.as_ref())?;
        if let Some(last) = replies.last() {
            ctx.set_cursor(&key, &last.ts);
        } else if let Some(l) = head.as_ref().and_then(|h| h.latest_reply.as_ref())
            && seen.as_deref().is_none_or(|s| ts_cmp(l, s) == std::cmp::Ordering::Greater)
        {
            ctx.set_cursor(&key, l);
        }
        Ok(())
    }

    /// Syncs every conversation once, direct messages first.
    async fn sync_all(&self, ctx: &Context) -> anyhow::Result<()> {
        let mut ids: Vec<(u8, i64, String)> =
            self.chans.lock().values().map(|s| (s.chan.kind.priority(), -s.last_activity, s.chan.id.clone())).collect();
        ids.sort();
        for (_, _, id) in ids {
            if let Err(e) = self.sync_chan(ctx, &id).await {
                if let Some(a) = api::api_error(&e)
                    && a.is_auth()
                {
                    anyhow::bail!(a.describe());
                }
                tracing::warn!(chan = %id, "Slack sync skipped a conversation: {e:#}");
            }
        }
        self.reschedule_all();
        Ok(())
    }

    /// Syncs the conversations a socket outage most likely touched: direct
    /// messages and conversations active in the last day. Their cursors stay,
    /// so each costs one page. The rest wait for the safety pass.
    async fn catch_up(&self, ctx: &Context) -> anyhow::Result<()> {
        let ids = {
            let chans = self.chans.lock();
            catch_up_ids(chans.values().map(|s| (s.chan.id.as_str(), s.chan.kind.priority(), s.last_activity)), now_millis())
        };
        for id in ids {
            if let Err(e) = self.sync_chan(ctx, &id).await {
                if let Some(a) = api::api_error(&e)
                    && a.is_auth()
                {
                    anyhow::bail!(a.describe());
                }
                tracing::debug!(chan = %id, "Slack catch-up skipped a conversation: {e:#}");
            }
        }
        Ok(())
    }

    fn reschedule_all(&self) {
        let now = Instant::now();
        let now_ms = now_millis();
        for s in self.chans.lock().values_mut() {
            s.next_poll = now + poll_interval(self.options.poll, s.last_activity, now_ms, s.chan.kind.is_direct());
        }
    }

    /// Polls the conversations that are due, at most `POLL_BATCH` of them.
    async fn poll_due(&self, ctx: &Context) -> anyhow::Result<()> {
        let now = Instant::now();
        let mut due: Vec<(Instant, String)> =
            self.chans.lock().values().filter(|s| s.next_poll <= now).map(|s| (s.next_poll, s.chan.id.clone())).collect();
        due.sort();
        let mut failure = None;
        for (_, id) in due.into_iter().take(POLL_BATCH) {
            let result = self.sync_chan(ctx, &id).await;
            if let Some(s) = self.chans.lock().get_mut(&id) {
                s.next_poll = Instant::now() + poll_interval(self.options.poll, s.last_activity, now_millis(), s.chan.kind.is_direct());
            }
            if let Err(e) = result {
                if api::api_error(&e).is_some_and(ApiError::is_auth) {
                    return Err(e);
                }
                tracing::debug!(chan = %id, "Slack poll failed: {e:#}");
                failure = Some(e);
            }
        }
        match failure {
            Some(e) => ctx.status(ConnectorState::Error, Some(api::describe(&e))),
            None => ctx.status(ConnectorState::Live, None),
        }
        Ok(())
    }

    async fn apply(&self, ctx: &Context, ev: Event) {
        match ev {
            Event::Up => {
                let was = std::mem::replace(&mut *self.socket_live.lock(), true);
                if !was {
                    ctx.status(ConnectorState::Live, None);
                }
            }
            Event::Down => *self.socket_live.lock() = false,
            Event::Conversations => {
                if let Err(e) = self.refresh_and_sync(ctx).await {
                    tracing::debug!("Slack conversation refresh failed: {e:#}");
                }
            }
            Event::Message { channel, message } => self.apply_message(ctx, &channel, message).await,
            Event::Changed { channel, message } => {
                let Some((chan, title)) = self.chan(&channel) else { return };
                self.resolve_messages(std::slice::from_ref(&message)).await;
                let quote = message.thread_ts.as_deref().filter(|_| message.is_reply()).and_then(|t| self.stored_quote(ctx, &channel, t));
                if let Some(inc) = self.map(&message, &chan, &title, quote.as_ref().map(|(a, b)| (a.as_str(), b.as_str())), true) {
                    ctx.amend(&inc.external_id, &inc.body);
                    ctx.react(&inc.external_id, &model::reactions(&message));
                }
            }
            Event::Deleted { channel, ts } => ctx.redact(&external_id(&channel, &ts)),
            Event::Reaction { channel, ts, name, user, added } => {
                let ext = external_id(&channel, &ts);
                let emoji = model::reaction_emoji(&name);
                // The echo of a reaction sent from Birdsong: the engine stored it already.
                if added && user == self.me_id() && self.own_reactions.lock().remove(&(ext.clone(), emoji.clone())) {
                    return;
                }
                let Some(m) = self.stored(ctx, &ext) else { return };
                let mut r = m.reactions.clone();
                if added {
                    r.push(emoji);
                } else if let Some(i) = r.iter().position(|e| *e == emoji) {
                    r.remove(i);
                }
                ctx.react(&ext, &r);
            }
        }
    }

    async fn apply_message(&self, ctx: &Context, channel: &str, message: SlackMessage) {
        if self.chan(channel).is_none()
            && let Err(e) = self.refresh_and_sync(ctx).await
        {
            tracing::debug!("Slack conversation refresh failed: {e:#}");
        }
        let Some((chan, title)) = self.chan(channel) else { return };
        self.resolve_messages(std::slice::from_ref(&message)).await;
        let msgs = [message];
        if let Err(e) = self.deliver(ctx, &chan, &title, &msgs, None, None) {
            tracing::warn!("Slack could not save a live message: {e:#}");
            return;
        }
        let [message] = msgs;
        if let Some(parent) = message.thread_ts.as_deref().filter(|_| message.is_reply()) {
            let key = thread_key(channel, parent);
            if ctx.cursor(&key).is_none_or(|s| ts_cmp(&message.ts, &s) == std::cmp::Ordering::Greater) {
                ctx.set_cursor(&key, &message.ts);
            }
            return;
        }
        let key = cursor_key(channel);
        if ctx.cursor(&key).is_some_and(|c| ts_cmp(&message.ts, &c) == std::cmp::Ordering::Greater) {
            ctx.set_cursor(&key, &message.ts);
        }
        if let Some(ms) = ts_millis(&message.ts)
            && let Some(s) = self.chans.lock().get_mut(channel)
        {
            s.last_activity = s.last_activity.max(ms);
        }
    }

    /// The `ts` of the thread a reply to `to` belongs in.
    async fn thread_for(&self, to: &Message) -> Option<(String, String)> {
        let (chan, ts) = split_external_id(&to.external_id)?;
        if let Some(p) = self.parents.lock().get(&to.external_id) {
            return Some((chan.to_string(), p.clone()));
        }
        // `conversations.replies` takes any message in a thread and returns it
        // with `thread_ts` set to the parent.
        let v = self
            .client
            .call("conversations.replies", &[("channel", chan.to_string()), ("ts", ts.to_string()), ("limit", "1".to_string())])
            .await
            .ok();
        let parent = v
            .as_ref()
            .and_then(|v| v.get("messages"))
            .and_then(Value::as_array)
            .and_then(|a| a.iter().find(|m| m.get("ts").and_then(Value::as_str) == Some(ts)))
            .and_then(|m| m.get("thread_ts"))
            .and_then(Value::as_str)
            .unwrap_or(ts)
            .to_string();
        Some((chan.to_string(), parent))
    }

    async fn post(&self, channel: &str, body: &str, thread: Option<&str>) -> anyhow::Result<()> {
        let mut params = vec![("channel", channel.to_string()), ("text", model::escape_outgoing(body))];
        if let Some(t) = thread {
            params.push(("thread_ts", t.to_string()));
        }
        let v = self.client.call("chat.postMessage", &params).await.map_err(|e| anyhow::anyhow!(api::describe(&e)))?;
        let ctx = self.ctx.lock().clone();
        if let (Some(ctx), Some(msg)) = (ctx, v.get("message").and_then(SlackMessage::from_json)) {
            let mut msg = msg;
            if msg.user.is_none() {
                msg.user = Some(self.me_id());
            }
            if let Some(t) = thread {
                msg.thread_ts.get_or_insert_with(|| t.to_string());
            }
            if let Some((chan, title)) = self.chan(channel) {
                let _ = self.deliver(&ctx, &chan, &title, &[msg], None, None);
            }
        }
        Ok(())
    }
}

#[async_trait]
impl Connector for SlackConnector {
    fn account(&self) -> &Account {
        &self.inner.account
    }

    async fn run(&self, ctx: Context) -> anyhow::Result<()> {
        let inner = &self.inner;
        *inner.ctx.lock() = Some(ctx.clone());
        ctx.status(ConnectorState::Connecting, None);
        inner.start(&ctx).await?;

        let (tx, mut feed) = tokio::sync::mpsc::unbounded_channel();
        let _listener = inner.app.clone().map(|app| AbortOnDrop(tokio::spawn(socket::listen(app, tx.clone()))));
        drop(tx);

        inner.sync_all(&ctx).await?;
        ctx.status(ConnectorState::Live, None);
        if inner.options.poll.is_zero() {
            return Ok(());
        }

        let mut last_refresh = Instant::now();
        let mut last_pass = Instant::now();
        // One timer for the whole loop: a busy socket must not keep pushing
        // the refresh and the safety pass back.
        let mut ticker = tokio::time::interval(inner.options.poll.min(Duration::from_secs(15)));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        ticker.tick().await;
        let mut feed_open = inner.app.is_some();
        // Set when the socket dropped: the next `Up` means events were missed.
        let mut dropped = false;
        loop {
            let event = if feed_open {
                tokio::select! {
                    ev = feed.recv() => ev,
                    _ = ticker.tick() => None,
                }
            } else {
                ticker.tick().await;
                None
            };
            let had_event = event.is_some();
            if feed_open && event.is_none() && feed.is_closed() {
                feed_open = false;
            }
            if let Some(first) = event {
                let mut events = vec![first];
                tokio::time::sleep(EVENT_SETTLE).await;
                while let Ok(ev) = feed.try_recv() {
                    events.push(ev);
                }
                let mut reconnected = false;
                for ev in events {
                    match ev {
                        Event::Down => dropped = true,
                        Event::Up if dropped => {
                            dropped = false;
                            reconnected = true;
                        }
                        _ => {}
                    }
                    inner.apply(&ctx, ev).await;
                }
                if reconnected {
                    // Events sent while the socket was down are gone: read the
                    // likely ones now from their cursors; the safety pass gets the rest.
                    inner.catch_up(&ctx).await?;
                }
            }
            if last_refresh.elapsed() >= CHANNEL_REFRESH {
                last_refresh = Instant::now();
                if let Err(e) = inner.refresh_and_sync(&ctx).await {
                    if api::api_error(&e).is_some_and(ApiError::is_auth) {
                        anyhow::bail!(api::describe(&e));
                    }
                    ctx.status(ConnectorState::Error, Some(api::describe(&e)));
                }
            }
            if *inner.socket_live.lock() {
                if last_pass.elapsed() >= SAFETY_PASS {
                    inner.sync_all(&ctx).await?;
                    last_pass = Instant::now();
                }
                continue;
            }
            if had_event {
                continue;
            }
            if let Err(e) = inner.poll_due(&ctx).await {
                anyhow::bail!(api::describe(&e));
            }
        }
    }

    async fn send(&self, conversation: &Conversation, body: &str, _envelope: Option<&MailEnvelope>) -> anyhow::Result<()> {
        self.inner.post(&conversation.external_id, body, None).await
    }

    async fn reply(&self, conversation: &Conversation, body: &str, to: &Message) -> anyhow::Result<()> {
        let thread = self.inner.thread_for(to).await.filter(|(c, _)| *c == conversation.external_id).map(|(_, t)| t);
        self.inner.post(&conversation.external_id, body, thread.as_deref()).await
    }

    fn threads_replies(&self) -> bool {
        true
    }

    fn supports_reactions(&self) -> bool {
        true
    }

    async fn react(&self, conversation: &Conversation, to: &Message, emoji: &str) -> anyhow::Result<()> {
        let (_, ts) = split_external_id(&to.external_id).ok_or_else(|| anyhow::anyhow!("not a Slack message"))?;
        let name = model::reaction_name(emoji);
        let params = [("channel", conversation.external_id.clone()), ("timestamp", ts.to_string()), ("name", name)];
        match self.inner.client.call("reactions.add", &params).await {
            Ok(_) => {}
            Err(e) if api::api_error(&e).is_some_and(|a| a.code == "already_reacted") => return Ok(()),
            Err(e) => anyhow::bail!(api::describe(&e)),
        }
        if *self.inner.socket_live.lock() {
            let emoji = model::reaction_emoji(&model::reaction_name(emoji));
            self.inner.own_reactions.lock().insert((to.external_id.clone(), emoji));
        }
        // Without Socket Mode no event will echo the reaction back.
        if !*self.inner.socket_live.lock()
            && let Some(ctx) = self.inner.ctx.lock().clone()
            && let Some(m) = self.inner.stored(&ctx, &to.external_id)
        {
            let mut r = m.reactions.clone();
            r.push(model::reaction_emoji(&model::reaction_name(emoji)));
            ctx.react(&to.external_id, &r);
        }
        Ok(())
    }

    async fn mark_read(&self, conversation: &Conversation) -> anyhow::Result<()> {
        // `conversations.mark` needs the *:write scopes. Apps made from an
        // older manifest lack them; there this quietly does nothing.
        let Some(ctx) = self.inner.ctx.lock().clone() else { return Ok(()) };
        let Some(ts) = ctx.cursor(&cursor_key(&conversation.external_id)).filter(|t| t != "0") else { return Ok(()) };
        if let Err(e) = self.inner.client.call("conversations.mark", &[("channel", conversation.external_id.clone()), ("ts", ts)]).await {
            tracing::debug!("Slack conversations.mark skipped: {e:#}");
        }
        Ok(())
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// Older threads to check for new replies: active within
/// `ACTIVE_THREAD_WINDOW`, not on the page just read, newest first, at most
/// `ACTIVE_THREAD_CHECKS`. Threads past the window are forgotten.
pub fn pick_active_threads(tracked: &mut HashMap<String, String>, on_page: &HashSet<String>, now: i64) -> Vec<String> {
    tracked.retain(|_, latest| ts_millis(latest).is_some_and(|ms| now.saturating_sub(ms) <= ACTIVE_THREAD_WINDOW));
    let mut active: Vec<(&String, &String)> = tracked.iter().filter(|(parent, _)| !on_page.contains(*parent)).collect();
    active.sort_by(|a, b| ts_cmp(b.1, a.1));
    active.into_iter().take(ACTIVE_THREAD_CHECKS).map(|(p, _)| p.clone()).collect()
}

/// Conversations to read after a socket reconnect, from (id, priority,
/// last activity): direct messages and any conversation active within
/// `CATCH_UP_WINDOW`, direct ones first, then the most recent.
pub fn catch_up_ids<'a>(chans: impl Iterator<Item = (&'a str, u8, i64)>, now: i64) -> Vec<String> {
    let mut picked: Vec<(bool, i64, String)> = chans
        .filter(|(_, prio, last)| *prio <= 1 || now.saturating_sub(*last) <= CATCH_UP_WINDOW)
        .map(|(id, prio, last)| (prio > 1, -last, id.to_string()))
        .collect();
    picked.sort();
    picked.into_iter().map(|(_, _, id)| id).collect()
}

/// The required scopes a token lacks. An empty `granted` list (Slack sent no
/// `x-oauth-scopes` header) is taken as complete; a call will say otherwise.
pub fn missing_scopes(granted: &[String]) -> Vec<&'static str> {
    if granted.is_empty() {
        return Vec::new();
    }
    REQUIRED_SCOPES.iter().copied().filter(|s| !granted.iter().any(|g| g == s)).collect()
}

/// A checked workspace, ready to save as an account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workspace {
    pub identity: Identity,
    pub display_name: Option<String>,
    /// An app-level token was given and Socket Mode accepted it.
    pub live: bool,
}

impl Workspace {
    pub fn status_line(&self) -> String {
        let who = self.display_name.as_deref().unwrap_or(&self.identity.user);
        let live = if self.live { "Live updates are on." } else { "No app-level token, so Birdsong checks for new messages every 30 seconds." };
        format!("Connected to {} as {who}. {live}", self.identity.team)
    }
}

/// Checks the tokens the user pasted: the user token with `auth.test` and its
/// scopes, and the app-level token (if any) by opening a Socket Mode URL.
pub async fn verify(user_token: &str, app_token: Option<&str>) -> anyhow::Result<Workspace> {
    verify_with(api::DEFAULT_BASE_URL, user_token, app_token).await
}

pub async fn verify_with(base: &str, user_token: &str, app_token: Option<&str>) -> anyhow::Result<Workspace> {
    let token = user_token.trim();
    if token.starts_with("xoxb-") {
        anyhow::bail!("That is a bot token (xoxb-). Paste the User OAuth Token, which starts with xoxp-.");
    }
    if token.starts_with("xapp-") {
        anyhow::bail!("That is an app-level token (xapp-). Paste it in the second field; the first needs the User OAuth Token (xoxp-).");
    }
    if !token.starts_with("xoxp-") {
        anyhow::bail!("A Slack user token starts with xoxp-. Copy the User OAuth Token from OAuth & Permissions.");
    }
    let client = SlackClient::with_base(base, token);
    let identity = client.auth_test().await.map_err(|e| anyhow::anyhow!(api::describe(&e)))?;
    let missing = missing_scopes(&identity.scopes);
    if !missing.is_empty() {
        anyhow::bail!(
            "The token lacks these scopes: {}. Add them under OAuth & Permissions → User Token Scopes, reinstall the app, and copy the new token.",
            missing.join(", ")
        );
    }
    let display_name = client
        .call("users.info", &[("user", identity.user_id.clone())])
        .await
        .ok()
        .and_then(|v| v.get("user").and_then(model::user_display_name));
    let app = app_token.map(str::trim).filter(|t| !t.is_empty());
    let live = match app {
        None => false,
        Some(t) if !t.starts_with("xapp-") => anyhow::bail!("An app-level token starts with xapp-. Leave the field empty to skip live updates."),
        Some(t) => {
            SlackClient::with_base(base, t).call("apps.connections.open", &[]).await.map_err(|e| {
                anyhow::anyhow!(
                    "The app-level token did not work ({}). Check that Socket Mode is on and the token has the connections:write scope.",
                    api::describe(&e)
                )
            })?;
            true
        }
    };
    Ok(Workspace { identity, display_name, live })
}

/// The account config for a checked workspace.
pub fn account_config(ws: &Workspace) -> AccountConfig {
    let id = &ws.identity;
    let label = if id.team.trim().is_empty() { "Slack".to_string() } else { id.team.clone() };
    AccountConfig {
        id: AccountConfig::make_id(&format!("slack {label}"), &id.team_id),
        kind: ConfigKind::Slack,
        label,
        color: Some("#4A154B".into()),
        address: id.user_id.clone(),
        display_name: ws.display_name.clone().or_else(|| Some(id.user.clone())),
        auth: None,
        imap: None,
        smtp: None,
        mailbox: None,
        backfill: None,
        oauth_client_id: None,
        oauth_provider: None,
        homeserver: Some(id.url.clone()).filter(|u| !u.is_empty()),
        presents_as: None,
        live_interval: None,
        space: None,
    }
}

/// Saves the tokens for an account; an empty app token removes an old one.
pub fn save_tokens(account_id: &str, user_token: &str, app_token: Option<&str>) -> anyhow::Result<()> {
    secrets::set(&secrets::key(account_id, Purpose::ChatToken), user_token.trim())
        .map_err(|e| anyhow::anyhow!("could not save the Slack token: {e}"))?;
    match app_token.map(str::trim).filter(|t| !t.is_empty()) {
        Some(t) => secrets::set(&secrets::key(account_id, Purpose::ChatAppToken), t)
            .map_err(|e| anyhow::anyhow!("could not save the Slack app-level token: {e}"))?,
        None => secrets::delete(&secrets::key(account_id, Purpose::ChatAppToken)),
    }
    Ok(())
}
