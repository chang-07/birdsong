//! Runs one account's helper and turns its events into stored messages.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use birdsong_core::{
    Account, AccountConfig, Attachment, Connector, ConnectorState, Context, Conversation, IncomingMessage, MailEnvelope, Message, Receipt,
    Store, StoreError, now_millis, text,
};
use birdsong_matrix::avatars;
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::gate::{Gate, Phase, data_dir, gate};
use crate::networks::{Network, available, binary, network};
use crate::process::{Client, Process};
use crate::protocol::{BridgeError, Capabilities, Chat, Event, Incoming, Numbered, Person, Quoted, Sent};
use crate::{media, networks};

/// Most events stored in one go.
const BATCH: usize = 256;
/// Backfill comes as a stream; wait this long for more of it before storing a small batch.
const GATHER: Duration = Duration::from_millis(60);
const START: Duration = Duration::from_secs(120);
const SEND: Duration = Duration::from_secs(90);
const SEND_FILE: Duration = Duration::from_secs(15 * 60);
const QUICK: Duration = Duration::from_secs(30);
/// How long a send waits for a helper that is still connecting.
const CONNECT: Duration = Duration::from_secs(10);
/// Restarts on the same event before it is given up.
const TRIES: u32 = 4;
const STUCK: &str = "bridge.stuck";

pub(crate) struct BridgeConnector {
    account: Account,
    network: &'static Network,
    dir: PathBuf,
    gate: Arc<Gate>,
    ctx: Mutex<Option<Context>>,
    capabilities: Mutex<Capabilities>,
    /// Names already seen for a person, to notice when one changes.
    names: Mutex<HashMap<String, String>>,
    /// The account's own handle and name on the network, once an event told them.
    me: Mutex<Option<(String, String)>>,
    /// The newest message marked read on the network, per chat.
    marked: Mutex<HashMap<String, String>>,
}

enum Outcome {
    SignedOut,
    /// Somebody else needs the data folder.
    Yielded,
}

struct Down<'a>(&'a Gate);

impl Drop for Down<'_> {
    fn drop(&mut self) {
        self.0.set_phase(Phase::Down);
    }
}

/// Whether trying again later can help. `None`: can't tell.
fn temporary(e: &StoreError) -> Option<bool> {
    use rusqlite::ErrorCode as C;
    let StoreError::Sql(e) = e else { return Some(false) };
    match e.sqlite_error_code()? {
        C::ConstraintViolation | C::TooBig | C::TypeMismatch => Some(false),
        C::DiskFull
        | C::DatabaseBusy
        | C::DatabaseLocked
        | C::SystemIoFailure
        | C::ReadOnly
        | C::CannotOpen
        | C::DatabaseCorrupt
        | C::NotADatabase
        | C::OutOfMemory
        | C::PermissionDenied => Some(true),
        _ => None,
    }
}

fn some(s: &str) -> Option<&str> {
    Some(s.trim()).filter(|s| !s.is_empty())
}

impl BridgeConnector {
    pub fn new(config: &AccountConfig) -> anyhow::Result<Self> {
        let id = config.network.as_deref().unwrap_or_default();
        let network = network(id).ok_or_else(|| anyhow::anyhow!("Birdsong doesn't know the chat network \"{id}\" of account \"{}\"", config.label))?;
        let mut account = config.account();
        if config.color.is_none() {
            account.color_hex = network.color.into();
        }
        media::install();
        Ok(Self {
            dir: data_dir(&account.id)?,
            gate: gate(&account.id),
            account,
            network,
            ctx: Mutex::default(),
            capabilities: Mutex::default(),
            names: Mutex::default(),
            me: Mutex::default(),
            marked: Mutex::default(),
        })
    }

    fn signed_out(&self) -> String {
        format!("You're signed out of {0}. Sign in to {0} again in Accounts.", self.network.name)
    }

