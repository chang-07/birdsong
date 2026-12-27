//! Birdsong for the iPhone app, through UniFFI.
//!
//! The phone keeps a replica of the Mac's database. This crate opens that
//! replica, reads it for the UI, and queues the phone's changes in a local
//! command table. It does not sync: `crates/sync` will fill the replica and
//! deliver the commands through the boundary in [`sync`]. See README.md.

mod commands;
mod engine;
mod notify;
mod queries;
mod replica_store;
pub mod sync;
mod types;

#[cfg(test)]
mod sync_tests;
#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::sync::Arc;

use birdsong_core::{OutboxStatus, Store, paths, storage};
use parking_lot::Mutex;

pub use engine::{BirdsongSync, KeyStore, PairingCheck, SyncMode, SyncState, SyncStatus, SyncStatusListener};
pub use notify::{ChangeListener, Subscription};
pub use sync::SyncEngine;
pub use types::*;

uniffi::setup_scaffolding!("birdsong_core");

const MAX_PAGE: u32 = 500;

/// The phone's local replica of the Mac's data.
#[derive(uniffi::Object)]
pub struct BirdsongReplica {
    store: Store,
    notifier: Arc<notify::Notifier>,
    sync: Mutex<Option<Arc<dyn SyncEngine>>>,
}

impl std::fmt::Debug for BirdsongReplica {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BirdsongReplica").finish_non_exhaustive()
    }
}

fn page_size(limit: u32) -> u32 {
    limit.clamp(1, MAX_PAGE)
}

fn non_empty(id: &str, what: &str) -> MobileResult<()> {
    if id.trim().is_empty() { Err(MobileError::Invalid { message: format!("{what} is empty") }) } else { Ok(()) }
}

#[uniffi::export]
impl BirdsongReplica {
    /// Opens (and creates, the first time) the replica in `directory`, a folder
    /// inside the app container such as
    /// `Library/Application Support/Birdsong`. The database is
    /// `birdsong.sqlite` in that folder. The folder also becomes Birdsong's
    /// support folder for the rest of the process.
    #[uniffi::constructor]
    pub fn open(directory: String) -> MobileResult<Arc<Self>> {
        non_empty(&directory, "directory")?;
        let dir = PathBuf::from(directory);
        storage::ensure_private_dir(&dir)?;
        paths::set_support_dir(dir.clone());
        let store = Store::open(dir.join(paths::DB_NAME))?;
        Self::with_store(store).map(Arc::new)
    }

    pub fn accounts(&self) -> MobileResult<Vec<Account>> {
        Ok(self
            .store
            .accounts()?
            .into_iter()
            .map(|a| Account { id: a.id, kind: a.kind.into(), label: a.label, self_handle: a.self_handle, color_hex: a.color_hex })
            .collect())
    }

    pub fn counts(&self) -> MobileResult<InboxCounts> {
        let c = self.store.counts()?;
        let drafts_pending = i64::try_from(self.pending_drafts()?.len()).unwrap_or(i64::MAX);
        Ok(InboxCounts { total: c.total, unread: c.unread, mail_total: c.mail_total, mail_unread: c.mail_unread, drafts_pending })
    }

    /// One page of conversations, newest activity first. `account_id` limits
    /// the list to one account. `cursor` is the previous page's `next_cursor`.
    pub fn conversations(
        &self,
        filter: ConversationFilter,
        account_id: Option<String>,
        limit: u32,
        cursor: Option<String>,
    ) -> MobileResult<ConversationPage> {
        let cursor = cursor.as_deref().map(queries::Cursor::parse).transpose()?;
        queries::conversations(&self.store, filter, account_id.as_deref(), page_size(limit), cursor)
    }

    pub fn conversation(&self, id: String) -> MobileResult<Option<ConversationSummary>> {
        queries::conversation(&self.store, &id)
    }

