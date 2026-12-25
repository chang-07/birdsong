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
        slot.task = Some(self.rt.spawn(supervise(connector, ctx, Backoff::default())));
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
        // A removed account's cursors can outlive its purge; a fresh start must not skip history.
        if let Err(e) = self.store.forget_stale_state(&config.id) {
            tracing::warn!("could not clear old sync state for {}: {e}", config.id);
        }
        self.register(config)?;
        self.start(&config.id);
        Ok(())
    }

    pub fn remove_account(&self, id: &str) {
        self.remove_account_in(id, &crate::paths::support_dir());
    }

    /// `remove_account` with the support directory spelled out, so tests never
    /// touch real data. Besides the rows and secrets it deletes the account's
    /// crypto store and cached media/avatars, best effort.
    pub fn remove_account_in(&self, id: &str, support: &std::path::Path) {
        self.detach_account(id);
        self.purge_account_in(id, support);
    }

    /// The fast half of removal, safe on the UI thread: stops the connector and
    /// drops its status, so the account disappears from the lists at once.
    pub fn detach_account(&self, id: &str) {
        if let Some(slot) = self.slots.write().remove(id)
            && let Some(t) = slot.task
        {
            t.abort();
        }
        self.statuses.write().retain(|s| s.account.id != id);
    }

    /// The slow half of removal: deletes the account's rows, secrets and files.
    /// It touches the database and the disk, so run it off the UI thread. Emits
    /// `Changed` when done.
    pub fn purge_account(&self, id: &str) {
        self.purge_account_in(id, &crate::paths::support_dir());
    }

    fn purge_account_in(&self, id: &str, support: &std::path::Path) {
        let footprint = self.store.account_footprint(id).unwrap_or_else(|e| {
            tracing::warn!("could not list cached files for {id}: {e}");
            Default::default()
        });
        if let Err(e) = self.store.delete_account(id) {
            tracing::warn!("could not remove account {id}: {e}");
        }
        crate::secrets::delete_all_in(support, id);
        crate::storage::purge_account(support, id, &footprint);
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
        if let Err(e) = self.store.mark_read(conversation_id, read) {
            tracing::warn!("could not mark {conversation_id} read={read}: {e}");
        }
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
        if let Err(e) = self.store.set_archived(conversation_id, archived) {
            tracing::warn!("could not set archived={archived} on {conversation_id}: {e}");
        }
        self.touch();
    }

    pub fn set_muted(&self, conversation_id: &str, muted: bool) {
        if let Err(e) = self.store.set_muted(conversation_id, muted) {
            tracing::warn!("could not set muted={muted} on {conversation_id}: {e}");
        }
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

    /// Email Reply All: to the newest message's sender and everyone on its To and Cc.
    pub async fn send_reply_all(&self, conversation_id: &str, body: &str) -> anyhow::Result<()> {
        let conv = self
            .store
            .conversation_meta(conversation_id)?
            .ok_or_else(|| anyhow::anyhow!("that conversation no longer exists"))?;
        let c = self
            .connector(&conv.account_id)
            .ok_or_else(|| anyhow::anyhow!("no connector is running for this account"))?;
        c.send_reply_all(&conv, body).await?;
        self.touch();
        Ok(())
    }

    pub fn supports_reply_all(&self, account_id: &str) -> bool {
        self.connector(account_id).is_some_and(|c| c.supports_reply_all())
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

#[derive(Clone, Copy)]
struct Backoff {
    initial: Duration,
    max: Duration,
    /// A run that lasted this long counts as healthy and resets the delay.
    healthy: Duration,
}

impl Default for Backoff {
    fn default() -> Self {
        Self { initial: Duration::from_secs(2), max: Duration::from_secs(300), healthy: Duration::from_secs(60) }
    }
}

/// Keep a connector running: a failure, a panic or an unexpected clean return
/// all restart it after a growing delay. Only `Connector::finite` connectors are
/// allowed to stop on their own.
async fn supervise(connector: Arc<dyn Connector>, ctx: Context, policy: Backoff) {
    let mut backoff = policy.initial;
    loop {
        ctx.status(ConnectorState::Connecting, None);
        let started = std::time::Instant::now();
        let c = connector.clone();
        let run_ctx = ctx.clone();
        let mut inner = AbortOnDrop(tokio::spawn(async move { c.run(run_ctx).await }));
        let outcome = (&mut inner.0).await;
        let detail = match outcome {
            Ok(Ok(())) if connector.finite() => return,
            Ok(Ok(())) => "connector stopped unexpectedly and was restarted".to_string(),
            Ok(Err(e)) => format!("{e:#}"),
            Err(join) if join.is_panic() => "connector crashed and was restarted".to_string(),
            Err(_) => return,
        };
        tracing::warn!(account = %ctx.account_id, "connector stopped: {detail}");
        ctx.status(ConnectorState::Error, Some(detail));
        if started.elapsed() > policy.healthy {
            backoff = policy.initial;
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(policy.max);
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]
    use std::sync::atomic::{AtomicUsize, Ordering};

    use async_trait::async_trait;
    use sha1::Digest;

    use super::*;
    use crate::model::{AccountKind, Conversation, IncomingMessage};
    use crate::outbox::MailEnvelope;

    struct Returns {
        account: Account,
        runs: Arc<AtomicUsize>,
        finite: bool,
        fail: bool,
    }

    #[async_trait]
    impl Connector for Returns {
        fn account(&self) -> &Account {
            &self.account
        }
        async fn run(&self, _ctx: Context) -> anyhow::Result<()> {
            self.runs.fetch_add(1, Ordering::SeqCst);
            if self.fail { anyhow::bail!("boom") } else { Ok(()) }
        }
        fn finite(&self) -> bool {
            self.finite
        }
        async fn send(&self, _: &Conversation, _: &str, _: Option<&MailEnvelope>) -> anyhow::Result<()> {
            Ok(())
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    fn rig(finite: bool, fail: bool) -> (Arc<dyn Connector>, Context, Arc<AtomicUsize>, UnboundedReceiver<EngineEvent>) {
        let account = Account { id: "a".into(), kind: AccountKind::Email, label: "A".into(), self_handle: "a@x.test".into(), color_hex: "#000000".into() };
        let store = Arc::new(Store::in_memory().unwrap());
        store.upsert_account(&account).unwrap();
        let (tx, rx) = unbounded_channel();
        let ctx = Context::new(store, &account, tx);
        let runs = Arc::new(AtomicUsize::new(0));
        (Arc::new(Returns { account, runs: runs.clone(), finite, fail }), ctx, runs, rx)
    }

    const FAST: Backoff = Backoff { initial: Duration::from_millis(1), max: Duration::from_millis(4), healthy: Duration::from_secs(60) };

    #[tokio::test]
    async fn a_connector_that_returns_ok_is_restarted() {
        let (c, ctx, runs, mut events) = rig(false, false);
        let task = tokio::spawn(supervise(c, ctx, FAST));
        tokio::time::timeout(Duration::from_secs(5), async {
            while runs.load(Ordering::SeqCst) < 4 {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await
        .unwrap();
        assert!(!task.is_finished());
        task.abort();
        let mut saw_error = false;
        while let Ok(ev) = events.try_recv() {
            saw_error |= matches!(ev, EngineEvent::Status { state: ConnectorState::Error, .. });
        }
        assert!(saw_error, "the restart should be visible as a status");
    }

    #[tokio::test]
    async fn a_failing_connector_is_restarted_too() {
        let (c, ctx, runs, _events) = rig(false, true);
        let task = tokio::spawn(supervise(c, ctx, FAST));
        tokio::time::sleep(Duration::from_millis(100)).await;
        task.abort();
        assert!(runs.load(Ordering::SeqCst) >= 3);
    }

    #[tokio::test]
    async fn a_finite_connector_is_left_alone_when_it_finishes() {
        let (c, ctx, runs, _events) = rig(true, false);
        tokio::time::timeout(Duration::from_secs(5), supervise(c, ctx, FAST)).await.unwrap();
        assert_eq!(runs.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn removing_an_account_deletes_its_crypto_store_and_refuses_traversal() {
        let tmp = tempfile::tempdir().unwrap();
        let support = tmp.path().join("support");
        std::fs::create_dir_all(support.join("crypto/a")).unwrap();
        std::fs::create_dir_all(support.join("crypto/other")).unwrap();
        std::fs::create_dir_all(support.join("media")).unwrap();
        std::fs::write(support.join("crypto/a/db"), b"x").unwrap();
        std::fs::write(support.join("config.json"), b"{}").unwrap();

        let (engine, _rx) = Engine::new(Arc::new(Store::in_memory().unwrap()), Handle::current(), Box::new(|_| anyhow::bail!("unused")));
        engine
            .store
            .upsert_account(&Account { id: "a".into(), kind: AccountKind::Email, label: "A".into(), self_handle: "a@x.test".into(), color_hex: "#000000".into() })
            .unwrap();
        engine
            .store
            .ingest(
                "a",
                AccountKind::Email,
                &IncomingMessage {
                    external_id: "m1".into(),
                    thread_key: "t".into(),
                    thread_title: "T".into(),
                    sender_handle: "s".into(),
                    sent_at: 1,
                    attachments: vec![crate::model::Attachment { filename: "p.png".into(), mime_type: "image/png".into(), size: 1, url: Some("mxc://srv/p".into()), key: None, iv: None }],
                    ..Default::default()
                },
            )
            .unwrap();
        let cached = support.join("media").join(format!("{}.png", hex::encode(sha1::Sha1::digest(b"mxc://srv/p"))));
        std::fs::write(&cached, b"x").unwrap();
        let draft = |account: &str, title: &str| crate::outbox::Draft {
            account_id: account.into(),
            conversation_id: format!("{account}-c"),
            conversation_external_id: "x".into(),
            conversation_title: title.into(),
            network: Some("Mail".into()),
            body: "secret words".into(),
            ..Default::default()
        };
        let sent = engine.store.enqueue_draft(&draft("a", "Lunch")).unwrap();
        engine.store.set_outbox_status(&sent.id, OutboxStatus::Sent, None).unwrap();
        let failed = engine.store.enqueue_draft(&draft("a", "Rent")).unwrap();
        engine.store.set_outbox_status(&failed.id, OutboxStatus::Failed, Some("boom")).unwrap();
        engine.store.audit("app", "send-failed", Some("boom"));
        engine.store.enqueue_draft(&draft("b", "Other")).unwrap();
        let audit = |store: &Store| -> Vec<String> {
            store
                .read(|c| {
                    let mut s = c.prepare("SELECT detail FROM audit_log ORDER BY id")?;
                    Ok(s.query_map([], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?)
                })
                .unwrap()
        };
        assert_eq!(audit(&engine.store).len(), 4);

        engine.remove_account_in("a", &support);
        let left = engine.store.outbox(None).unwrap();
        assert_eq!(left.iter().map(|i| i.account_id.as_str()).collect::<Vec<_>>(), ["b"], "sent and failed drafts go too");
        assert_eq!(audit(&engine.store), ["Mail:Other"]);
        assert!(!support.join("crypto/a").exists());
        assert!(!cached.exists());
        assert!(support.join("crypto/other").exists());
        assert!(engine.store.accounts().unwrap().is_empty());

        engine.remove_account_in("../..", &support);
        assert!(support.join("config.json").exists());
        assert!(tmp.path().exists());
    }
}
