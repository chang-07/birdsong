use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::Mutex;
use tokio::sync::mpsc::UnboundedSender;

use crate::model::{Account, AccountKind, Conversation, IncomingMessage, Message, Millis};
use crate::outbox::MailEnvelope;
use crate::store::Store;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ConnectorState {
    #[default]
    Idle,
    Connecting,
    Live,
    Error,
}

#[derive(Debug, Clone)]
pub enum EngineEvent {
    Changed(Option<String>),
    Status { account_id: String, state: ConnectorState, detail: Option<String> },
}

#[derive(Clone)]
pub struct Context {
    pub store: Arc<Store>,
    pub account_id: String,
    pub kind: AccountKind,
    events: UnboundedSender<EngineEvent>,
    /// The last status sent, shared by every clone, so a connector that reports
    /// `Live` after each poll doesn't wake the app each time.
    last_status: Arc<Mutex<Option<StatusReport>>>,
}

type StatusReport = (ConnectorState, Option<String>);

impl Context {
    pub fn new(store: Arc<Store>, account: &Account, events: UnboundedSender<EngineEvent>) -> Self {
        Self { store, account_id: account.id.clone(), kind: account.kind, events, last_status: Arc::default() }
    }

    pub fn deliver(&self, m: IncomingMessage) -> bool {
        self.deliver_batch(std::slice::from_ref(&m)) > 0
    }

    pub fn deliver_batch(&self, batch: &[IncomingMessage]) -> usize {
        self.try_deliver_batch(batch).unwrap_or(0)
    }

    /// Like `deliver_batch`, but reports a failed save so callers can hold their
    /// sync cursor back and retry the same messages next time.
    pub fn try_deliver_batch(&self, batch: &[IncomingMessage]) -> anyhow::Result<usize> {
        if batch.is_empty() {
            return Ok(0);
        }
        match self.store.ingest_batch(&self.account_id, self.kind, batch) {
            Ok(ids) => {
                let mut new = 0;
                for id in ids.into_iter().flatten() {
                    new += 1;
                    self.changed(Some(id));
                }
                Ok(new)
            }
            Err(e) => {
                self.status(ConnectorState::Error, Some(format!("could not save messages: {e}")));
                Err(anyhow::anyhow!("could not save messages: {e}"))
            }
        }
    }

    pub fn amend(&self, external_id: &str, body: &str) {
        if let Ok(Some(c)) = self.store.amend_message(&self.account_id, external_id, body) {
            self.changed(Some(c));
        }
    }

    pub fn react(&self, external_id: &str, reactions: &[String]) {
        if let Ok(Some(c)) = self.store.set_reactions(&self.account_id, external_id, reactions) {
            self.changed(Some(c));
        }
    }

    pub fn receipts(&self, receipts: &[(String, Millis, Millis)]) {
        if receipts.is_empty() {
            return;
        }
        if let Ok(changed) = self.store.set_receipts(&self.account_id, receipts) {
            for c in changed {
                self.changed(Some(c));
            }
        }
    }

    pub fn redact(&self, external_id: &str) {
        if let Ok(Some(c)) = self.store.remove_message(&self.account_id, external_id) {
            self.changed(Some(c));
        }
    }

    /// Applies a read flag that changed on the server.
    pub fn set_read(&self, external_id: &str, read: bool) {
        if let Ok(Some(c)) = self.store.set_message_read(&self.account_id, external_id, read) {
            self.changed(Some(c));
        }
    }

    /// Marks a conversation's inbound messages sent at or before `until` read,
    /// after the user read them on another device. No receipt is sent.
    pub fn mark_read_until(&self, thread_key: &str, until: Millis) {
        if let Ok(Some(c)) = self.store.mark_read_until(&self.account_id, thread_key, until) {
            self.changed(Some(c));
        }
    }

    pub fn rename(&self, thread_key: &str, title: &str) {
        if self.store.rename_conversation(&self.account_id, thread_key, title).is_ok() {
            self.changed(None);
        }
    }

    pub fn poke(&self) {
        self.changed(None);
    }

    /// Report the connector's state. Repeating the current state is a no-op.
    pub fn status(&self, state: ConnectorState, detail: Option<String>) {
        {
            let mut last = self.last_status.lock();
            if last.as_ref().is_some_and(|(s, d)| *s == state && *d == detail) {
                return;
            }
            *last = Some((state, detail.clone()));
        }
        let _ = self.events.send(EngineEvent::Status { account_id: self.account_id.clone(), state, detail });
    }

    pub fn cursor(&self, key: &str) -> Option<String> {
        self.store.sync_state(&self.account_id, key).ok().flatten()
    }

    pub fn set_cursor(&self, key: &str, value: &str) {
        if let Err(e) = self.store.set_sync_state(&self.account_id, key, value) {
            tracing::warn!(account = %self.account_id, "could not save sync cursor {key}: {e}");
        }
    }

    fn changed(&self, id: Option<String>) {
        let _ = self.events.send(EngineEvent::Changed(id));
    }
}

#[async_trait]
pub trait Connector: Send + Sync {
    fn account(&self) -> &Account;

    async fn run(&self, ctx: Context) -> anyhow::Result<()>;

    /// True when `run` returning `Ok` means the connector is finished for good
    /// (a scripted demo), so the supervisor should not start it again.
    fn finite(&self) -> bool {
        false
    }

    async fn send(&self, conversation: &Conversation, body: &str, envelope: Option<&MailEnvelope>) -> anyhow::Result<()>;

    async fn reply(&self, conversation: &Conversation, body: &str, _to: &Message) -> anyhow::Result<()> {
        self.send(conversation, body, None).await
    }

    /// Replies to the thread's newest message and everyone on it (email Reply All).
    /// Networks without the idea send a normal reply.
    async fn send_reply_all(&self, conversation: &Conversation, body: &str) -> anyhow::Result<()> {
        self.send(conversation, body, None).await
    }

    /// Whether [`Self::send_reply_all`] differs from a plain reply.
    fn supports_reply_all(&self) -> bool {
        false
    }

    fn threads_replies(&self) -> bool {
        false
    }

    fn supports_reactions(&self) -> bool {
        false
    }

    async fn react(&self, _conversation: &Conversation, _to: &Message, _emoji: &str) -> anyhow::Result<()> {
        anyhow::bail!("reactions aren't supported for this account")
    }

    async fn send_file(&self, _conversation: &Conversation, _path: &std::path::Path, _caption: Option<&str>) -> anyhow::Result<()> {
        anyhow::bail!("sending files isn't supported for this account")
    }

    async fn mark_read(&self, _conversation: &Conversation) -> anyhow::Result<()> {
        Ok(())
    }

    fn as_any(&self) -> &dyn std::any::Any;
}