    /// Runs a helper until it has to stop. `Err` means it failed and can be tried again.
    async fn session(&self, ctx: &Context, wanted: &mut tokio::sync::watch::Receiver<u64>) -> anyhow::Result<Outcome> {
        if self.gate.removed() {
            return Ok(Outcome::SignedOut);
        }
        let Some(binary) = binary().filter(|_| available()) else { return Err(networks::missing(self.network)) };
        let (process, events) = Process::spawn(&binary, self.network, &self.dir)?;
        let client = process.client();
        let outcome = {
            let _down = Down(&self.gate);
            tokio::select! {
                served = self.serve(ctx, &client, events) => served,
                _ = wanted.changed() => Ok(Outcome::Yielded),
            }
        };
        let ended = process.stop().await;
        match (outcome, ended) {
            (Err(e), Some(status)) if !status.success() && e.downcast_ref::<BridgeError>().is_some_and(|e| e.code == "stopped") => {
                anyhow::bail!("The {} helper stopped ({status}). Birdsong will start it again.", self.network.name)
            }
            (outcome, _) => outcome,
        }
    }

    async fn serve(&self, ctx: &Context, client: &Client, mut events: mpsc::Receiver<Numbered>) -> anyhow::Result<Outcome> {
        let hello = client.hello().await?;
        if hello.logins.is_empty() {
            return Ok(Outcome::SignedOut);
        }
        *self.capabilities.lock() = hello.capabilities;
        self.gate.set_phase(Phase::Up { client: client.clone(), live: false });
        // Events flow before `start` answers, and have to be read for it to get there.
        let start = client.request::<Value>("start", json!({}), Some(START));
        tokio::pin!(start);
        let mut started = false;
        let mut batch = Vec::new();
        loop {
            tokio::select! {
                n = events.recv_many(&mut batch, BATCH) => {
                    if n == 0 {
                        return Err(BridgeError::stopped().into());
                    }
                    self.gather(&mut events, &mut batch).await;
                    if self.apply(ctx, client, &mut batch).await? {
                        return Ok(Outcome::SignedOut);
                    }
                }
                done = &mut start, if !started => {
                    started = true;
                    match done {
                        Ok(_) => {}
                        Err(e) if e.signed_out() => return Ok(Outcome::SignedOut),
                        Err(e) => return Err(e.into()),
                    }
                }
            }
        }
    }

    /// While history streams in, waits a moment for a fuller batch.
    async fn gather(&self, events: &mut mpsc::Receiver<Numbered>, batch: &mut Vec<Numbered>) {
        while batch.len() < BATCH && matches!(batch.last(), Some(Numbered { event: Event::Message { message, .. }, .. }) if message.backfill) {
            let room = BATCH - batch.len();
            if !matches!(tokio::time::timeout(GATHER, events.recv_many(batch, room)).await, Ok(n) if n > 0) {
                return;
            }
        }
    }

    /// Stores a batch in order and acknowledges what was stored. Returns true when the
    /// helper reported that the account is signed out.
    async fn apply(&self, ctx: &Context, client: &Client, batch: &mut Vec<Numbered>) -> anyhow::Result<bool> {
        // A replay can bring back a message together with its deletion.
        let deleted: HashSet<String> = batch
            .iter()
            .filter_map(|n| match &n.event {
                Event::Delete { message } => Some(message.clone()),
                _ => None,
            })
            .collect();
        let mut stored = None;
        let done = self.store_all(ctx, batch, &deleted, &mut stored).await;
        if let Some(seq) = stored {
            client.notify("ack", &json!({ "seq": seq }));
        }
        avatars::persist();
        done
    }

    async fn store_all(
        &self,
        ctx: &Context,
        batch: &mut Vec<Numbered>,
        deleted: &HashSet<String>,
        stored: &mut Option<u64>,
    ) -> anyhow::Result<bool> {
        let mut messages: Vec<(Option<u64>, Chat, Box<Incoming>)> = Vec::new();
        for Numbered { seq, event } in batch.drain(..) {
            let before = match event {
                Event::Message { chat, message } if !deleted.contains(&message.id) => {
                    messages.push((seq, chat, message));
                    continue;
                }
                event => event,
            };
            let last = messages.iter().filter_map(|m| m.0).max();
            self.store_messages(ctx, std::mem::take(&mut messages)).await?;
            *stored = (*stored).max(last);
            if self.store_event(ctx, seq, before).await? {
                return Ok(true);
            }
            *stored = (*stored).max(seq);
        }
        let last = messages.iter().filter_map(|m| m.0).max();
        self.store_messages(ctx, messages).await?;
        *stored = (*stored).max(last);
        Ok(false)
    }

