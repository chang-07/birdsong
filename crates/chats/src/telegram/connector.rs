//! The Telegram connector: load the saved session, backfill recent history
//! from the dialog list, then follow live updates.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use birdsong_core::{Account, Connector, ConnectorState, Context, Conversation, IncomingMessage, MailEnvelope, Message, Store};
use grammers_client::Client;
use grammers_client::media::Media;
use grammers_client::message::InputMessage;
use grammers_client::peer::{Dialog, Peer};
use grammers_client::session::types::{PeerId, PeerRef};
use grammers_client::tl;
use grammers_client::update::Update;
use parking_lot::Mutex;

use super::keys::AppKeys;
use super::map::{self, ChatKind, Problem, TgMessage};
use super::net::{Running, explain, flood_wait, problem};
use super::session::FileSession;

/// Chats whose last message is older than this are not backfilled.
const BACKFILL_DAYS: i64 = 30;
/// Most messages read per chat on the first sync.
const FIRST_SYNC_PER_CHAT: usize = 50;
/// Most messages read per chat when catching up from a saved cursor.
const CATCH_UP_PER_CHAT: usize = 200;
/// Most dialogs looked at per sync, newest first (pinned chats come first).
const MAX_DIALOGS: usize = 400;
/// Shortest gap between two saves of the update state while updates arrive.
const SAVE_STATE_EVERY: Duration = Duration::from_secs(30);
/// Messages scanned when applying a read mark from another device.
const READ_SCAN: i64 = 300;

pub struct TelegramConnector {
    account: Account,
    live: Arc<Mutex<Option<Arc<Running>>>>,
    /// The running sync's context, so `send` can store the sent message at
    /// once instead of waiting for its update to come back.
    ctx: Mutex<Option<Context>>,
}

impl TelegramConnector {
    pub fn new(account: Account) -> Self {
        Self { account, live: Arc::default(), ctx: Mutex::default() }
    }

    fn running(&self) -> anyhow::Result<Arc<Running>> {
        self.live.lock().clone().ok_or_else(|| anyhow::anyhow!("Telegram is still connecting. Try again in a moment."))
    }

    async fn peer_ref(running: &Running, conversation: &Conversation) -> anyhow::Result<PeerRef> {
        let id = map::parse_thread_key(&conversation.external_id)
            .and_then(PeerId::from_bot_api_dialog_id)
            .ok_or_else(|| anyhow::anyhow!("not a Telegram chat: {}", conversation.external_id))?;
        use grammers_client::session::Session as _;
        running
            .session
            .peer_ref(id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("Birdsong doesn't know this chat yet. Wait for Telegram to finish syncing and try again."))
    }

    async fn deliver_sent(&self, sent: &grammers_client::message::Message, conversation: &Conversation) {
        let ctx = self.ctx.lock().clone();
        if let Some(ctx) = ctx {
            let m = extract(sent, &conversation.title);
            if let Some(mut incoming) = map::incoming(&m, &self.account, None) {
                quote_reply(&ctx, &m, &mut incoming);
                ctx.deliver(incoming);
            }
        }
    }

