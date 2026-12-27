use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use birdsong_core::{
    Account, AccountConfig, Connector, ConnectorState, Context, Conversation, IncomingMessage, MailEnvelope, Message,
    ServerConfig, now_millis,
};
use parking_lot::Mutex;
use tokio::sync::Notify;

use crate::credentials::{CredentialResolver, NeedsReauth, ResolvedSecret, SecretStore};
use crate::imap::{FetchedMessage, IdleEnd, ImapClient, uid_set};
use crate::mime;
use crate::net::Security;
use crate::smtp::{OutgoingMessage, SmtpClient, build_message, new_message_id, security_for_port};

pub const CURSOR_UIDVALIDITY: &str = "uidvalidity";
pub const CURSOR_LASTUID: &str = "lastuid";
pub const CURSOR_HTML_BACKFILL: &str = "html-backfill";

const FETCH_CHUNK: u32 = 50;
const IDLE_REFRESH: Duration = Duration::from_secs(8 * 60);
const POLL_INTERVAL: Duration = Duration::from_secs(60);
const MAX_SEEN_QUEUE: usize = 10_000;
/// A session must stay up this long before a later drop starts the backoff over.
const HEALTHY_AFTER: Duration = Duration::from_secs(60);
/// How often flags and deletions are reconciled with the server while connected.
const RECONCILE_INTERVAL: Duration = Duration::from_secs(5 * 60);
/// Newest messages compared per reconcile pass.
const RECONCILE_WINDOW: usize = 1000;
/// Messages missing from the window that are checked individually per pass.
const RECONCILE_VERIFY_MAX: usize = 200;
/// Retry delay when only the user can fix the sign-in.
const REAUTH_RETRY: Duration = Duration::from_secs(10 * 60);

pub fn imap_security_for_port(port: u16) -> Security {
    if port == 143 { Security::StartTls } else { Security::Tls }
}

/// Whether a session has been up long enough to forget earlier failures.
fn session_was_healthy(up_for: Duration) -> bool {
    up_for >= HEALTHY_AFTER
}

fn backoff_delay(attempt: u32) -> Duration {
    Duration::from_secs(2u64.pow(attempt.min(6)).min(60))
}

/// Gmail and Exchange Online file SMTP submissions in Sent themselves.
fn server_saves_sent_copy(imap_host: &str) -> bool {
    let host = imap_host.to_lowercase();
    ["gmail.com", "googlemail.com", "office365.com", "outlook.com"].iter().any(|d| host == *d || host.ends_with(&format!(".{d}")))
}

pub struct ImapConnector {
    account: Account,
    imap: ServerConfig,
    smtp: Option<ServerConfig>,
    mailbox: String,
    backfill: u32,
    display_name: String,
    /// The user's own addresses, left out of reply recipients.
    addresses: Vec<String>,
    credentials: CredentialResolver,
    ctx: Mutex<Option<Context>>,
    seen_queue: Mutex<Vec<String>>,
    uids: Mutex<UidIndex>,
    misses: Mutex<FetchMisses>,
    wake: Notify,
    security: Option<Security>,
}

const MAX_INDEXED_UIDS: usize = 20_000;
/// Drains that may fail to read one UID before it is skipped, so one broken message can't stall the mailbox.
const MAX_FETCH_MISSES: u8 = 3;

/// UIDs a FETCH asked for but got no parsable reply for, with how often that happened.
#[derive(Default)]
struct FetchMisses(HashMap<u32, u8>);

impl FetchMisses {
    /// The first UID of `asked` missing from `got` that has not yet used up its retries.
    /// Every missing UID uses one try per call, so a chunk the server refused as a whole
    /// (a tagged NO with no replies) is skipped after [`MAX_FETCH_MISSES`] drains, not
    /// after that many drains per message.
    fn first_stuck(&mut self, asked: &[u32], got: &HashSet<u32>) -> Option<u32> {
        let mut first = None;
        for uid in asked {
            if got.contains(uid) {
                self.0.remove(uid);
                continue;
            }
            let n = self.0.entry(*uid).or_insert(0);
            *n = n.saturating_add(1);
            if *n < MAX_FETCH_MISSES {
                first = first.or(Some(*uid));
            } else {
                self.0.remove(uid);
            }
        }
        first
    }
}

#[derive(Default)]
struct UidIndex {
    validity: String,
    by_id: HashMap<String, u32>,
}

impl UidIndex {
    fn note(&mut self, validity: &str, id: String, uid: u32) {
        if self.validity != validity {
            self.validity = validity.to_string();
            self.by_id.clear();
        }
        if self.by_id.len() >= MAX_INDEXED_UIDS && !self.by_id.contains_key(&id) {
            self.by_id.clear();
        }
        self.by_id.insert(id, uid);
    }

    fn get(&self, validity: &str, id: &str) -> Option<u32> {
        if self.validity != validity {
            return None;
        }
        self.by_id.get(id).copied()
    }
}