    /// Runs a store operation, trying again while the trouble looks temporary. `Ok(None)`
    /// means this event can never be stored and is skipped; `Err` leaves it unacknowledged.
    async fn save<T>(&self, ctx: &Context, seq: Option<u64>, mut op: impl FnMut() -> Result<T, StoreError>) -> anyhow::Result<Option<T>> {
        let mut waits = [100, 400, 1500].into_iter();
        loop {
            let e = match op() {
                Ok(v) => return Ok(Some(v)),
                Err(e) => e,
            };
            let temporary = temporary(&e);
            if temporary != Some(false)
                && let Some(ms) = waits.next()
            {
                tokio::time::sleep(Duration::from_millis(ms)).await;
                continue;
            }
            if temporary == Some(false) || (temporary.is_none() && self.give_up(ctx, seq)) {
                tracing::warn!(account = %self.account.id, ?seq, "an event can't be stored and was skipped: {e}");
                return Ok(None);
            }
            anyhow::bail!("Birdsong couldn't save new {} messages: {e}", self.network.name);
        }
    }

    /// Counts failures on the same event across restarts, so that one the store refuses
    /// for an unknown reason holds up the rest only for a while.
    fn give_up(&self, ctx: &Context, seq: Option<u64>) -> bool {
        let Some(seq) = seq else { return true };
        let tries = ctx
            .cursor(STUCK)
            .and_then(|s| s.split_once(':').and_then(|(at, n)| (at == seq.to_string()).then(|| n.parse::<u32>().ok())?))
            .unwrap_or(0);
        ctx.set_cursor(STUCK, &format!("{seq}:{}", tries + 1));
        tries >= TRIES
    }

    async fn store_messages(&self, ctx: &Context, arrived: Vec<(Option<u64>, Chat, Box<Incoming>)>) -> anyhow::Result<()> {
        if arrived.is_empty() {
            return Ok(());
        }
        let mut seqs = Vec::with_capacity(arrived.len());
        let mut batch = Vec::with_capacity(arrived.len());
        // Per chat: its newest description, and whether all its messages here are history.
        let mut chats: HashMap<String, (Option<u64>, Chat, bool)> = HashMap::new();
        for (seq, chat, message) in arrived {
            if let Some(m) = self.convert(ctx, &chat, &message) {
                seqs.push(seq);
                batch.push(m);
            }
            let history = message.backfill && chats.get(&chat.id).is_none_or(|c| c.2);
            chats.insert(chat.id.clone(), (seq, chat, history));
        }
        let mut changed: HashSet<String> = HashSet::new();
        match ctx.store.ingest_batch(&ctx.account_id, ctx.kind, &batch) {
            Ok(ids) => changed.extend(ids.into_iter().flatten()),
            // One message spoils the whole batch, so find out which.
            Err(_) => {
                for (seq, m) in seqs.into_iter().zip(&batch) {
                    let id = self.save(ctx, seq, || ctx.store.ingest(&ctx.account_id, ctx.kind, m)).await?;
                    changed.extend(id.flatten());
                }
            }
        }
        for (seq, chat, history) in chats.into_values() {
            self.describe(ctx, seq, &chat, history).await?;
        }
        for id in changed {
            ctx.changed(Some(id));
        }
        Ok(())
    }

