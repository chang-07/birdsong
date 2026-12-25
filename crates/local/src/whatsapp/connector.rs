use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use birdsong_core::{Account, Connector, ConnectorState, Context, Conversation, IncomingMessage, MailEnvelope};
use parking_lot::Mutex;
use rusqlite::Connection;

use super::{Chat, People, Row, chats, messages, messages_after, people, to_incoming};

/// Chats read on each pass, most recent first.
const CHATS: i64 = 80;
/// Messages taken from each chat the first time Birdsong sees it.
const FIRST_PASS: i64 = 50;
/// Messages read per page on later passes. A longer gap is read in several
/// pages, oldest first, so none of it is skipped.
const LIVE_PASS: i64 = 500;
/// Newest messages of a chat that WhatsApp's unread count is matched against.
const READ_WINDOW: i64 = 30;

fn chat_key(jid: &str) -> String {
    format!("chat:{jid}")
}

struct Open {
    chats: Connection,
    contacts: Option<Connection>,
    version: Option<i64>,
}

#[derive(Default)]
struct State {
    db: Option<Open>,
    people: People,
    /// WhatsApp's unread count per chat at the last pass, to notice reads on
    /// the phone or in WhatsApp for Mac.
    unread: HashMap<String, i64>,
}

struct Inner {
    account: Account,
    dir: PathBuf,
    state: Mutex<State>,
}

pub struct WhatsAppConnector {
    inner: Arc<Inner>,
    poll: Duration,
    allow_send: bool,
}

impl WhatsAppConnector {
    pub fn new(account: Account) -> Self {
        Self::with_dir(account, super::container(), Duration::from_secs(3))
    }

    pub fn with_dir(account: Account, dir: PathBuf, poll: Duration) -> Self {
        Self { inner: Arc::new(Inner { account, dir, state: Mutex::new(State::default()) }), poll, allow_send: true }
    }

    #[cfg(test)]
    pub(crate) fn for_tests(account: Account, dir: PathBuf) -> Self {
        let mut c = Self::with_dir(account, dir, Duration::from_millis(50));
        c.allow_send = false;
        c
    }

    /// One sync pass, for `examples/whatsapp_probe.rs`.
    pub async fn probe(&self, ctx: &Context) -> anyhow::Result<usize> {
        self.sync_once(ctx).await
    }

    #[cfg(test)]
    pub(crate) fn phone_for_tests(&self, jid: &str) -> Option<String> {
        self.inner.state.lock().people.phone(jid)
    }

    pub(crate) async fn sync_once(&self, ctx: &Context) -> anyhow::Result<usize> {
        let (inner, ctx) = (self.inner.clone(), ctx.clone());
        tokio::task::spawn_blocking(move || inner.sync(&ctx)).await?
    }
}

impl Inner {
    fn sync(&self, ctx: &Context) -> anyhow::Result<usize> {
        let mut st = self.state.lock();
        if st.db.is_none() {
            let chats = super::open(&self.dir.join("ChatStorage.sqlite"))?;
            let contacts = super::open(&self.dir.join("ContactsV2.sqlite")).ok();
            st.db = Some(Open { chats, contacts, version: None });
        }
        let result = self.sync_with(ctx, &mut st);
        if result.is_err() {
            st.db = None;
        }
        result
    }

    fn sync_with(&self, ctx: &Context, st: &mut State) -> anyhow::Result<usize> {
        let Some(open) = st.db.as_mut() else { return Ok(0) };
        let version: i64 = open.chats.query_row("PRAGMA data_version", [], |r| r.get(0))?;
        if open.version == Some(version) {
            return Ok(0);
        }
        let mut ppl = people(open.contacts.as_ref(), &open.chats);
        let list = chats(&open.chats, &ppl, CHATS)?;
        for chat in &list {
            ppl.insert_partner_name(&chat.jid, chat.partner.as_deref());
        }
        let mut delivered = 0;
        let mut unread_now = HashMap::new();
        for chat in &list {
            delivered += self.sync_chat(ctx, &open.chats, &ppl, chat)?;
            let before = st.unread.get(&chat.jid).copied();
            if before != Some(chat.unread) {
                apply_unread(ctx, &open.chats, chat)?;
            }
            unread_now.insert(chat.jid.clone(), chat.unread);
        }
        open.version = Some(version);
        st.people = ppl;
        st.unread = unread_now;
        Ok(delivered)
    }

