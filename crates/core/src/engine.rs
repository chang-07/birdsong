use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::RwLock;
use tokio::runtime::Handle;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::task::JoinHandle;

use crate::config::AccountConfig;
use crate::connector::{Connector, ConnectorState, Context, EngineEvent};
use crate::model::Account;
use crate::outbox::{OutboxError, OutboxItem, OutboxStatus, Policy};
use crate::store::Store;

pub type Factory = dyn Fn(&AccountConfig) -> anyhow::Result<Arc<dyn Connector>> + Send + Sync;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountStatus {
    pub account: Account,
    pub state: ConnectorState,
    pub detail: Option<String>,
}

struct Slot {
    connector: Arc<dyn Connector>,
    task: Option<JoinHandle<()>>,
}

pub struct Engine {
    pub store: Arc<Store>,
    rt: Handle,
    factory: Box<Factory>,
    slots: RwLock<HashMap<String, Slot>>,
    statuses: Arc<RwLock<Vec<AccountStatus>>>,
    events: UnboundedSender<EngineEvent>,
    pub policy: Policy,
}

impl Engine {
    pub fn new(store: Arc<Store>, rt: Handle, factory: Box<Factory>) -> (Arc<Self>, UnboundedReceiver<EngineEvent>) {
        let (tx, rx) = unbounded_channel();
        let engine = Arc::new(Self {
            store,
            rt,
            factory,
            slots: RwLock::new(HashMap::new()),
            statuses: Arc::new(RwLock::new(Vec::new())),
            events: tx,
            policy: Policy::default(),
        });
        (engine, rx)
    }

    pub fn runtime(&self) -> &Handle {
        &self.rt
    }

    pub fn statuses(&self) -> Vec<AccountStatus> {
        self.statuses.read().clone()
    }

    pub fn apply_status(&self, account_id: &str, state: ConnectorState, detail: Option<String>) {
        if let Some(s) = self.statuses.write().iter_mut().find(|s| s.account.id == account_id) {
            s.state = state;
            s.detail = detail;
        }
    }

    pub fn register(&self, config: &AccountConfig) -> anyhow::Result<()> {
        self.register_connector((self.factory)(config)?)
    }

    pub fn register_connector(&self, connector: Arc<dyn Connector>) -> anyhow::Result<()> {
        let account = connector.account().clone();
        self.store.upsert_account(&account)?;
        {
            let mut st = self.statuses.write();
            st.retain(|s| s.account.id != account.id);
            st.push(AccountStatus { account: account.clone(), state: ConnectorState::Idle, detail: None });
        }
        if let Some(old) = self.slots.write().insert(account.id.clone(), Slot { connector, task: None })
            && let Some(t) = old.task
        {
            t.abort();
        }
        Ok(())
    }

    pub fn start(&self, account_id: &str) {
        let mut slots = self.slots.write();
        let Some(slot) = slots.get_mut(account_id) else { return };
        if slot.task.as_ref().is_some_and(|t| !t.is_finished()) {
            return;
        }
        let connector = slot.connector.clone();
        let ctx = Context::new(self.store.clone(), connector.account(), self.events.clone());
        slot.task = Some(self.rt.spawn(supervise(connector, ctx)));
    }

    pub fn start_all(&self) {
        let ids: Vec<String> = self.slots.read().keys().cloned().collect();
        for id in ids {
            self.start(&id);
        }
    }

    pub fn restart(&self, account_id: &str) {
        if let Some(t) = self.slots.write().get_mut(account_id).and_then(|s| s.task.take()) {
            t.abort();
        }
        self.start(account_id);
    }

    pub fn add_and_start(&self, config: &AccountConfig) -> anyhow::Result<()> {
        self.register(config)?;
        self.start(&config.id);
        Ok(())
    }