impl ImapConnector {
    pub fn new(config: &AccountConfig, secrets: Arc<dyn SecretStore>) -> anyhow::Result<Self> {
        let Some(imap) = config.imap.clone() else {
            anyhow::bail!("account \"{}\" is missing its imap settings", config.label)
        };
        Ok(Self {
            account: config.account(),
            imap,
            smtp: config.smtp.clone(),
            mailbox: config.mailbox.clone().filter(|m| !m.is_empty()).unwrap_or_else(|| "INBOX".into()),
            backfill: u32::try_from(config.backfill.unwrap_or(150).clamp(0, 1_000_000)).unwrap_or(150),
            // Only a real name: never the label ("Gmail"), the local part or an empty string.
            display_name: config.person_name().unwrap_or_default(),
            addresses: account_addresses(config),
            credentials: CredentialResolver::new(config.clone(), secrets),
            ctx: Mutex::new(None),
            seen_queue: Mutex::new(Vec::new()),
            uids: Mutex::new(UidIndex::default()),
            misses: Mutex::new(FetchMisses::default()),
            wake: Notify::new(),
            security: None,
        })
    }

    #[cfg(test)]
    pub(crate) fn plaintext_for_tests(mut self) -> Self {
        self.security = Some(Security::Plain);
        self
    }

    fn imap_port(&self) -> u16 {
        self.imap.port_or(993)
    }

    fn smtp_port(smtp: &ServerConfig) -> u16 {
        smtp.port_or(465)
    }

    async fn open_client(&self) -> anyhow::Result<ImapClient> {
        let auth = self.credentials.imap_auth().await?;
        let port = self.imap_port();
        let security = self.security.unwrap_or_else(|| imap_security_for_port(port));
        let mut client = ImapClient::connect(&self.imap.host, port, security).await?;
        match &auth.secret {
            ResolvedSecret::Password(p) => client.login(&auth.username, p).await?,
            ResolvedSecret::AccessToken(t) => match client.authenticate_oauth(&auth.username, t).await {
                Ok(()) => self.credentials.oauth_accepted(),
                Err(e @ crate::imap::ImapError::AuthRejected(_)) => return Err(self.oauth_refused(e).await),
                Err(e) => return Err(e.into()),
            },
        }
        Ok(client)
    }

    async fn connect_and_sync(&self, ctx: &Context) -> anyhow::Result<ImapClient> {
        ctx.status(ConnectorState::Connecting, None);
        let mut client = self.open_client().await?;
        client.select(&self.mailbox).await?;
        ctx.status(ConnectorState::Live, None);

        let stored_validity = ctx.cursor(CURSOR_UIDVALIDITY);
        let stored_uid = ctx.cursor(CURSOR_LASTUID).and_then(|s| s.parse::<u32>().ok());
        let validity = client.uid_validity.clone();

        match stored_uid {
            Some(last) if stored_validity.as_deref() == Some(validity.as_str()) => {
                if ctx.cursor(CURSOR_HTML_BACKFILL).as_deref() != Some("1") {
                    self.backfill_recent(&mut client, ctx).await?;
                    ctx.set_cursor(CURSOR_HTML_BACKFILL, "1");
                }
                self.fetch_after(&mut client, ctx, last).await?;
            }
            _ => {
                let last = client.last_uid().await?;
                ctx.set_cursor(CURSOR_HTML_BACKFILL, "0");
                ctx.set_cursor(CURSOR_LASTUID, &last.to_string());
                ctx.set_cursor(CURSOR_UIDVALIDITY, &validity);
                self.backfill_recent(&mut client, ctx).await?;
                ctx.set_cursor(CURSOR_HTML_BACKFILL, "1");
            }
        }
        // After a UIDVALIDITY change this is the full resync of what we already hold.
        self.reconcile_quietly(&mut client, ctx).await;
        Ok(client)
    }

    async fn reconcile_quietly(&self, client: &mut ImapClient, ctx: &Context) {
        if let Err(e) = self.reconcile(client, ctx).await {
            tracing::warn!(account = %self.account.id, "imap: flag sync failed: {e:#}");
        }
    }