    /// Returns true when the account is signed out.
    async fn store_event(&self, ctx: &Context, seq: Option<u64>, event: Event) -> anyhow::Result<bool> {
        let account = &ctx.account_id;
        let store = &ctx.store;
        let changed = match event {
            Event::Message { .. } => None,
            Event::Edit { message, text: body } => {
                let op = || {
                    let Some(old) = store.message(&self.message_id(&message))? else { return Ok(None) };
                    let body = match text::split_reply(&old.body).0 {
                        Some(quote) => format!("{}{quote}\n{body}", text::REPLY_MARKER),
                        None => body.clone(),
                    };
                    store.amend_message(account, &message, &body)
                };
                self.save(ctx, seq, op).await?.flatten()
            }
            Event::Delete { message } => self.save(ctx, seq, || store.remove_message(account, &message)).await?.flatten(),
            Event::Reactions { message, emoji } => self.save(ctx, seq, || store.set_reactions(account, &message, &emoji)).await?.flatten(),
            Event::Receipt { message, delivered_at, read_at } => {
                let op = || {
                    let Some(old) = store.message(&self.message_id(&message))? else { return Ok(None) };
                    // A late "delivered" must not undo a "read".
                    if matches!(old.receipt, Receipt::Read(_)) {
                        return Ok(None);
                    }
                    Ok(store.set_receipts(account, &[(message.clone(), delivered_at, read_at)])?.pop())
                };
                self.save(ctx, seq, op).await?.flatten()
            }
            Event::Read { message } => self.save(ctx, seq, || store.mark_read_through(account, &message)).await?.flatten(),
            Event::Chat { chat } => {
                let title = self.title(&chat);
                let people = self.participants(&chat, None);
                let op = || {
                    if let Some(title) = &title {
                        store.rename_conversation(account, &chat.id, title)?;
                    }
                    if !chat.people.is_empty() {
                        store.set_participants(account, &chat.id, &people)?;
                    }
                    Ok(())
                };
                self.save(ctx, seq, op).await?;
                self.describe(ctx, seq, &chat, false).await?;
                Some(Store::identifier(&[account, &chat.id]))
            }
            Event::State { state, detail } => return Ok(self.state(ctx, &state, detail)),
            Event::Unreadable => {
                if seq.is_some() {
                    tracing::warn!(account = %account, ?seq, "skipped an event this version of Birdsong can't read");
                }
                None
            }
        };
        if changed.is_some() {
            ctx.changed(changed);
        }
        Ok(false)
    }

    fn state(&self, ctx: &Context, state: &str, detail: String) -> bool {
        self.gate.set_live(state == "live");
        match state {
            "live" => ctx.status(ConnectorState::Live, None),
            "connecting" => ctx.status(ConnectorState::Connecting, None),
            "offline" => {
                let detail = if detail.is_empty() { format!("Can't reach {}. Trying again.", self.network.name) } else { detail };
                ctx.status(ConnectorState::Error, Some(detail));
            }
            "logged_out" => return true,
            _ => {}
        }
        false
    }

    fn message_id(&self, external_id: &str) -> String {
        Store::identifier(&[&self.account.id, external_id])
    }

    /// People ids are only unique on their network, and avatars are looked up by handle
    /// across all accounts.
    fn handle(&self, person: &Person) -> String {
        if person.id.is_empty() { String::new() } else { format!("{}:{}", self.network.id, person.id) }
    }

    fn title(&self, chat: &Chat) -> Option<String> {
        let title = some(&chat.title).map(str::to_string).or_else(|| {
            let names: Vec<&str> = chat.people.iter().filter(|p| !p.me).filter_map(|p| some(&p.name)).take(3).collect();
            (!names.is_empty()).then(|| names.join(", "))
        })?;
        Some(format!("{} · {title}", self.network.name))
    }