    pub fn remove_account(&self, id: &str) {
        if let Some(slot) = self.slots.write().remove(id)
            && let Some(t) = slot.task
        {
            t.abort();
        }
        self.statuses.write().retain(|s| s.account.id != id);
        if let Err(e) = self.store.delete_account(id) {
            tracing::warn!("could not remove account {id}: {e}");
        }
        crate::secrets::delete_all(id);
        let _ = self.events.send(EngineEvent::Changed(None));
    }

    pub fn stop_all(&self) {
        for slot in self.slots.write().values_mut() {
            if let Some(t) = slot.task.take() {
                t.abort();
            }
        }
    }

    pub fn connector(&self, account_id: &str) -> Option<Arc<dyn Connector>> {
        self.slots.read().get(account_id).map(|s| s.connector.clone())
    }

    pub fn touch(&self) {
        let _ = self.events.send(EngineEvent::Changed(None));
    }

    pub fn mark_read(&self, conversation_id: &str, read: bool) {
        let _ = self.store.mark_read(conversation_id, read);
        self.touch();
        if !read {
            return;
        }
        let Ok(Some(conv)) = self.store.conversation_meta(conversation_id) else { return };
        if let Some(c) = self.connector(&conv.account_id) {
            self.rt.spawn(async move {
                if let Err(e) = c.mark_read(&conv).await {
                    tracing::warn!("read receipt failed: {e:#}");
                }
            });
        }
    }

    pub fn set_archived(&self, conversation_id: &str, archived: bool) {
        let _ = self.store.set_archived(conversation_id, archived);
        self.touch();
    }

    pub fn set_muted(&self, conversation_id: &str, muted: bool) {
        let _ = self.store.set_muted(conversation_id, muted);
        self.touch();
    }

    pub async fn send(&self, conversation_id: &str, body: &str) -> anyhow::Result<()> {
        self.send_reply(conversation_id, body, None).await
    }

    pub async fn react(&self, message_id: &str, emoji: &str) -> anyhow::Result<()> {
        let m = self.store.message(message_id)?.ok_or_else(|| anyhow::anyhow!("that message no longer exists"))?;
        let conv = self
            .store
            .conversation_meta(&m.conversation_id)?
            .ok_or_else(|| anyhow::anyhow!("that conversation no longer exists"))?;
        let c = self
            .connector(&conv.account_id)
            .ok_or_else(|| anyhow::anyhow!("no connector is running for this account"))?;
        c.react(&conv, &m, emoji).await?;
        if !m.reactions.iter().any(|r| r == emoji) {
            let mut next = m.reactions.clone();
            next.push(emoji.to_string());
            let _ = self.store.set_reactions(&m.account_id, &m.external_id, &next);
        }
        self.touch();
        Ok(())
    }

    pub async fn send_files(&self, conversation_id: &str, paths: &[std::path::PathBuf], caption: Option<&str>) -> anyhow::Result<()> {
        let conv = self
            .store
            .conversation_meta(conversation_id)?
            .ok_or_else(|| anyhow::anyhow!("that conversation no longer exists"))?;
        let c = self
            .connector(&conv.account_id)
            .ok_or_else(|| anyhow::anyhow!("no connector is running for this account"))?;
        for (i, p) in paths.iter().enumerate() {
            c.send_file(&conv, p, if i + 1 == paths.len() { caption } else { None }).await?;
        }
        self.touch();
        Ok(())
    }

    pub fn supports_reactions(&self, account_id: &str) -> bool {
        self.connector(account_id).is_some_and(|c| c.supports_reactions())
    }

    pub fn threads_replies(&self, account_id: &str) -> bool {
        self.connector(account_id).is_some_and(|c| c.threads_replies())
    }

    pub async fn send_reply(&self, conversation_id: &str, body: &str, reply_to: Option<&str>) -> anyhow::Result<()> {
        let conv = self
            .store
            .conversation_meta(conversation_id)?
            .ok_or_else(|| anyhow::anyhow!("that conversation no longer exists"))?;
        let c = self
            .connector(&conv.account_id)
            .ok_or_else(|| anyhow::anyhow!("no connector is running for this account"))?;
        let target = match reply_to {
            Some(id) => self.store.message(id)?.filter(|m| m.conversation_id == conv.id),
            None => None,
        };
        match target {
            Some(m) => c.reply(&conv, body, &m).await?,
            None => c.send(&conv, body, None).await?,
        }
        self.touch();
        Ok(())
    }