    /// Pulls remote read state and deletions into the store for messages we already hold.
    ///
    /// Only the newest `RECONCILE_WINDOW` messages on each side are compared. A stored
    /// message missing from the server window is removed only after the server confirms
    /// no message has that id, so a window mismatch can never drop mail.
    async fn reconcile(&self, client: &mut ImapClient, ctx: &Context) -> anyhow::Result<()> {
        let store = ctx.store.clone();
        let account_id = ctx.account_id.clone();
        let held = tokio::task::spawn_blocking(move || store.inbound_read_states(&account_id, RECONCILE_WINDOW as i64)).await??;
        if held.is_empty() {
            return Ok(());
        }
        let validity = client.uid_validity.clone();
        let mut all = client.uid_search("ALL").await?;
        all.sort_unstable();
        all.dedup();
        let live: HashSet<u32> = all.iter().copied().collect();
        let window = all.get(all.len().saturating_sub(RECONCILE_WINDOW)..).unwrap_or_default();

        let mut server: HashMap<String, bool> = HashMap::new();
        for chunk in window.chunks(FETCH_CHUNK as usize * 4) {
            for f in client.fetch_headers(&uid_set(chunk)).await? {
                let id = mime::parse(&f.source).message_id().unwrap_or_else(|| synthetic_id(&validity, f.uid));
                self.uids.lock().note(&validity, id.clone(), f.uid);
                server.insert(id, f.flags.iter().any(|x| x == "\\Seen"));
            }
        }
        let pending: HashSet<String> = self.seen_queue.lock().iter().cloned().collect();

        let mut vanished: Vec<String> = Vec::new();
        let mut to_verify: Vec<&str> = Vec::new();
        for (id, read) in &held {
            if let Some(remote_read) = server.get(id) {
                if remote_read != read && !pending.contains(id) {
                    let (ctx, id, remote_read) = (ctx.clone(), id.clone(), *remote_read);
                    tokio::task::spawn_blocking(move || ctx.set_read(&id, remote_read)).await?;
                }
            } else if id.starts_with("imap:") {
                // Synthetic ids carry the UIDVALIDITY they were minted under; ones from an
                // older validity can't be mapped to a UID, so they stay.
                if let Some(uid) = synthetic_uid(id, &validity)
                    && !all.is_empty()
                    && !live.contains(&uid)
                {
                    vanished.push(id.clone());
                }
            } else {
                to_verify.push(id);
            }
        }
        for id in to_verify.into_iter().take(RECONCILE_VERIFY_MAX) {
            let hits = client.uid_search(&format!("HEADER MESSAGE-ID {}", crate::imap::quote(id)?)).await?;
            if hits.is_empty() {
                vanished.push(id.to_string());
            }
        }
        if !vanished.is_empty() {
            let ctx = ctx.clone();
            tokio::task::spawn_blocking(move || vanished.iter().for_each(|id| ctx.redact(id))).await?;
        }
        Ok(())
    }

    async fn backfill_recent(&self, client: &mut ImapClient, ctx: &Context) -> anyhow::Result<()> {
        let total = client.exists;
        if total == 0 || self.backfill == 0 {
            return Ok(());
        }
        let from = total.saturating_sub(self.backfill).saturating_add(1).max(1);
        let mut start = from;
        while start <= total {
            let end = start.saturating_add(FETCH_CHUNK - 1);
            let range = if end >= total { format!("{start}:*") } else { format!("{start}:{end}") };
            let fetched = client.fetch_lean(&range, false).await?;
            self.deliver(ctx, fetched, u32::MAX).await?;
            if end >= total {
                break;
            }
            start = end + 1;
        }
        Ok(())
    }

    async fn fetch_after(&self, client: &mut ImapClient, ctx: &Context, last: u32) -> anyhow::Result<()> {
        let Some(next) = last.checked_add(1) else { return Ok(()) };
        let mut uids: Vec<u32> = client.uid_search(&format!("UID {next}:*")).await?.into_iter().filter(|u| *u > last).collect();
        uids.sort_unstable();
        uids.dedup();
        for chunk in uids.chunks(FETCH_CHUNK as usize) {
            let fetched = client.fetch_lean(&uid_set(chunk), true).await?;
            let got: HashSet<u32> = fetched.iter().map(|f| f.uid).collect();
            let stuck = self.misses.lock().first_stuck(chunk, &got);
            // Hold the cursor below a UID whose reply did not parse, so the next drain asks again.
            self.deliver(ctx, fetched, stuck.map_or(u32::MAX, |u| u.saturating_sub(1))).await?;
            if let Some(uid) = stuck {
                tracing::warn!(account = %self.account.id, uid, "imap: a FETCH reply did not parse; will retry");
                break;
            }
        }
        Ok(())
    }

    async fn drain_new(&self, client: &mut ImapClient, ctx: &Context) -> anyhow::Result<()> {
        let last = ctx.cursor(CURSOR_LASTUID).and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
        self.fetch_after(client, ctx, last).await
    }

    /// Stores `fetched` and moves the UID cursor to the highest UID seen, but never past `cap`.
    async fn deliver(&self, ctx: &Context, fetched: Vec<FetchedMessage>, cap: u32) -> anyhow::Result<()> {
        if fetched.is_empty() {
            return Ok(());
        }
        let account = self.account.clone();
        let worker = ctx.clone();
        let validity = ctx.cursor(CURSOR_UIDVALIDITY).unwrap_or_default();
        let base = ctx.cursor(CURSOR_LASTUID).and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
        let v = validity.clone();
        let (highest, seen) = tokio::task::spawn_blocking(move || {
            let batch: Vec<IncomingMessage> = fetched.iter().map(|f| convert(f, &account, &v)).collect();
            worker.try_deliver_batch(&batch)?;
            let seen: Vec<(String, u32)> = batch.into_iter().zip(&fetched).map(|(m, f)| (m.external_id, f.uid)).collect();
            anyhow::Ok((fetched.iter().map(|f| f.uid).filter(|u| *u <= cap).fold(base, u32::max), seen))
        })
        .await??;
        {
            let mut index = self.uids.lock();
            for (id, uid) in seen {
                index.note(&validity, id, uid);
            }
        }
        if highest > base {
            ctx.set_cursor(CURSOR_LASTUID, &highest.to_string());
        }
        Ok(())
    }