    /// Everybody in the chat by name, with the account itself last. Two people make a
    /// direct chat to the app.
    fn participants(&self, chat: &Chat, sender: Option<&Person>) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        if chat.kind == "dm" {
            names.extend(some(&chat.title).or_else(|| chat.people.iter().find(|p| !p.me).and_then(|p| some(&p.name))).map(str::to_string));
        } else {
            for name in chat.people.iter().chain(sender).filter(|p| !p.me).filter_map(|p| some(&p.name)) {
                if !names.iter().any(|n| n == name) {
                    names.push(name.to_string());
                }
            }
        }
        if !self.account.self_handle.is_empty() {
            names.push(self.account.self_handle.clone());
        }
        names
    }

    fn quote(&self, ctx: &Context, to: &Quoted) -> Option<(String, String)> {
        let original = some(&to.message).and_then(|id| ctx.store.message(&self.message_id(id)).ok().flatten());
        let who = match &original {
            Some(m) if m.outbound => "You".to_string(),
            _ => some(&to.sender_name).map(str::to_string).or_else(|| original.as_ref().map(|m| m.sender_name.clone())).unwrap_or_else(|| "?".into()),
        };
        let quoted = some(&to.text).map(str::to_string).or_else(|| {
            let m = original.as_ref()?;
            some(text::split_reply(&m.body).1).map(str::to_string).or_else(|| (!m.attachments.is_empty()).then(|| "Attachment".into()))
        })?;
        Some((who, quoted))
    }

    fn convert(&self, ctx: &Context, chat: &Chat, m: &Incoming) -> Option<IncomingMessage> {
        if m.id.is_empty() || chat.id.is_empty() || (m.text.trim().is_empty() && m.files.is_empty()) {
            return None;
        }
        let outbound = m.outbound || m.sender.me;
        let sender = Person { me: outbound, ..m.sender.clone() };
        let name = some(&sender.name).or_else(|| some(&chat.title).filter(|_| chat.kind == "dm" && !outbound)).unwrap_or("Unknown").to_string();
        if outbound && !sender.id.is_empty() {
            *self.me.lock() = Some((self.handle(&sender), name.clone()));
        }
        let quote = m.reply_to.as_ref().and_then(|to| self.quote(ctx, to));
        let body = match quote {
            Some((who, quoted)) => text::with_reply(&m.text, &who, &quoted),
            None => m.text.clone(),
        };
        let title = self.title(chat).unwrap_or_else(|| {
            let known = ctx.store.conversation_by_external(&ctx.account_id, &chat.id).ok().flatten();
            known.map(|c| c.title).filter(|t| !t.is_empty()).unwrap_or_else(|| self.network.name.into())
        });
        let attachments = m
            .files
            .iter()
            .map(|f| Attachment {
                filename: some(&f.name).unwrap_or("attachment").into(),
                mime_type: some(&f.mime).unwrap_or("application/octet-stream").into(),
                size: f.size.max(0),
                url: some(&f.media).map(|id| media::address(&self.account.id, id)),
                key: None,
                iv: None,
            })
            .collect();
        Some(IncomingMessage {
            external_id: m.id.clone(),
            thread_key: chat.id.clone(),
            thread_title: title,
            participants: self.participants(chat, Some(&sender)),
            sender_name: name,
            sender_handle: self.handle(&sender),
            sent_at: if m.sent_at > 0 { m.sent_at } else { now_millis() },
            subject: None,
            body,
            outbound,
            read: m.read || outbound,
            attachments,
            html: None,
        })
    }

    /// Takes over what a chat says about itself besides its title: pictures, changed
    /// names, and whether it is muted or archived.
    async fn describe(&self, ctx: &Context, seq: Option<u64>, chat: &Chat, history: bool) -> anyhow::Result<()> {
        for p in &chat.people {
            let handle = self.handle(p);
            if let Some(picture) = p.avatar.as_deref().and_then(some) {
                avatars::register(&handle, &media::address(&self.account.id, picture), None);
            }
            let Some(name) = some(&p.name).filter(|_| !handle.is_empty()) else { continue };
            let old = self.names.lock().insert(handle.clone(), name.to_string());
            if old.is_some_and(|o| o != name) {
                self.save(ctx, seq, || ctx.store.update_sender_name(&ctx.account_id, &handle, name)).await?;
            }
        }
        let face = chat.avatar.as_deref().and_then(some).or_else(|| {
            let other = chat.people.iter().find(|p| !p.me).filter(|_| chat.kind == "dm")?;
            other.avatar.as_deref().and_then(some)
        });
        if let Some(picture) = face {
            avatars::register(&chat.id, &media::address(&self.account.id, picture), None);
        }
        self.save(ctx, seq, || self.flags(ctx, chat, history)).await?;
        Ok(())
    }

    /// Follows the network's muted and archived flags when they change there, and leaves
    /// alone what the person set in Birdsong in between. History unarchives a chat as it
    /// is stored, so `history` sets the flag again.
    fn flags(&self, ctx: &Context, chat: &Chat, history: bool) -> Result<(), StoreError> {
        let key = format!("bridge.flags.{}", chat.id);
        let now = (chat.muted, chat.archived);
        let before = ctx.store.sync_state(&ctx.account_id, &key)?;
        let before = before.as_deref().map_or((false, false), |s| (s.contains('m'), s.contains('a')));
        if now == before && !(chat.archived && history) {
            return Ok(());
        }
        let Some(conversation) = ctx.store.conversation_by_external(&ctx.account_id, &chat.id)? else { return Ok(()) };
        if now.0 != before.0 {
            ctx.store.set_muted(&conversation.id, now.0)?;
        }
        if now.1 != before.1 || (now.1 && history) {
            ctx.store.set_archived(&conversation.id, now.1)?;
        }
        ctx.store.set_sync_state(&ctx.account_id, &key, &format!("{}{}", if now.0 { "m" } else { "" }, if now.1 { "a" } else { "" }))
    }

    async fn helper(&self) -> anyhow::Result<Client> {
        if !available() {
            return Err(networks::missing(self.network));
        }
        match self.gate.wait_client(CONNECT, true).await {
            Some(client) => Ok(client),
            None if self.gate.signed_out() => anyhow::bail!(self.signed_out()),
            None => anyhow::bail!("{} isn't connected yet. Try again in a moment.", self.network.name),
        }
    }

    async fn send_text(&self, conversation: &Conversation, body: &str, to: Option<&Message>) -> anyhow::Result<()> {
        let client = self.helper().await?;
        let mut params = json!({ "chat": conversation.external_id, "text": body });
        let to = to.filter(|_| self.capabilities.lock().replies);
        if let (Some(to), Some(p)) = (to, params.as_object_mut()) {
            p.insert("reply_to".into(), json!(to.external_id));
        }
        let sent: Sent = client.request("send", params, Some(SEND)).await.map_err(unconfirmed)?;
        if sent.message.is_empty() {
            return Ok(());
        }
        // Show it now. The helper reports the same message id as an event, before or after
        // this, and the store keeps only the first.
        let Some(ctx) = self.ctx.lock().clone() else { return Ok(()) };
        let (sender_handle, sender_name) = self.me(&ctx, conversation);
        let message = IncomingMessage {
            external_id: sent.message,
            thread_key: conversation.external_id.clone(),
            thread_title: conversation.title.clone(),
            sender_name,
            sender_handle,
            sent_at: if sent.sent_at > 0 { sent.sent_at } else { now_millis() },
            body: match to {
                Some(to) => {
                    let who = if to.outbound { "You" } else { &to.sender_name };
                    text::with_reply(body, who, text::split_reply(&to.body).1)
                }
                None => body.to_string(),
            },
            outbound: true,
            read: true,
            ..Default::default()
        };
        // If this fails the event still stores it.
        match ctx.store.ingest(&ctx.account_id, ctx.kind, &message) {
            Ok(id) => ctx.changed(id),
            Err(e) => tracing::debug!(account = %self.account.id, "a sent message waits for its event: {e}"),
        }
        Ok(())
    }

    /// The account's own handle and name, as its other messages have them.
    fn me(&self, ctx: &Context, conversation: &Conversation) -> (String, String) {
        if let Some(me) = self.me.lock().clone() {
            return me;
        }
        let recent = ctx.store.conversation_tail(&conversation.id, 50).ok().flatten().map(|(_, m)| m).unwrap_or_default();
        recent.into_iter().rev().find(|m| m.outbound).map_or_else(
            || (self.account.self_handle.clone(), self.account.self_handle.clone()),
            |m| (m.sender_handle, m.sender_name),
        )
    }
}

