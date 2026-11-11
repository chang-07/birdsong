use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use birdsong_core::{
    Account, AccountConfig, Connector, ConnectorState, Context, Conversation, IncomingMessage, MailEnvelope, ServerConfig,
    now_millis,
};
use parking_lot::Mutex;
use tokio::sync::Notify;

use crate::credentials::{CredentialResolver, ResolvedSecret, SecretStore};
use crate::imap::{FetchedMessage, IdleEnd, ImapClient, uid_set};
use crate::mime;
use crate::net::Security;
use crate::smtp::{OutgoingMessage, SmtpClient, build_message, new_message_id, security_for_port};

pub const CURSOR_UIDVALIDITY: &str = "uidvalidity";
pub const CURSOR_LASTUID: &str = "lastuid";
pub const CURSOR_HTML_BACKFILL: &str = "html-backfill";

const FETCH_CHUNK: u32 = 50;
const IDLE_REFRESH: Duration = Duration::from_secs(24 * 60);
const POLL_INTERVAL: Duration = Duration::from_secs(60);
const MAX_SEEN_QUEUE: usize = 10_000;

pub fn imap_security_for_port(port: u16) -> Security {
    if port == 143 { Security::StartTls } else { Security::Tls }
}

pub struct ImapConnector {
    account: Account,
    config: AccountConfig,
    imap: ServerConfig,
    smtp: Option<ServerConfig>,
    mailbox: String,
    backfill: u32,
    display_name: String,
    credentials: CredentialResolver,
    ctx: Mutex<Option<Context>>,
    seen_queue: Mutex<Vec<String>>,
    wake: Notify,
    security: Option<Security>,
}