    /// Messages of a conversation, oldest first. With `before` unset this is
    /// the newest `limit` messages; with `before` set to a message id it is the
    /// `limit` messages just older than that one.
    pub fn messages(&self, conversation_id: String, before: Option<String>, limit: u32) -> MobileResult<MessagePage> {
        let limit = usize::try_from(page_size(limit)).unwrap_or(1);
        let Some(before) = before else {
            let page = self
                .store
                .conversation_window(&conversation_id, None, limit)?
                .ok_or(MobileError::NotFound { id: conversation_id })?;
            let has_older = page.has_older();
            return Ok(MessagePage { messages: page.messages.into_iter().map(Into::into).collect(), has_older });
        };
        match self.store.message(&before)? {
            Some(m) if m.conversation_id == conversation_id => {}
            Some(_) => return Err(MobileError::Invalid { message: format!("{before} is not in {conversation_id}") }),
            None => return Err(MobileError::NotFound { id: before }),
        }
        let mut older = self.store.messages_before(&conversation_id, &before, limit.saturating_add(1))?;
        let has_older = older.len() > limit;
        if has_older {
            older.remove(0);
        }
        Ok(MessagePage { messages: older.into_iter().map(Into::into).collect(), has_older })
    }

    /// The HTML body of an email, if it has one.
    pub fn message_html(&self, message_id: String) -> MobileResult<Option<String>> {
        Ok(self.store.message_html(&message_id)?)
    }

    /// Full-text search over subject, body and sender, best matches first.
    pub fn search(&self, query: String, limit: u32) -> MobileResult<Vec<SearchResult>> {
        Ok(self.store.search(&query, i64::from(page_size(limit)))?.into_iter().map(Into::into).collect())
    }

    /// Drafts that wait for approval, newest first. A draft the phone already
    /// approved or discarded is left out while that command is on its way.
    pub fn pending_drafts(&self) -> MobileResult<Vec<DraftItem>> {
        let in_flight = commands::drafts_in_flight(&self.store)?;
        Ok(self
            .store
            .outbox(Some(OutboxStatus::Pending))?
            .into_iter()
            .filter(|d| !in_flight.contains(&d.id))
            .map(|d| {
                let env = d.envelope.unwrap_or_default();
                DraftItem {
                    id: d.id,
                    account_id: d.account_id,
                    conversation_id: d.conversation_id,
                    conversation_title: d.conversation_title,
                    network: d.network,
                    body: d.body,
                    created_by: d.created_by,
                    created_at: d.created_at,
                    to: env.to,
                    cc: env.cc,
                    subject: (!env.subject.is_empty()).then_some(env.subject),
                }
            })
            .collect())
    }

    /// Queues a new message. It shows in `queued_commands` until the Mac has it.
    pub fn send_message(&self, conversation_id: String, body: String) -> MobileResult<String> {
        self.queue_command(OutboxCommand::SendMessage { conversation_id, body })
    }

    /// Queues the approval of a draft. `body`, when set, replaces its text.
    pub fn approve_draft(&self, draft_id: String, body: Option<String>) -> MobileResult<String> {
        self.queue_command(OutboxCommand::ApproveDraft { draft_id, body })
    }

    pub fn discard_draft(&self, draft_id: String) -> MobileResult<String> {
        self.queue_command(OutboxCommand::DiscardDraft { draft_id })
    }

    pub fn mark_read(&self, conversation_id: String, read: bool) -> MobileResult<String> {
        self.queue_command(OutboxCommand::MarkRead { conversation_id, read })
    }

    pub fn set_archived(&self, conversation_id: String, archived: bool) -> MobileResult<String> {
        self.queue_command(OutboxCommand::Archive { conversation_id, archived })
    }

    pub fn set_muted(&self, conversation_id: String, muted: bool) -> MobileResult<String> {
        self.queue_command(OutboxCommand::Mute { conversation_id, muted })
    }

    /// Checks `command`, queues it and returns its id. Read, archive and mute
    /// also change the replica at once, so the UI does not wait for the Mac.
    pub fn queue_command(&self, command: OutboxCommand) -> MobileResult<String> {
        let changes = self.validate(&command)?;
        let id = commands::insert(&self.store, &command)?;
        self.apply_locally(&command)?;
        self.notifier.emit(changes);
        self.poke_sync();
        Ok(id)
    }

    /// Commands the Mac does not have yet (queued or failed), oldest first.
    /// With `target_id` set, only those for that conversation or draft: a chat
    /// view uses this to show messages that are still on their way.
    pub fn queued_commands(&self, target_id: Option<String>) -> MobileResult<Vec<QueuedCommand>> {
        commands::undelivered(&self.store, target_id.as_deref())
    }

    /// Queues a failed command again. Returns false if it was not failed.
    pub fn retry_command(&self, id: String) -> MobileResult<bool> {
        if commands::get(&self.store, &id)?.is_none() {
            return Err(MobileError::NotFound { id });
        }
        let moved = commands::requeue_failed(&self.store, &id)?;
        if moved {
            self.notifier.emit(vec![StoreChange::Commands, StoreChange::Drafts]);
            self.poke_sync();
        }
        Ok(moved)
    }