/// After a timeout nobody knows whether the message went out.
fn unconfirmed(e: BridgeError) -> anyhow::Error {
    if e.code == "timeout" {
        return anyhow::anyhow!("The chat network didn't confirm the message. Check the chat before you send it again.");
    }
    e.into()
}

#[async_trait]
impl Connector for BridgeConnector {
    fn account(&self) -> &Account {
        &self.account
    }

    async fn run(&self, ctx: Context) -> anyhow::Result<()> {
        *self.ctx.lock() = Some(ctx.clone());
        let mut wanted = self.gate.wanted.subscribe();
        let mut signed_in = self.gate.signed_in.subscribe();
        loop {
            ctx.status(ConnectorState::Connecting, None);
            self.gate.set_phase(Phase::Down);
            let turn = self.gate.wait_turn().await;
            wanted.borrow_and_update();
            signed_in.borrow_and_update();
            let outcome = self.session(&ctx, &mut wanted).await?;
            drop(turn);
            if matches!(outcome, Outcome::SignedOut) {
                // Starting again can't help, so wait for a sign-in.
                self.gate.set_phase(Phase::SignedOut);
                ctx.status(ConnectorState::Error, Some(self.signed_out()));
                signed_in.changed().await?;
            }
        }
    }

    async fn send(&self, conversation: &Conversation, body: &str, _envelope: Option<&MailEnvelope>) -> anyhow::Result<()> {
        self.send_text(conversation, body, None).await
    }