    async fn flush_seen(&self, client: &mut ImapClient) -> anyhow::Result<()> {
        let ids = std::mem::take(&mut *self.seen_queue.lock());
        if ids.is_empty() {
            return Ok(());
        }
        let validity = client.uid_validity.clone();
        let mut uids: Vec<u32> = Vec::new();
        let mut unknown: Vec<&str> = Vec::new();
        {
            let index = self.uids.lock();
            for id in &ids {
                match synthetic_uid(id, &validity) {
                    Some(uid) => uids.push(uid),
                    None if id.starts_with("imap:") => {}
                    None => match index.get(&validity, id) {
                        Some(uid) => uids.push(uid),
                        None => unknown.push(id),
                    },
                }
            }
        }
        let result = async {
            for id in unknown {
                let found = client.search_message_id(id).await?;
                if let Some(uid) = found.first() {
                    self.uids.lock().note(&validity, id.to_string(), *uid);
                }
                uids.extend(found);
            }
            if !uids.is_empty() {
                client.add_seen_flags(&uids).await?;
            }
            anyhow::Ok(())
        }
        .await;
        if let Err(e) = result {
            let mut q = self.seen_queue.lock();
            let room = MAX_SEEN_QUEUE.saturating_sub(q.len());
            q.extend(ids.into_iter().take(room));
            return Err(e);
        }
        Ok(())
    }

    async fn session(&self, ctx: &Context, attempt: &mut u32) -> anyhow::Result<()> {
        let mut client = self.connect_and_sync(ctx).await?;
        let started = Instant::now();
        let mut last_reconcile = started;
        let result: anyhow::Result<()> = async {
            loop {
                self.flush_seen(&mut client).await?;
                if session_was_healthy(started.elapsed()) {
                    // Healthy long enough that the next drop starts from a short delay.
                    *attempt = 0;
                }
                if last_reconcile.elapsed() >= RECONCILE_INTERVAL {
                    self.reconcile_quietly(&mut client, ctx).await;
                    last_reconcile = Instant::now();
                }
                let (end, _) = client.idle(IDLE_REFRESH, &self.wake).await?;
                match end {
                    IdleEnd::Activity | IdleEnd::Refresh => self.drain_new(&mut client, ctx).await?,
                    IdleEnd::Woken => {}
                    IdleEnd::Unsupported => {
                        tokio::select! {
                            _ = tokio::time::sleep(POLL_INTERVAL) => {}
                            _ = self.wake.notified() => {}
                        }
                        client.execute("NOOP").await?;
                        self.drain_new(&mut client, ctx).await?;
                    }
                }
            }
        }
        .await;
        client.close().await;
        if result.is_err() && session_was_healthy(started.elapsed()) {
            *attempt = 0;
        }
        result
    }

    fn context(&self) -> anyhow::Result<Context> {
        self.ctx.lock().clone().ok_or_else(|| anyhow::anyhow!("{} is not connected yet", self.account.label))
    }

    /// Files a copy of an SMTP-sent message in the Sent mailbox (SPECIAL-USE `\\Sent`, else
    /// "Sent"), over its own connection so the idle one is left alone.
    async fn save_to_sent(&self, raw: &[u8]) -> anyhow::Result<()> {
        if self.security.is_none() && server_saves_sent_copy(&self.imap.host) {
            return Ok(());
        }
        let mut client = self.open_client().await?;
        let result = async {
            let mailbox = client.special_use_sent().await?.unwrap_or_else(|| "Sent".to_string());
            client.append(&mailbox, "\\Seen", raw).await?;
            anyhow::Ok(())
        }
        .await;
        client.logout().await;
        result
    }

    async fn smtp_deliver(&self, smtp: &ServerConfig, recipients: &[String], message: &[u8]) -> anyhow::Result<()> {
        let auth = self.credentials.smtp_auth().await?;
        let port = Self::smtp_port(smtp);
        let security = self.security.unwrap_or_else(|| security_for_port(port));
        let mut client = match SmtpClient::open_with(&smtp.host, port, security, &auth.username, &auth.secret).await {
            Ok(c) => {
                if matches!(auth.secret, ResolvedSecret::AccessToken(_)) {
                    self.credentials.oauth_accepted();
                }
                c
            }
            Err(e @ crate::smtp::SmtpError::AuthRejected(_)) => return Err(self.oauth_refused(e).await),
            Err(e) => return Err(e.into()),
        };
        client.deliver(&self.account.self_handle, recipients, message).await?;
        client.quit().await;
        Ok(())
    }
}