    /// Removes a failed command. Returns false if it was not failed.
    pub fn dismiss_command(&self, id: String) -> MobileResult<bool> {
        let removed = commands::delete_failed(&self.store, &id)?;
        if removed {
            self.notifier.emit(vec![StoreChange::Commands, StoreChange::Drafts]);
        }
        Ok(removed)
    }

    /// Calls `listener` after every change to the replica until the returned
    /// subscription is cancelled or released.
    pub fn subscribe(&self, listener: Arc<dyn ChangeListener>) -> Arc<Subscription> {
        let id = self.notifier.add(listener);
        Arc::new(Subscription::new(id, &self.notifier))
    }
}

impl BirdsongReplica {
    /// A replica on an already open store (tests, and the sync layer's own tools).
    pub fn with_store(store: Store) -> MobileResult<Self> {
        commands::install(&store)?;
        replica_store::install(&store)?;
        Ok(Self { store, notifier: Arc::default(), sync: Mutex::new(None) })
    }

    fn conversation_exists(&self, id: &str) -> MobileResult<()> {
        match self.store.conversation_meta(id)? {
            Some(_) => Ok(()),
            None => Err(MobileError::NotFound { id: id.into() }),
        }
    }

    fn pending_draft(&self, id: &str) -> MobileResult<()> {
        let item = self.store.outbox_item(id)?.ok_or_else(|| MobileError::NotFound { id: id.into() })?;
        if item.status != OutboxStatus::Pending {
            return Err(MobileError::Invalid { message: format!("draft {id} is {}", item.status.as_str()) });
        }
        if commands::drafts_in_flight(&self.store)?.iter().any(|d| d == id) {
            return Err(MobileError::Invalid { message: format!("draft {id} already has a decision queued") });
        }
        Ok(())
    }

    /// Checks the command against the replica and says what the UI must reload.
    fn validate(&self, command: &OutboxCommand) -> MobileResult<Vec<StoreChange>> {
        Ok(match command {
            OutboxCommand::SendMessage { conversation_id, body } => {
                non_empty(body, "message")?;
                self.conversation_exists(conversation_id)?;
                vec![StoreChange::Commands, StoreChange::Messages { conversation_id: conversation_id.clone() }]
            }
            OutboxCommand::ApproveDraft { draft_id, body } => {
                if let Some(b) = body {
                    non_empty(b, "draft")?;
                }
                self.pending_draft(draft_id)?;
                vec![StoreChange::Commands, StoreChange::Drafts]
            }
            OutboxCommand::DiscardDraft { draft_id } => {
                self.pending_draft(draft_id)?;
                vec![StoreChange::Commands, StoreChange::Drafts]
            }
            OutboxCommand::MarkRead { conversation_id, .. } => {
                self.conversation_exists(conversation_id)?;
                vec![
                    StoreChange::Commands,
                    StoreChange::Conversations { ids: vec![conversation_id.clone()] },
                    StoreChange::Messages { conversation_id: conversation_id.clone() },
                ]
            }
            OutboxCommand::Archive { conversation_id, .. } | OutboxCommand::Mute { conversation_id, .. } => {
                self.conversation_exists(conversation_id)?;
                vec![StoreChange::Commands, StoreChange::Conversations { ids: vec![conversation_id.clone()] }]
            }
        })
    }

    /// The part of a command the replica can show before the Mac confirms it.
    fn apply_locally(&self, command: &OutboxCommand) -> MobileResult<()> {
        match command {
            OutboxCommand::MarkRead { conversation_id, read } => self.store.mark_read(conversation_id, *read)?,
            OutboxCommand::Archive { conversation_id, archived } => self.store.set_archived(conversation_id, *archived)?,
            OutboxCommand::Mute { conversation_id, muted } => self.store.set_muted(conversation_id, *muted)?,
            // A send shows through `queued_commands`; drafts through the
            // in-flight filter in `pending_drafts`. Neither touches replicated rows.
            OutboxCommand::SendMessage { .. } | OutboxCommand::ApproveDraft { .. } | OutboxCommand::DiscardDraft { .. } => {}
        }
        Ok(())
    }

    fn poke_sync(&self) {
        let engine = self.sync.lock().clone();
        if let Some(engine) = engine {
            engine.commands_queued();
        }
    }
}
