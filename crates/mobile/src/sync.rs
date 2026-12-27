//! The boundary between the phone replica and `crates/sync`.
//!
//! Two directions cross it:
//!
//! - **In (apply remote changes).** The sync layer writes rows it received
//!   from the Mac through [`BirdsongReplica::apply_remote`]. That call runs the
//!   writes, puts back the local effect of commands the Mac has not seen yet,
//!   and tells the UI what changed.
//! - **Out (drain the outbox).** The sync layer reads
//!   [`BirdsongReplica::pending_commands`], sends them to the Mac in `seq`
//!   order, and reports each result with [`BirdsongReplica::mark_delivered`]
//!   or [`BirdsongReplica::mark_failed`].
//!
//! A sync engine plugs in with [`SyncEngine`] and
//! [`BirdsongReplica::attach_sync`]. None of this is exported to Swift: the
//! sync layer is Rust and links into the same static library.

use std::sync::{Arc, Weak};

use birdsong_core::Store;

use crate::types::{CommandStatus, MobileError, MobileResult, OutboxCommand, QueuedCommand, StoreChange};
use crate::{BirdsongReplica, commands};

/// Implemented by `crates/sync` (or by glue in this crate around it).
pub trait SyncEngine: Send + Sync {
    /// Called once by `attach_sync`. Keep the `Weak`: the replica owns the
    /// engine, so a strong reference here would leak both.
    fn attached(&self, replica: Weak<BirdsongReplica>);

    /// A command was queued or re-queued. Deliver soon. Called on the thread
    /// that queued it (often the UI's), so it must not block.
    fn commands_queued(&self);
}

impl BirdsongReplica {
    /// Connects a sync engine. A second call replaces the first engine.
    pub fn attach_sync(self: &Arc<Self>, engine: Arc<dyn SyncEngine>) {
        *self.sync.lock() = Some(engine.clone());
        engine.attached(Arc::downgrade(self));
    }

    /// Read access for the sync layer (its cursors live in `sync_state`).
    pub fn store(&self) -> &Store {
        &self.store
    }

    /// Applies changes from the Mac. `apply` writes them with `Store`'s own
    /// methods (`upsert_account`, `ingest_batch`, `set_archived`, ...) and
    /// returns what it changed. Then read, archive and mute commands that are
    /// still queued are applied again, so a snapshot from before the Mac saw
    /// them does not undo them on screen. Listeners hear about everything.
    pub fn apply_remote(&self, apply: impl FnOnce(&Store) -> MobileResult<Vec<StoreChange>>) -> MobileResult<()> {
        let mut changes = apply(&self.store)?;
        for queued in commands::queued(&self.store, u32::MAX)? {
            self.apply_locally(&queued.command)?;
            match &queued.command {
                OutboxCommand::MarkRead { conversation_id, .. }
                | OutboxCommand::Archive { conversation_id, .. }
                | OutboxCommand::Mute { conversation_id, .. } => {
                    changes.push(StoreChange::Conversations { ids: vec![conversation_id.clone()] });
                }
                OutboxCommand::SendMessage { .. } | OutboxCommand::ApproveDraft { .. } | OutboxCommand::DiscardDraft { .. } => {}
            }
        }
        changes.dedup();
        self.notifier.emit(changes);
        Ok(())
    }

    /// Up to `limit` queued commands, oldest first.
    pub fn pending_commands(&self, limit: u32) -> MobileResult<Vec<QueuedCommand>> {
        commands::queued(&self.store, limit)
    }

    /// The Mac has these commands. Ids that are unknown or not queued are skipped.
    pub fn mark_delivered(&self, ids: &[String]) -> MobileResult<()> {
        let mut any = false;
        for id in ids {
            match commands::transition(&self.store, id, &[CommandStatus::Queued], CommandStatus::Delivered, None) {
                Ok(moved) => any |= moved,
                Err(MobileError::NotFound { .. }) => {}
                Err(e) => return Err(e),
            }
        }
        if any {
            self.notifier.emit(vec![StoreChange::Commands]);
        }
        Ok(())
    }

    /// The Mac refused the command, or it cannot be delivered. The UI shows
    /// `error` and lets the person retry or dismiss it. A refused draft
    /// decision shows the draft again.
    pub fn mark_failed(&self, id: &str, error: &str) -> MobileResult<()> {
        if commands::transition(&self.store, id, &[CommandStatus::Queued], CommandStatus::Failed, Some(error))? {
            self.notifier.emit(vec![StoreChange::Commands, StoreChange::Drafts]);
        }
        Ok(())
    }

    /// Deletes delivered commands delivered before `older_than` (ms since
    /// 1970). Returns how many went.
    pub fn prune_delivered(&self, older_than: i64) -> MobileResult<usize> {
        commands::prune_delivered(&self.store, older_than)
    }
}
