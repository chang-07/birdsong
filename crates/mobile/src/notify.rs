//! Change notifications to the UI.

use std::sync::{Arc, Weak};

use parking_lot::Mutex;

use crate::types::StoreChange;

/// Implemented in Swift. Called on the thread that made the change (a UI
/// call, or the sync layer's thread), so the Swift side must move to the main
/// actor before it touches views. It must not block.
#[uniffi::export(with_foreign)]
pub trait ChangeListener: Send + Sync {
    fn on_change(&self, changes: Vec<StoreChange>);
}

#[derive(Default)]
pub(crate) struct Notifier {
    listeners: Mutex<Vec<(u64, Arc<dyn ChangeListener>)>>,
    next_id: Mutex<u64>,
}

impl Notifier {
    pub(crate) fn add(&self, listener: Arc<dyn ChangeListener>) -> u64 {
        let id = {
            let mut next = self.next_id.lock();
            *next = next.wrapping_add(1);
            *next
        };
        self.listeners.lock().push((id, listener));
        id
    }

    pub(crate) fn remove(&self, id: u64) {
        self.listeners.lock().retain(|(i, _)| *i != id);
    }

    /// Calls every listener with `changes`. The list is copied first, so a
    /// listener may subscribe, cancel or call back into the store.
    pub(crate) fn emit(&self, changes: Vec<StoreChange>) {
        if changes.is_empty() {
            return;
        }
        let listeners: Vec<Arc<dyn ChangeListener>> = self.listeners.lock().iter().map(|(_, l)| l.clone()).collect();
        for l in listeners {
            l.on_change(changes.clone());
        }
    }
}

/// Keeps a listener subscribed while Swift holds it. `cancel()` or releasing
/// the object stops the calls.
#[derive(uniffi::Object)]
pub struct Subscription {
    id: u64,
    notifier: Weak<Notifier>,
}

impl Subscription {
    pub(crate) fn new(id: u64, notifier: &Arc<Notifier>) -> Self {
        Self { id, notifier: Arc::downgrade(notifier) }
    }
}

#[uniffi::export]
impl Subscription {
    pub fn cancel(&self) {
        if let Some(n) = self.notifier.upgrade() {
            n.remove(self.id);
        }
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.cancel();
    }
}