impl ImapConnector {
    /// Sends `body`: to the envelope's recipients when there is one, else as a reply to the
    /// thread, to everyone on the newest message when `reply_all` is set.
    async fn send_mail(&self, conversation: &Conversation, body: &str, envelope: Option<&MailEnvelope>, reply_all: bool) -> anyhow::Result<()> {
        let Some(smtp) = self.smtp.clone() else {
            anyhow::bail!("{} has no SMTP settings, so replies cannot be sent", self.account.label)
        };
        let ctx = self.context()?;
        let message_id = new_message_id(&self.account.self_handle);
        let now = chrono::Local::now();

        let (recipients, subject, raw, from_name) = match envelope {
            Some(env) => {
                let recipients: Vec<String> = env.to.iter().chain(env.cc.iter()).cloned().collect();
                if recipients.is_empty() {
                    anyhow::bail!("email has no recipients");
                }
                let from_name = self.display_name.clone();
                let raw = build_message(
                    &OutgoingMessage {
                        from_name: &from_name,
                        from_address: &self.account.self_handle,
                        to: &env.to,
                        cc: &env.cc,
                        subject: &env.subject,
                        body,
                        in_reply_to: env.in_reply_to.as_deref(),
                        references: &env.references,
                    },
                    now,
                    &message_id,
                );
                (recipients, env.subject.clone(), raw, from_name)
            }
            None => {
                let store = ctx.store.clone();
                let id = conversation.id.clone();
                let thread = tokio::task::spawn_blocking(move || store.conversation(&id))
                    .await??
                    .ok_or_else(|| anyhow::anyhow!("that conversation no longer exists"))?;
                let messages = &thread.1;
                let last = messages.last();
                let (to, cc) = self.reply_recipients(conversation, messages, reply_all).await;
                if to.is_empty() {
                    anyhow::bail!("this thread has no other recipients");
                }
                let recipients: Vec<String> = to.iter().chain(&cc).cloned().collect();
                let subject = reply_subject(last.and_then(|m| m.subject.as_deref()), &conversation.title);
                let references = reply_references(messages.iter().map(|m| m.external_id.as_str()));
                let raw = build_message(
                    &OutgoingMessage {
                        from_name: &self.display_name,
                        from_address: &self.account.self_handle,
                        to: &to,
                        cc: &cc,
                        subject: &subject,
                        body,
                        in_reply_to: last.map(|m| m.external_id.as_str()).filter(|id| !id.starts_with("imap:")),
                        references: &references,
                    },
                    now,
                    &message_id,
                );
                (recipients, subject, raw, self.display_name.clone())
            }
        };

        self.smtp_deliver(&smtp, &recipients, &raw).await?;
        if let Err(e) = self.save_to_sent(&raw).await {
            // The message is already on its way; a missing Sent copy must not fail the send.
            tracing::warn!(account = %self.account.id, "could not save a copy to Sent: {e:#}");
        }

        let echo = IncomingMessage {
            external_id: message_id,
            thread_key: conversation.external_id.clone(),
            thread_title: conversation.title.clone(),
            participants: conversation.participants.clone(),
            sender_name: if from_name.is_empty() { self.account.self_handle.clone() } else { from_name },
            sender_handle: self.account.self_handle.clone(),
            sent_at: now.timestamp_millis(),
            subject: Some(subject),
            body: body.to_string(),
            outbound: true,
            read: true,
            ..Default::default()
        };
        tokio::task::spawn_blocking(move || ctx.deliver(echo)).await?;
        Ok(())
    }

    /// The error for a server that refused the OAuth token: the original one the first
    /// time (the next attempt refreshes), [`NeedsReauth`] once a fresh token is refused too.
    async fn oauth_refused(&self, e: impl Into<anyhow::Error>) -> anyhow::Error {
        match self.credentials.oauth_rejected().await {
            Some(reauth) => reauth.into(),
            None => e.into(),
        }
    }

    /// Who a reply to the thread goes to, from the newest message's headers read from the
    /// server (see [`reply_targets`]). Falls back to the newest inbound sender, then to the
    /// thread's participants (all of them only for a reply-all), when the headers can't be read.
    async fn reply_recipients(&self, conversation: &Conversation, messages: &[Message], reply_all: bool) -> (Vec<String>, Vec<String>) {
        let mine = self.my_addresses();
        let last_inbound = messages.iter().rev().find(|m| !m.outbound);
        let candidates: Vec<&Message> = messages.last().into_iter().chain(last_inbound).collect();
        match self.headers_of(&candidates, reply_all).await {
            Ok(Some(found)) => return found,
            Ok(None) => {}
            Err(e) => tracing::warn!(account = %self.account.id, "imap: could not read reply headers: {e:#}"),
        }
        let sender = last_inbound
            .filter(|m| m.sender_handle.contains('@') && !mine.iter().any(|a| a.eq_ignore_ascii_case(&m.sender_handle)))
            .map(|m| m.sender_handle.clone());
        match sender {
            Some(s) if reply_all => {
                let cc = dedupe_without(conversation.participants.iter().cloned(), &mine, std::slice::from_ref(&s));
                (vec![s], cc)
            }
            Some(s) => (vec![s], vec![]),
            None => (dedupe_without(conversation.participants.iter().cloned(), &mine, &[]), vec![]),
        }
    }

    fn my_addresses(&self) -> Vec<String> {
        let mut mine = self.addresses.clone();
        if !mine.iter().any(|a| a.eq_ignore_ascii_case(&self.account.self_handle)) {
            mine.push(self.account.self_handle.to_lowercase());
        }
        mine
    }