    fn sync_chat(&self, ctx: &Context, db: &Connection, ppl: &People, chat: &Chat) -> anyhow::Result<usize> {
        let key = chat_key(&chat.jid);
        let cursor = ctx.cursor(&key).and_then(|v| v.parse::<i64>().ok());
        let rows = match cursor {
            Some(after) => {
                let mut all = Vec::new();
                loop {
                    let from = all.last().map_or(after, |r: &Row| r.pk);
                    let page = messages_after(db, chat.pk, from, LIVE_PASS)?;
                    let full = i64::try_from(page.len()).unwrap_or(i64::MAX) >= LIVE_PASS;
                    all.extend(page);
                    if !full {
                        break;
                    }
                }
                all
            }
            None => messages(db, chat.pk, 0, FIRST_PASS)?,
        };
        if rows.is_empty() {
            return Ok(0);
        }
        // The unread count covers the newest messages, so it is matched against
        // every row read, not each page alone.
        let unread = unread_ids(&rows, chat.unread);
        let mut n = 0;
        for page in rows.chunks(usize::try_from(LIVE_PASS).unwrap_or(500)) {
            n += ctx.try_deliver_batch(&incoming_with(page, &unread, chat, ppl))?;
            if let Some(last) = page.last() {
                ctx.set_cursor(&key, &last.pk.to_string());
            }
        }
        if n > 0 || cursor.is_none() {
            ctx.rename(&chat.jid, &chat.title);
        }
        Ok(n)
    }
}

/// Maps rows to messages. The newest `chat.unread` messages from others are
/// unread, as WhatsApp counts them; everything older is read.
#[cfg(test)]
pub(crate) fn incoming(rows: &[Row], chat: &Chat, ppl: &People) -> Vec<IncomingMessage> {
    incoming_with(rows, &unread_ids(rows, chat.unread), chat, ppl)
}

/// Maps rows to messages; those in `unread` are unread.
fn incoming_with(rows: &[Row], unread: &[i64], chat: &Chat, ppl: &People) -> Vec<IncomingMessage> {
    rows.iter().filter_map(|r| to_incoming(r, chat, ppl, !unread.contains(&r.pk))).collect()
}

fn unread_ids(rows: &[Row], unread: i64) -> Vec<i64> {
    rows.iter()
        .rev()
        .filter(|r| !r.from_me && super::body(r).is_some())
        .take(usize::try_from(unread).unwrap_or(0))
        .map(|r| r.pk)
        .collect()
}

/// Brings the read flags of a chat's newest messages in line with WhatsApp's
/// unread count, after it changed on the phone or in WhatsApp for Mac.
fn apply_unread(ctx: &Context, db: &Connection, chat: &Chat) -> anyhow::Result<()> {
    let rows = messages(db, chat.pk, 0, READ_WINDOW)?;
    let unread = unread_ids(&rows, chat.unread);
    for r in rows.iter().filter(|r| !r.from_me && super::body(r).is_some()) {
        ctx.set_read(&super::external_id(r), !unread.contains(&r.pk));
    }
    Ok(())
}

#[async_trait]
impl Connector for WhatsAppConnector {
    fn account(&self) -> &Account {
        &self.inner.account
    }

    async fn run(&self, ctx: Context) -> anyhow::Result<()> {
        ctx.status(ConnectorState::Connecting, None);
        if let Some(problem) = super::access_error(&self.inner.dir) {
            ctx.status(ConnectorState::Error, Some(problem.clone()));
            anyhow::bail!(problem);
        }
        self.sync_once(&ctx).await?;
        ctx.status(ConnectorState::Live, None);
        loop {
            tokio::time::sleep(self.poll).await;
            match self.sync_once(&ctx).await {
                Ok(_) => ctx.status(ConnectorState::Live, None),
                Err(e) => {
                    let detail = super::access_error(&self.inner.dir).unwrap_or_else(|| format!("could not read WhatsApp's chats: {e}"));
                    ctx.status(ConnectorState::Error, Some(detail));
                }
            }
        }
    }

    async fn send(&self, conversation: &Conversation, body: &str, _envelope: Option<&MailEnvelope>) -> anyhow::Result<()> {
        let jid = conversation.external_id.as_str();
        let phone = if jid.ends_with("@g.us") { None } else { self.inner.state.lock().people.phone(jid) };
        let plan = super::send::plan(phone.as_deref(), body);
        if !self.allow_send {
            return Ok(());
        }
        super::send::hand_off(plan).await
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}