    /// Connect, backfill, then apply live updates until something stops it.
    async fn follow(&self, ctx: &Context) -> Stop {
        ctx.status(ConnectorState::Connecting, None);
        let Some(keys) = AppKeys::load() else {
            return Stop::SignedOut("The Telegram api_id and api_hash are missing. Remove the account and add Telegram again.".into());
        };
        let session = match FileSession::for_account(&self.account.id) {
            Ok(Some(s)) if s.has_auth_key() => s,
            Ok(_) => return Stop::SignedOut("No Telegram session is saved. Remove the account and add Telegram again to sign in.".into()),
            Err(e) => {
                return Stop::SignedOut(format!("The saved Telegram session can't be read ({e:#}). Remove the account and sign in again."));
            }
        };
        let mut running = Running::start(&keys, Arc::new(session));
        let Some(updates) = running.updates.take() else { return Stop::Retry(anyhow::anyhow!("Telegram update channel missing")) };
        let running = Arc::new(running);

        match running.client.is_authorized().await {
            Ok(true) => {}
            Ok(false) => return Stop::SignedOut("Telegram signed this session out. Remove the account and add Telegram again to sign in again.".into()),
            Err(e) => return Stop::from(&e),
        }

        *self.live.lock() = Some(running.clone());
        let _clear = ClearOnDrop(self.live.clone());
        *self.ctx.lock() = Some(ctx.clone());

        let sync = Syncer { ctx: ctx.clone(), account: self.account.clone(), client: running.client.clone() };
        loop {
            match sync.dialogs().await {
                Ok(()) => break,
                // Asking again before the wait ends only makes it longer.
                Err(e) if let Some(secs) = flood_wait(&e) => wait_out_flood(ctx, secs).await,
                Err(e) => return Stop::from(&e),
            }
        }
        let _ = running.session.flush();

        let mut stream = match running.client.stream_updates(updates, Running::updates_configuration()).await {
            Ok(s) => s,
            Err(e) => return Stop::Retry(anyhow::anyhow!("could not follow Telegram updates: {e}")),
        };
        ctx.status(ConnectorState::Live, None);
        // `UpdateStream::next` is not cancel-safe, so it is never raced
        // against a timer; the update state is saved between updates instead.
        let mut saved = tokio::time::Instant::now();
        loop {
            match stream.next().await {
                Ok(u) => sync.apply(u).await,
                Err(e) if let Some(secs) = flood_wait(&e) => {
                    wait_out_flood(ctx, secs).await;
                    ctx.status(ConnectorState::Live, None);
                }
                Err(e) => return Stop::from(&e),
            }
            if saved.elapsed() >= SAVE_STATE_EVERY {
                saved = tokio::time::Instant::now();
                if let Err(e) = stream.sync_update_state().await {
                    tracing::warn!(account = %ctx.account_id, "could not record the Telegram update state: {e}");
                }
                if let Err(e) = running.session.flush() {
                    tracing::warn!(account = %ctx.account_id, "could not save the Telegram session: {e:#}");
                }
            }
        }
    }
}

/// Shows the flood wait and sleeps through it (capped by `MAX_FLOOD_SLEEP`).
async fn wait_out_flood(ctx: &Context, secs: u32) {
    tracing::info!(account = %ctx.account_id, "Telegram asked to wait {secs} s");
    ctx.status(ConnectorState::Error, Some(map::flood_status(secs)));
    tokio::time::sleep(map::flood_sleep(secs)).await;
}

/// Why `follow` returned.
enum Stop {
    /// The session no longer works; the user must sign in again.
    SignedOut(String),
    /// Anything else; the supervisor restarts the connector after a delay.
    Retry(anyhow::Error),
}

impl From<&grammers_client::InvocationError> for Stop {
    fn from(e: &grammers_client::InvocationError) -> Self {
        match problem(e) {
            Problem::SignedOut(why) => Self::SignedOut(why),
            Problem::Other(why) => Self::Retry(anyhow::anyhow!(why)),
        }
    }
}

struct ClearOnDrop(Arc<Mutex<Option<Arc<Running>>>>);

impl Drop for ClearOnDrop {
    fn drop(&mut self) {
        self.0.lock().take();
    }
}

#[async_trait]
impl Connector for TelegramConnector {
    fn account(&self) -> &Account {
        &self.account
    }

    async fn run(&self, ctx: Context) -> anyhow::Result<()> {
        match self.follow(&ctx).await {
            Stop::Retry(e) => Err(e),
            Stop::SignedOut(why) => {
                // Only a new sign-in helps, so keep the message up and don't retry.
                ctx.status(ConnectorState::Error, Some(why));
                std::future::pending::<()>().await;
                Ok(())
            }
        }
    }

    async fn send(&self, conversation: &Conversation, body: &str, _envelope: Option<&MailEnvelope>) -> anyhow::Result<()> {
        let running = self.running()?;
        let peer = Self::peer_ref(&running, conversation).await?;
        let sent = running.client.send_message(peer, InputMessage::new().text(body)).await.map_err(|e| anyhow::anyhow!(explain(&e)))?;
        self.deliver_sent(&sent, conversation).await;
        Ok(())
    }

    async fn reply(&self, conversation: &Conversation, body: &str, to: &Message) -> anyhow::Result<()> {
        let running = self.running()?;
        let peer = Self::peer_ref(&running, conversation).await?;
        let input = InputMessage::new().text(body).reply_to(map::message_id(&to.external_id));
        let sent = running.client.send_message(peer, input).await.map_err(|e| anyhow::anyhow!(explain(&e)))?;
        self.deliver_sent(&sent, conversation).await;
        Ok(())
    }

    fn threads_replies(&self) -> bool {
        true
    }

    fn supports_reactions(&self) -> bool {
        true
    }

    async fn react(&self, conversation: &Conversation, to: &Message, emoji: &str) -> anyhow::Result<()> {
        let running = self.running()?;
        let peer = Self::peer_ref(&running, conversation).await?;
        let id = map::message_id(&to.external_id).ok_or_else(|| anyhow::anyhow!("not a Telegram message"))?;
        running.client.send_reactions(peer, id, emoji).await.map_err(|e| anyhow::anyhow!(explain(&e)))?;
        Ok(())
    }