    async fn headers_of(&self, candidates: &[&Message], reply_all: bool) -> anyhow::Result<Option<(Vec<String>, Vec<String>)>> {
        if candidates.is_empty() {
            return Ok(None);
        }
        let mine = self.my_addresses();
        let mut client = self.open_client().await?;
        let result = async {
            client.select(&self.mailbox).await?;
            let validity = client.uid_validity.clone();
            for m in candidates {
                let known = synthetic_uid(&m.external_id, &validity).or_else(|| self.uids.lock().get(&validity, &m.external_id));
                let uid = match known {
                    Some(uid) => Some(uid),
                    None if m.external_id.starts_with("imap:") => None,
                    None => client.search_message_id(&m.external_id).await?.into_iter().max(),
                };
                let Some(uid) = uid else { continue };
                if let Some(found) =
                    client.fetch_address_headers(uid).await?.and_then(|h| reply_targets(&mime::parse(&h), &mine, reply_all))
                {
                    return anyhow::Ok(Some(found));
                }
            }
            Ok(None)
        }
        .await;
        client.logout().await;
        result
    }
}

/// Message-IDs a reply carries in References: the thread root plus the newest
/// [`REFERENCES_TAIL`] ids, so clients that thread by the first id (and those that thread
/// by the parent) still group the reply. Synthetic `imap:` ids are not real Message-IDs.
const REFERENCES_TAIL: usize = 9;

fn reply_references<'a>(ids: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let real: Vec<&str> = ids.into_iter().filter(|id| !id.starts_with("imap:")).collect();
    if real.len() <= REFERENCES_TAIL + 1 {
        return real.into_iter().map(String::from).collect();
    }
    let tail = real.get(real.len() - REFERENCES_TAIL..).unwrap_or_default();
    real.first().into_iter().chain(tail).map(|s| (*s).to_string()).collect()
}

/// Addresses with any of `mine` and anything in `skip` removed, compared without case,
/// each kept once.
fn dedupe_without(addresses: impl IntoIterator<Item = String>, mine: &[String], skip: &[String]) -> Vec<String> {
    let mut seen: HashSet<String> = skip.iter().chain(mine).map(|a| a.to_lowercase()).collect();
    addresses.into_iter().filter(|a| seen.insert(a.to_lowercase())).collect()
}

/// Every address the user sends or signs in as on this account: the account address and
/// the IMAP and SMTP user names that are addresses. A reply never goes to any of them.
pub fn account_addresses(config: &AccountConfig) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let candidates = [Some(config.address.as_str()), config.imap.as_ref().map(|s| s.user.as_str()), config.smtp.as_ref().map(|s| s.user.as_str())];
    for a in candidates.into_iter().flatten().map(str::trim).filter(|a| a.contains('@')) {
        if !out.iter().any(|o| o.eq_ignore_ascii_case(a)) {
            out.push(a.to_lowercase());
        }
    }
    out
}

/// To and Cc for a reply to `email`. To is its Reply-To, or its From when there is none
/// (its To when those are only the user). A plain reply has no Cc. A reply-all also
/// sends to everyone on its To and Cc. None of the user's own addresses (`mine`) is ever
/// a recipient, and each address appears once, compared without case.
pub fn reply_targets(email: &mime::ParsedEmail, mine: &[String], reply_all: bool) -> Option<(Vec<String>, Vec<String>)> {
    let addrs = |h: &str| email.addresses(h).into_iter().map(|a| a.address).collect::<Vec<_>>();
    let reply_to = addrs("reply-to");
    let primary = if reply_to.is_empty() { email.from().into_iter().map(|a| a.address).collect() } else { reply_to };
    let mut to = dedupe_without(primary, mine, &[]);
    let fell_back = to.is_empty();
    if fell_back {
        to = dedupe_without(addrs("to"), mine, &[]);
    }
    if to.is_empty() {
        return None;
    }
    let cc = if reply_all {
        // When the newest mail is the user's own, To is already its recipients.
        let others = if fell_back { addrs("cc") } else { addrs("to").into_iter().chain(addrs("cc")).collect() };
        dedupe_without(others, mine, &to)
    } else {
        Vec::new()
    };
    Some((to, cc))
}

pub fn convert(item: &FetchedMessage, account: &Account, uid_validity: &str) -> IncomingMessage {
    let email = if item.lean { mime::parse_lean(&item.source) } else { mime::parse(&item.source) };
    let message_id = email.message_id().unwrap_or_else(|| synthetic_id(uid_validity, item.uid));
    let sender = email.from();
    let sender_handle = sender.as_ref().map(|s| s.address.to_lowercase()).unwrap_or_else(|| "unknown".into());
    let participants: BTreeSet<String> =
        ["from", "to", "cc"].iter().flat_map(|h| email.addresses(h)).map(|a| a.address.to_lowercase()).collect();
    let subject = email.subject().unwrap_or_default();
    let normalized = mime::normalize_subject(&subject);
    let thread_key = mime::thread_key(&email);
    let outbound = sender_handle == account.self_handle.to_lowercase();
    IncomingMessage {
        external_id: message_id,
        thread_key,
        thread_title: if normalized.is_empty() { "(no subject)".into() } else { normalized },
        participants: participants.into_iter().collect(),
        sender_name: sender.as_ref().map(|s| s.display_name().to_string()).unwrap_or_else(|| "Unknown".into()),
        sender_handle,
        sent_at: email.date_millis.unwrap_or_else(now_millis),
        subject: if subject.is_empty() { None } else { Some(subject) },
        body: email.text,
        outbound,
        read: item.flags.iter().any(|f| f == "\\Seen"),
        attachments: email.attachments,
        html: email.html,
    }
}