impl ImapConnector {
    pub fn new(config: &AccountConfig, secrets: Arc<dyn SecretStore>) -> anyhow::Result<Self> {
        let Some(imap) = config.imap.clone() else {
            anyhow::bail!("account \"{}\" is missing its imap settings", config.label)
        };
        Ok(Self {
            account: config.account(),
            config: config.clone(),
            imap,
            smtp: config.smtp.clone(),
            mailbox: config.mailbox.clone().filter(|m| !m.is_empty()).unwrap_or_else(|| "INBOX".into()),
            backfill: u32::try_from(config.backfill.unwrap_or(150).clamp(0, 1_000_000)).unwrap_or(150),
            display_name: config.display_name.clone().unwrap_or_else(|| config.label.clone()),
            credentials: CredentialResolver::new(config.clone(), secrets),
            ctx: Mutex::new(None),
            seen_queue: Mutex::new(Vec::new()),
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

    async fn connect_and_sync(&self, ctx: &Context) -> anyhow::Result<ImapClient> {
        ctx.status(ConnectorState::Connecting, None);
        let auth = self.credentials.imap_auth().await?;
        let port = self.imap_port();
        let security = self.security.unwrap_or_else(|| imap_security_for_port(port));
        let mut client = ImapClient::connect(&self.imap.host, port, security).await?;
        match &auth.secret {
            ResolvedSecret::Password(p) => client.login(&auth.username, p).await?,
            ResolvedSecret::AccessToken(t) => client.authenticate_oauth(&auth.username, t).await?,
        }
        client.select(&self.mailbox).await?;
        ctx.status(ConnectorState::Live, None);

        let stored_validity = ctx.cursor(CURSOR_UIDVALIDITY);
        let stored_uid = ctx.cursor(CURSOR_LASTUID).and_then(|s| s.parse::<u32>().ok());
        let validity = client.uid_validity.clone();

        match stored_uid {
            Some(last) if stored_validity.as_deref() == Some(validity.as_str()) => {
                if ctx.cursor(CURSOR_HTML_BACKFILL).is_none() {
                    self.backfill_recent(&mut client, ctx, None).await?;
                    ctx.set_cursor(CURSOR_HTML_BACKFILL, "1");
                }
                self.fetch_after(&mut client, ctx, last).await?;
            }
            _ => {
                ctx.set_cursor(CURSOR_HTML_BACKFILL, "1");
                ctx.set_cursor(CURSOR_UIDVALIDITY, &validity);
                self.backfill_recent(&mut client, ctx, Some(0)).await?;
            }
        }
        Ok(client)
    }

    async fn backfill_recent(&self, client: &mut ImapClient, ctx: &Context, base: Option<u32>) -> anyhow::Result<()> {
        let total = client.exists;
        if total == 0 || self.backfill == 0 {
            return Ok(());
        }
        let from = total.saturating_sub(self.backfill).saturating_add(1).max(1);
        let mut base = base;
        let mut start = from;
        while start <= total {
            let end = start.saturating_add(FETCH_CHUNK - 1);
            let range = if end >= total { format!("{start}:*") } else { format!("{start}:{end}") };
            let fetched = client.fetch(&range, false).await?;
            self.deliver(ctx, fetched, base.take()).await?;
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
            let fetched = client.fetch(&uid_set(chunk), true).await?;
            self.deliver(ctx, fetched, None).await?;
        }
        Ok(())
    }

    async fn drain_new(&self, client: &mut ImapClient, ctx: &Context) -> anyhow::Result<()> {
        let last = ctx.cursor(CURSOR_LASTUID).and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
        self.fetch_after(client, ctx, last).await
    }

    async fn deliver(&self, ctx: &Context, fetched: Vec<FetchedMessage>, base: Option<u32>) -> anyhow::Result<()> {
        if fetched.is_empty() {
            return Ok(());
        }
        let account = self.account.clone();
        let worker = ctx.clone();
        let base =
            base.unwrap_or_else(|| ctx.cursor(CURSOR_LASTUID).and_then(|s| s.parse::<u32>().ok()).unwrap_or(0));
        let highest = tokio::task::spawn_blocking(move || {
            let batch: Vec<IncomingMessage> = fetched.iter().filter_map(|f| convert(f, &account)).collect();
            worker.deliver_batch(&batch);
            fetched.iter().map(|f| f.uid).fold(base, u32::max)
        })
        .await?;
        if highest > 0 {
            ctx.set_cursor(CURSOR_LASTUID, &highest.to_string());
        }
        Ok(())
    }

    async fn flush_seen(&self, client: &mut ImapClient) -> anyhow::Result<()> {
        let ids = std::mem::take(&mut *self.seen_queue.lock());
        for (i, id) in ids.iter().enumerate() {
            let result = async {
                for uid in client.search_message_id(id).await? {
                    client.add_seen_flag(uid).await?;
                }
                anyhow::Ok(())
            }
            .await;
            if let Err(e) = result {
                let mut q = self.seen_queue.lock();
                let rest = ids.get(i..).unwrap_or_default();
                let room = MAX_SEEN_QUEUE.saturating_sub(q.len());
                q.extend(rest.iter().take(room).cloned());
                return Err(e);
            }
        }
        Ok(())
    }

    async fn session(&self, ctx: &Context, attempt: &mut u32) -> anyhow::Result<()> {
        let mut client = self.connect_and_sync(ctx).await?;
        *attempt = 0;
        let result = async {
            loop {
                self.flush_seen(&mut client).await?;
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
        result
    }

    fn context(&self) -> anyhow::Result<Context> {
        self.ctx.lock().clone().ok_or_else(|| anyhow::anyhow!("{} is not connected yet", self.account.label))
    }

    async fn smtp_deliver(&self, smtp: &ServerConfig, recipients: &[String], message: &[u8]) -> anyhow::Result<()> {
        let auth = self.credentials.smtp_auth().await?;
        let port = Self::smtp_port(smtp);
        let security = self.security.unwrap_or_else(|| security_for_port(port));
        let mut client = SmtpClient::open_with(&smtp.host, port, security, &auth.username, &auth.secret).await?;
        client.deliver(&self.account.self_handle, recipients, message).await?;
        client.quit().await;
        Ok(())
    }
}

pub fn convert(item: &FetchedMessage, account: &Account) -> Option<IncomingMessage> {
    let email = mime::parse(&item.source);
    let message_id = email.message_id()?;
    let sender = email.from();
    let sender_handle = sender.as_ref().map(|s| s.address.to_lowercase()).unwrap_or_else(|| "unknown".into());
    let participants: BTreeSet<String> =
        ["from", "to", "cc"].iter().flat_map(|h| email.addresses(h)).map(|a| a.address).collect();
    let subject = email.subject().unwrap_or_default();
    let normalized = mime::normalize_subject(&subject);
    let thread_key = mime::thread_key(&email);
    let outbound = sender_handle == account.self_handle.to_lowercase();
    Some(IncomingMessage {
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
    })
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
                let delay = 2u64.pow(attempt.min(6)).min(60);
                tokio::time::sleep(Duration::from_secs(delay)).await;
            }
        }
    }

    async fn send(&self, conversation: &Conversation, body: &str, envelope: Option<&MailEnvelope>) -> anyhow::Result<()> {
        let Some(smtp) = self.smtp.clone() else {
            anyhow::bail!("{} has no SMTP settings, so replies cannot be sent", self.account.label)
        };
        let ctx = self.context()?;
        let message_id = new_message_id();
        let now = chrono::Local::now();

        let (recipients, subject, raw, from_name) = match envelope {
            Some(env) => {
                let recipients: Vec<String> = env.to.iter().chain(env.cc.iter()).cloned().collect();
                if recipients.is_empty() {
                    anyhow::bail!("email has no recipients");
                }
                let from_name = self.config.display_name.clone().unwrap_or_else(|| self.config.address.clone());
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
                let me = self.account.self_handle.to_lowercase();
                let recipients: Vec<String> = conversation.participants.iter().filter(|p| **p != me).cloned().collect();
                if recipients.is_empty() {
                    anyhow::bail!("this thread has no other recipients");
                }
                let messages = &thread.1;
                let last = messages.last();
                let subject = reply_subject(last.and_then(|m| m.subject.as_deref()), &conversation.title);
                let references: Vec<String> =
                    messages.iter().skip(messages.len().saturating_sub(3)).map(|m| m.external_id.clone()).collect();
                let raw = build_message(
                    &OutgoingMessage {
                        from_name: &self.display_name,
                        from_address: &self.account.self_handle,
                        to: &recipients,
                        cc: &[],
                        subject: &subject,
                        body,
                        in_reply_to: last.map(|m| m.external_id.as_str()),
                        references: &references,
                    },
                    now,
                    &message_id,
                );
                (recipients, subject, raw, self.display_name.clone())
            }
        };

        self.smtp_deliver(&smtp, &recipients, &raw).await?;

        let echo = IncomingMessage {
            external_id: message_id,
            thread_key: conversation.external_id.clone(),
            thread_title: conversation.title.clone(),
            participants: conversation.participants.clone(),
            sender_name: from_name,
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

    #[test]
    fn reply_subjects() {
        assert_eq!(reply_subject(Some("RE: x"), "t"), "RE: x");
        assert_eq!(reply_subject(Some("Lunch"), "t"), "Re: Lunch");
        assert_eq!(reply_subject(None, "Title"), "Re: Title");
    }
}