    async fn send_file(&self, conversation: &Conversation, path: &std::path::Path, caption: Option<&str>) -> anyhow::Result<()> {
        let running = self.running()?;
        let peer = Self::peer_ref(&running, conversation).await?;
        let uploaded = running.client.upload_file(path).await?;
        let input = InputMessage::new().text(caption.unwrap_or_default()).file(uploaded);
        let sent = running.client.send_message(peer, input).await.map_err(|e| anyhow::anyhow!(explain(&e)))?;
        self.deliver_sent(&sent, conversation).await;
        Ok(())
    }

    async fn mark_read(&self, conversation: &Conversation) -> anyhow::Result<()> {
        let running = self.running()?;
        let peer = Self::peer_ref(&running, conversation).await?;
        running.client.mark_as_read(peer).await.map_err(|e| anyhow::anyhow!(explain(&e)))?;
        Ok(())
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// One run's sync work.
struct Syncer {
    ctx: Context,
    account: Account,
    client: Client,
}

fn cursor_key(chat_id: i64) -> String {
    format!("tg-last:{chat_id}")
}

/// Messages after the first id and before the second are not read yet: a
/// catch-up ran out of its limit. Empty means none.
fn gap_key(chat_id: i64) -> String {
    format!("tg-gap:{chat_id}")
}

fn parse_gap(raw: &str) -> Option<(i32, i32)> {
    let (low, high) = raw.split_once(' ')?;
    Some((low.parse().ok()?, high.parse().ok()?))
}

impl Syncer {
    /// Walk the dialog list and fetch what each recent chat has that the store
    /// doesn't, then apply its read mark.
    async fn dialogs(&self) -> Result<(), grammers_client::InvocationError> {
        let cutoff = chrono::Utc::now().timestamp() - BACKFILL_DAYS * 86_400;
        let mut dialogs = self.client.iter_dialogs();
        let mut seen = 0;
        while let Some(dialog) = dialogs.next().await? {
            seen += 1;
            if seen > MAX_DIALOGS {
                break;
            }
            if let Err(e) = self.dialog(&dialog, cutoff).await {
                // A flood wait covers every chat: going on would only extend it.
                if matches!(problem(&e), Problem::SignedOut(_)) || flood_wait(&e).is_some() {
                    return Err(e);
                }
                tracing::warn!(account = %self.ctx.account_id, "telegram: skipped a chat: {}", explain(&e));
            }
        }
        Ok(())
    }

    async fn dialog(&self, dialog: &Dialog, cutoff: i64) -> Result<(), grammers_client::InvocationError> {
        let tl::enums::Dialog::Dialog(raw) = &dialog.raw else { return Ok(()) };
        let Some(chat_id) = dialog.peer_id().bot_api_dialog_id() else { return Ok(()) };
        let title = peer_title(dialog.peer());
        let key = map::thread_key(chat_id);
        let last_date = dialog.last_message.as_ref().map_or(0, |m| m.date().as_second());
        let cursor = self.ctx.cursor(&cursor_key(chat_id)).and_then(|c| c.parse::<i32>().ok());
        let known = self.ctx.store.conversation_by_external(&self.ctx.account_id, &key).ok().flatten();
        if let Some(c) = &known
            && c.title != title
        {
            self.ctx.rename(&key, &title);
        }
        let fresh = raw.top_message > cursor.unwrap_or(0) && (last_date >= cutoff || cursor.is_some());
        let gap = self.ctx.cursor(&gap_key(chat_id)).as_deref().and_then(parse_gap);
        if (fresh || gap.is_some()) && let Ok(Some(peer)) = dialog.peer().to_ref().await {
            // The low end of a gap still open after this pass, if any.
            let mut open_low = None;
            if let Some((low, high)) = gap {
                // An older gap continues first, so a long absence fills over
                // several syncs instead of being dropped.
                let (page, complete) = self.read_back(peer, high, Some(low), i64::MIN, CATCH_UP_PER_CHAT).await?;
                if self.deliver_page(&page, &title, raw.read_inbox_max_id) {
                    match page.first() {
                        Some(oldest) if !complete => {
                            self.ctx.set_cursor(&gap_key(chat_id), &format!("{low} {}", oldest.id()));
                            open_low = Some(low);
                        }
                        _ => self.ctx.set_cursor(&gap_key(chat_id), ""),
                    }
                } else {
                    open_low = Some(low);
                }
            }
            if fresh {
                let limit = if cursor.is_some() { CATCH_UP_PER_CHAT } else { FIRST_SYNC_PER_CHAT };
                // The first sync stops at the cutoff; catching up stops at the cursor.
                let floor = if cursor.is_some() { i64::MIN } else { cutoff };
                let (page, complete) = self.read_back(peer, 0, cursor, floor, limit).await?;
                if self.deliver_page(&page, &title, raw.read_inbox_max_id) {
                    if !complete
                        && let Some(c) = cursor
                        && let Some(oldest) = page.first()
                    {
                        // More than one page since the cursor: keep the rest as a gap.
                        let low = open_low.unwrap_or(c);
                        self.ctx.set_cursor(&gap_key(chat_id), &format!("{low} {}", oldest.id()));
                    }
                    self.ctx.set_cursor(&cursor_key(chat_id), &raw.top_message.to_string());
                }
            }
        } else if cursor.is_none() && last_date < cutoff {
            // Too old to backfill; remember the top so a later sync only reads new messages.
            self.ctx.set_cursor(&cursor_key(chat_id), &raw.top_message.to_string());
        }
        apply_read(&self.ctx, chat_id, raw.read_inbox_max_id);
        Ok(())
    }

    /// Reads up to `limit` messages older than `before` (0 = the newest),
    /// stopping at `stop_at` or before `floor`. Returns them oldest first, and
    /// whether the read reached its stop rather than the limit.
    async fn read_back(
        &self,
        peer: PeerRef,
        before: i32,
        stop_at: Option<i32>,
        floor: i64,
        limit: usize,
    ) -> Result<(Vec<grammers_client::message::Message>, bool), grammers_client::InvocationError> {
        let mut iter = self.client.iter_messages(peer).offset_id(before).limit(limit);
        let mut page = Vec::new();
        let mut stopped = false;
        while let Some(m) = iter.next().await? {
            if stop_at.is_some_and(|c| m.id() <= c) || m.date().as_second() < floor {
                stopped = true;
                break;
            }
            page.push(m);
        }
        let complete = stopped || page.len() < limit;
        page.reverse();
        Ok((page, complete))
    }

    /// Maps and stores one page; true when the store took it.
    fn deliver_page(&self, page: &[grammers_client::message::Message], title: &str, read_max: i32) -> bool {
        let batch: Vec<IncomingMessage> = page
            .iter()
            .filter_map(|m| {
                let t = extract(m, title);
                let mut incoming = map::incoming(&t, &self.account, Some(read_max))?;
                quote_reply_in(&self.ctx, &t, page, &mut incoming);
                Some(incoming)
            })
            .collect();
        self.ctx.try_deliver_batch(&batch).is_ok()
    }

    async fn apply(&self, update: Update) {
        match update {
            Update::NewMessage(m) => {
                let title = m.peer().map(peer_title).or_else(|| self.stored_title(&m)).unwrap_or_else(|| "Telegram".into());
                let t = extract(&m, &title);
                if let Some(mut incoming) = map::incoming(&t, &self.account, None) {
                    quote_reply(&self.ctx, &t, &mut incoming);
                    if self.ctx.try_deliver_batch(std::slice::from_ref(&incoming)).is_ok() {
                        let key = cursor_key(t.chat_id);
                        if self.ctx.cursor(&key).and_then(|c| c.parse::<i32>().ok()).is_none_or(|c| t.id > c) {
                            self.ctx.set_cursor(&key, &t.id.to_string());
                        }
                    }
                }
            }
            Update::MessageEdited(m) => {
                let t = extract(&m, "");
                if let Some(body) = map::body(&t) {
                    self.ctx.amend(&map::external_id(t.chat_id, t.id), &body);
                }
            }
            Update::MessageDeleted(d) => {
                for id in map::deleted_ids(d.channel_id().map(map::channel_chat_id), d.messages()) {
                    self.ctx.redact(&id);
                }
            }
            Update::Raw(raw) => match &raw.raw {
                tl::enums::Update::ReadHistoryInbox(u) => {
                    if let Some(chat) = PeerId::from(u.peer.clone()).bot_api_dialog_id() {
                        apply_read(&self.ctx, chat, u.max_id);
                    }
                }
                tl::enums::Update::ReadChannelInbox(u) => apply_read(&self.ctx, map::channel_chat_id(u.channel_id), u.max_id),
                _ => {}
            },
            _ => {}
        }
    }

    fn stored_title(&self, m: &grammers_client::message::Message) -> Option<String> {
        let key = map::thread_key(m.peer_id().bot_api_dialog_id()?);
        self.ctx.store.conversation_by_external(&self.ctx.account_id, &key).ok().flatten().map(|c| c.title)
    }
}

/// Mark stored incoming messages up to `max_id` as read, after the user read
/// them in another Telegram app.
fn apply_read(ctx: &Context, chat_id: i64, max_id: i32) {
    let key = map::thread_key(chat_id);
    let Ok(Some(conversation)) = ctx.store.conversation_by_external(&ctx.account_id, &key) else { return };
    if conversation.unread_count == 0 {
        return;
    }
    let Ok(Some((_, messages))) = ctx.store.conversation_tail(&conversation.id, READ_SCAN) else { return };
    for m in messages.iter().filter(|m| !m.read && !m.outbound) {
        if map::message_id(&m.external_id).is_some_and(|id| id <= max_id) {
            ctx.set_read(&m.external_id, true);
        }
    }
}

/// Prefix a reply with the message it answers, when that message is stored.
fn quote_reply(ctx: &Context, m: &TgMessage, incoming: &mut IncomingMessage) {
    let Some(reply_to) = m.reply_to else { return };
    let id = Store::identifier(&[&ctx.account_id, &map::external_id(m.chat_id, reply_to)]);
    if let Ok(Some(original)) = ctx.store.message(&id) {
        let who = if original.outbound { "You".to_string() } else { original.sender_name.clone() };
        let quoted = birdsong_core::text::split_reply(&original.body).1.to_string();
        incoming.body = birdsong_core::text::with_reply(&incoming.body, &who, &quoted);
    }
}

/// Like `quote_reply`, but also looks in the page being delivered.
fn quote_reply_in(
    ctx: &Context,
    m: &TgMessage,
    page: &[grammers_client::message::Message],
    incoming: &mut IncomingMessage,
) {
    let Some(reply_to) = m.reply_to else { return };
    if let Some(original) = page.iter().find(|p| p.id() == reply_to) {
        let o = extract(original, &m.chat_title);
        if let Some(quoted) = map::body(&o) {
            let who = if o.outgoing { "You".to_string() } else { map::sender_name(&o) };
            incoming.body = birdsong_core::text::with_reply(&incoming.body, &who, &quoted);
            return;
        }
    }
    quote_reply(ctx, m, incoming);
}

fn peer_name(peer: &Peer) -> String {
    match peer {
        Peer::User(u) => u.full_name(),
        other => other.name().unwrap_or_default().to_string(),
    }
}

fn peer_title(peer: &Peer) -> String {
    let self_chat = matches!(peer, Peer::User(u) if u.is_self());
    map::chat_title(&peer_name(peer), self_chat)
}

fn media_label(media: &Media) -> String {
    match media {
        Media::Photo(_) => "Photo".into(),
        Media::Sticker(_) => "Sticker".into(),
        Media::Document(d) => {
            let mime = d.mime_type().unwrap_or_default();
            if mime.starts_with("video/") {
                "Video".into()
            } else if mime.starts_with("audio/") {
                "Voice message".into()
            } else {
                d.name().filter(|n| !n.is_empty()).map_or_else(|| "File".into(), |n| format!("File: {n}"))
            }
        }
        Media::Contact(_) => "Contact".into(),
        Media::Poll(_) => "Poll".into(),
        Media::Geo(_) | Media::GeoLive(_) | Media::Venue(_) => "Location".into(),
        Media::Dice(_) => "Dice".into(),
        Media::WebPage(_) => "Link".into(),
        _ => "Media".into(),
    }
}

/// Take the parts Birdsong keeps out of a grammers message.
fn extract(m: &grammers_client::message::Message, chat_title: &str) -> TgMessage {
    let chat_id = m.peer_id().bot_api_dialog_id().unwrap_or_default();
    let chat_kind = map::kind_of(chat_id);
    // Link previews keep the text; only label media that replaces it.
    let media = m.media().filter(|md| !matches!(md, Media::WebPage(_))).map(|md| media_label(&md));
    let sender_name = m.sender().map(peer_name).or_else(|| (chat_kind == ChatKind::User).then(|| chat_title.to_string()));
    TgMessage {
        chat_id,
        chat_kind,
        chat_title: chat_title.to_string(),
        id: m.id(),
        date: m.date().as_second(),
        text: m.text().to_string(),
        media,
        outgoing: m.outgoing(),
        sender_name,
        sender_id: m.sender_id().and_then(PeerId::bot_api_dialog_id),
        post_author: m.post_author().map(str::to_string),
        service: m.action().is_some(),
        reply_to: m.reply_to_message_id(),
    }
}