fn synthetic_id(uid_validity: &str, uid: u32) -> String {
    format!("imap:{uid_validity}:{uid}")
}

fn synthetic_uid(id: &str, uid_validity: &str) -> Option<u32> {
    id.strip_prefix("imap:")?.strip_prefix(uid_validity)?.strip_prefix(':')?.parse().ok()
}

fn reply_subject(subject: Option<&str>, title: &str) -> String {
    match subject {
        Some(s) if s.to_lowercase().starts_with("re:") => s.to_string(),
        Some(s) => format!("Re: {s}"),
        None => format!("Re: {title}"),
    }
}

#[async_trait]
impl Connector for ImapConnector {
    fn account(&self) -> &Account {
        &self.account
    }

    async fn run(&self, ctx: Context) -> anyhow::Result<()> {
        *self.ctx.lock() = Some(ctx.clone());
        let mut attempt: u32 = 0;
        loop {
            if let Err(e) = self.session(&ctx, &mut attempt).await {
                tracing::warn!(account = %self.account.id, "imap: {e:#}");
                ctx.status(ConnectorState::Error, Some(format!("{e:#}")));
                attempt = attempt.saturating_add(1);
                // A dead sign-in won't heal by retrying, so don't hammer the provider.
                let delay = if e.downcast_ref::<NeedsReauth>().is_some() { REAUTH_RETRY } else { backoff_delay(attempt) };
                tokio::time::sleep(delay).await;
            }
        }
    }

    async fn send(&self, conversation: &Conversation, body: &str, envelope: Option<&MailEnvelope>) -> anyhow::Result<()> {
        self.send_mail(conversation, body, envelope, false).await
    }

    async fn send_reply_all(&self, conversation: &Conversation, body: &str) -> anyhow::Result<()> {
        self.send_mail(conversation, body, None, true).await
    }

    fn supports_reply_all(&self) -> bool {
        true
    }