    pub async fn approve(&self, id: &str, approver: &str) -> Result<OutboxItem, OutboxError> {
        let item = self.store.pending_item(id)?;
        if let Some(net) = self.policy.blocks(item.network.as_deref()) {
            self.store.set_outbox_status(id, OutboxStatus::Failed, Some(&format!("network {net} blocked by policy")))?;
            self.store.audit(approver, "send-blocked", Some(&net));
            return Err(OutboxError::NetworkBlocked(net));
        }
        if !self.store.claim_pending(id)? {
            return Err(OutboxError::NotPending(id.into(), "approved"));
        }
        // Re-read after claiming: edits are refused once the item is no longer pending,
        // so this is the final body, not the one read before an edit landed.
        let item = self.store.outbox_item(id)?.ok_or_else(|| OutboxError::NotFound(id.into()))?;
        let result = self.dispatch(&item).await;
        match result {
            Ok(()) => {
                self.store.set_outbox_status(id, OutboxStatus::Sent, None)?;
                let detail = format!("{}:{}", item.network.as_deref().unwrap_or("?"), item.conversation_title);
                self.store.audit(approver, "send", Some(&detail));
            }
            Err(e) => {
                let msg = format!("{e:#}");
                self.store.set_outbox_status(id, OutboxStatus::Failed, Some(&msg))?;
                self.store.audit(approver, "send-failed", Some(&msg));
                return Err(OutboxError::Dispatch(msg));
            }
        }
        self.touch();
        self.store.outbox_item(id)?.ok_or_else(|| OutboxError::NotFound(id.into()))
    }

    async fn dispatch(&self, item: &OutboxItem) -> anyhow::Result<()> {
        let c = self
            .connector(&item.account_id)
            .ok_or_else(|| anyhow::anyhow!("no connector is running for account {}", item.account_id))?;
        let found = match self.store.conversation_meta(&item.conversation_id)? {
            Some(c) => Some(c),
            None => self.store.conversation_by_external(&item.account_id, &item.conversation_external_id)?,
        };
        let conv = match (found, item.envelope.as_ref()) {
            (Some(c), _) => c,
            (None, Some(env)) => crate::model::Conversation {
                id: item.conversation_id.clone(),
                account_id: item.account_id.clone(),
                kind: crate::model::AccountKind::Email,
                external_id: item.conversation_external_id.clone(),
                title: env.subject.clone(),
                participants: env.to.iter().chain(env.cc.iter()).cloned().collect(),
                last_activity: 0,
                unread_count: 0,
                archived: false,
                muted: false,
            },
            (None, None) => anyhow::bail!("that conversation no longer exists"),
        };
        c.send(&conv, &item.body, item.envelope.as_ref()).await
    }
}

struct AbortOnDrop<T>(JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn supervise(connector: Arc<dyn Connector>, ctx: Context) {
    let mut backoff = Duration::from_secs(2);
    loop {
        ctx.status(ConnectorState::Connecting, None);
        let started = std::time::Instant::now();
        let c = connector.clone();
        let run_ctx = ctx.clone();
        let mut inner = AbortOnDrop(tokio::spawn(async move { c.run(run_ctx).await }));
        let outcome = (&mut inner.0).await;
        let detail = match outcome {
            Ok(Ok(())) => return,
            Ok(Err(e)) => format!("{e:#}"),
            Err(join) if join.is_panic() => "connector crashed and was restarted".to_string(),
            Err(_) => return,
        };
        tracing::warn!(account = %ctx.account_id, "connector stopped: {detail}");
        ctx.status(ConnectorState::Error, Some(detail));
        if started.elapsed() > Duration::from_secs(60) {
            backoff = Duration::from_secs(2);
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(Duration::from_secs(300));
    }
}