    async fn reply(&self, conversation: &Conversation, body: &str, to: &Message) -> anyhow::Result<()> {
        self.send_text(conversation, body, Some(to)).await
    }

    fn threads_replies(&self) -> bool {
        self.capabilities.lock().replies
    }

    fn supports_reactions(&self) -> bool {
        self.capabilities.lock().reactions
    }

    async fn react(&self, conversation: &Conversation, to: &Message, emoji: &str) -> anyhow::Result<()> {
        let params = json!({ "chat": conversation.external_id, "message": to.external_id, "emoji": emoji });
        self.helper().await?.request::<Value>("react", params, Some(QUICK)).await?;
        Ok(())
    }

    async fn send_file(&self, conversation: &Conversation, path: &Path, caption: Option<&str>) -> anyhow::Result<()> {
        let client = self.helper().await?;
        anyhow::ensure!(self.capabilities.lock().files, "{} can't send files from Birdsong", self.network.name);
        let mut params = json!({ "chat": conversation.external_id, "path": std::path::absolute(path)? });
        if let (Some(caption), Some(p)) = (caption.and_then(some), params.as_object_mut()) {
            p.insert("caption".into(), json!(caption));
        }
        // The event brings the message, because only the helper knows the file's media id.
        client.request::<Sent>("send_file", params, Some(SEND_FILE)).await.map_err(unconfirmed)?;
        Ok(())
    }

    async fn mark_read(&self, conversation: &Conversation) -> anyhow::Result<()> {
        let Some(ctx) = self.ctx.lock().clone().filter(|_| self.capabilities.lock().read_receipts) else { return Ok(()) };
        let Some((_, recent)) = ctx.store.conversation_tail(&conversation.id, 50)? else { return Ok(()) };
        let Some(newest) = recent.into_iter().rev().find(|m| !m.outbound).map(|m| m.external_id) else { return Ok(()) };
        let chat = &conversation.external_id;
        if self.marked.lock().get(chat) == Some(&newest) {
            return Ok(());
        }
        let params = json!({ "chat": chat, "message": newest });
        self.helper().await?.request::<Value>("mark_read", params, Some(QUICK)).await?;
        self.marked.lock().insert(chat.clone(), newest);
        Ok(())
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}