    async fn mark_read(&self, conversation: &Conversation) -> anyhow::Result<()> {
        let Ok(ctx) = self.context() else { return Ok(()) };
        let store = ctx.store.clone();
        let id = conversation.id.clone();
        let Some((_, messages)) = tokio::task::spawn_blocking(move || store.conversation(&id)).await?? else {
            return Ok(());
        };
        {
            let mut q = self.seen_queue.lock();
            for m in messages.into_iter().filter(|m| !m.outbound) {
                if q.len() >= MAX_SEEN_QUEUE {
                    break;
                }
                if !q.contains(&m.external_id) {
                    q.push(m.external_id);
                }
            }
        }
        self.wake.notify_one();
        Ok(())
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn backoff_resets_only_after_a_healthy_session() {
        assert!(!session_was_healthy(Duration::from_secs(1)));
        assert!(!session_was_healthy(Duration::from_secs(59)));
        assert!(session_was_healthy(Duration::from_secs(60)));
        assert_eq!(backoff_delay(1), Duration::from_secs(2));
        assert_eq!(backoff_delay(6), Duration::from_secs(60));
        assert_eq!(backoff_delay(40), Duration::from_secs(60));
    }

    #[test]
    fn gmail_and_exchange_keep_their_own_sent_copy() {
        assert!(server_saves_sent_copy("imap.gmail.com"));
        assert!(server_saves_sent_copy("outlook.office365.com"));
        assert!(!server_saves_sent_copy("imap.fastmail.com"));
        assert!(!server_saves_sent_copy("mail.notgmail.com"));
    }

    fn targets(h: &[u8], mine: &[&str], all: bool) -> Option<(Vec<String>, Vec<String>)> {
        let mine: Vec<String> = mine.iter().map(|s| s.to_string()).collect();
        reply_targets(&mime::parse(h), &mine, all)
    }

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn reply_goes_only_to_reply_to_or_from() {
        let h = b"From: Bob <bob@x.test>\r\nReply-To: billing@x.test\r\nTo: ME@Example.test, ann@y.test\r\nCc: Carol@x.test, me@example.test, BILLING@x.test\r\n\r\n";
        assert_eq!(targets(h, &["me@example.test"], false), Some((strings(&["billing@x.test"]), vec![])));
        let plain = b"From: Bob <bob@x.test>\r\nTo: me@example.test\r\nCc: carol@x.test\r\n\r\n";
        assert_eq!(targets(plain, &["me@example.test"], false), Some((strings(&["bob@x.test"]), vec![])));
        let mine = b"From: Me <Me@Example.test>\r\nTo: sam@x.test\r\nCc: ann@y.test\r\n\r\n";
        assert_eq!(targets(mine, &["me@example.test"], false), Some((strings(&["sam@x.test"]), vec![])));
        assert!(targets(b"From: me@example.test\r\n\r\n", &["ME@example.test"], false).is_none());
    }

    #[test]
    fn reply_all_adds_to_and_cc_without_my_addresses() {
        let h = b"From: Bob <bob@x.test>\r\nReply-To: billing@x.test\r\nTo: ME@Example.test, ann@y.test, Alias@Example.test\r\nCc: Carol@x.test, me@example.test, BILLING@x.test, ANN@y.test\r\n\r\n";
        let (to, cc) = targets(h, &["me@example.test", "alias@example.test"], true).unwrap();
        assert_eq!(to, strings(&["billing@x.test"]));
        assert_eq!(cc, strings(&["ann@y.test", "carol@x.test"]));
        // The newest mail is the user's own: To is its recipients, Cc its Cc.
        let mine = b"From: Me <Me@Example.test>\r\nTo: sam@x.test\r\nCc: ann@y.test, me@example.test\r\n\r\n";
        assert_eq!(targets(mine, &["me@example.test"], true), Some((strings(&["sam@x.test"]), strings(&["ann@y.test"]))));
    }

    #[test]
    fn account_addresses_cover_the_sign_in_names() {
        let cfg: AccountConfig = serde_json::from_value(serde_json::json!({
            "id": "a", "kind": "imap", "label": "A", "address": "Me@Example.test",
            "imap": {"host": "h", "user": "login@example.test"},
            "smtp": {"host": "h", "user": "me@example.test"}
        }))
        .unwrap();
        assert_eq!(account_addresses(&cfg), strings(&["me@example.test", "login@example.test"]));
        let bare: AccountConfig = serde_json::from_value(serde_json::json!({
            "id": "a", "kind": "imap", "label": "A", "address": "me@example.test",
            "imap": {"host": "h", "user": "plainlogin"}
        }))
        .unwrap();
        assert_eq!(account_addresses(&bare), strings(&["me@example.test"]));
    }

    #[test]
    fn an_unparsed_uid_holds_the_cursor_for_a_few_tries() {
        let mut misses = FetchMisses::default();
        let got: HashSet<u32> = [5, 7].into_iter().collect();
        for _ in 1..MAX_FETCH_MISSES {
            assert_eq!(misses.first_stuck(&[5, 6, 7], &got), Some(6));
        }
        assert_eq!(misses.first_stuck(&[5, 6, 7], &got), None, "skipped after the last try");
        assert_eq!(misses.first_stuck(&[5, 7], &got), None);
    }

    #[test]
    fn a_refused_chunk_is_skipped_after_a_few_drains() {
        let mut misses = FetchMisses::default();
        let got: HashSet<u32> = [2].into_iter().collect();
        let asked: Vec<u32> = (1..=50).collect();
        for _ in 1..MAX_FETCH_MISSES {
            assert_eq!(misses.first_stuck(&asked, &got), Some(1));
        }
        assert_eq!(misses.first_stuck(&asked, &got), None, "all missing UIDs used their tries together");
        assert!(misses.0.is_empty());
    }

    #[test]
    fn references_keep_the_root_and_the_newest_ids() {
        let ids: Vec<String> = (1..=20).map(|i| format!("<m{i}@x.test>")).collect();
        let refs = reply_references(ids.iter().map(String::as_str));
        assert_eq!(refs.len(), 10);
        assert_eq!(refs[0], "<m1@x.test>");
        assert_eq!(refs[1], "<m12@x.test>");
        assert_eq!(refs[9], "<m20@x.test>");
        let short = reply_references(["<a@x>", "imap:7:3", "<b@x>"]);
        assert_eq!(short, vec!["<a@x>".to_string(), "<b@x>".to_string()]);
        assert!(reply_references([]).is_empty());
    }

    #[test]
    fn reply_subjects() {
        assert_eq!(reply_subject(Some("RE: x"), "t"), "RE: x");
        assert_eq!(reply_subject(Some("Lunch"), "t"), "Re: Lunch");
        assert_eq!(reply_subject(None, "Title"), "Re: Title");
    }

    #[test]
    fn messages_without_message_id_get_a_uid_based_id() {
        let account = Account {
            id: "a".into(),
            kind: birdsong_core::AccountKind::Email,
            label: "A".into(),
            self_handle: "me@example.test".into(),
            color_hex: String::new(),
        };
        let item = FetchedMessage {
            uid: 42,
            flags: vec![],
            source: b"From: A <a@example.test>\r\nSubject: hi\r\n\r\nbody\r\n".to_vec(),
            lean: false,
        };
        let m = convert(&item, &account, "7");
        assert_eq!(m.external_id, "imap:7:42");
        assert_eq!(m.body, "body");
        assert_eq!(synthetic_uid(&m.external_id, "7"), Some(42));
        assert_eq!(synthetic_uid(&m.external_id, "8"), None);
        assert_eq!(synthetic_uid("<a@x.test>", "7"), None);
        let with_id = FetchedMessage { source: b"Message-ID: <m@x.test>\r\n\r\nx".to_vec(), ..item };
        assert_eq!(convert(&with_id, &account, "7").external_id, "<m@x.test>");
    }
}
