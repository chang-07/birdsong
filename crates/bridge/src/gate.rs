//! Who may run a helper on an account's data folder, and how others reach the one running.
//!
//! The connector, a sign-in and `remove` can all want the folder; two helpers on it would
//! fight over the database and the network session, so each holds the gate's turn.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use parking_lot::Mutex;
use tokio::sync::{OwnedMutexGuard, watch};

use crate::process::Client;

#[derive(Clone)]
pub(crate) enum Phase {
    /// No helper, but the connector is bringing one up or trying again.
    Down,
    /// A helper takes requests. `live`: it is connected to the network.
    Up { client: Client, live: bool },
    /// No helper until somebody signs in.
    SignedOut,
}

pub(crate) struct Gate {
    turn: Arc<tokio::sync::Mutex<()>>,
    phase: watch::Sender<Phase>,
    /// Grows when somebody else wants the turn; the connector then stops its helper.
    pub wanted: watch::Sender<u64>,
    /// Grows when a sign-in finished.
    pub signed_in: watch::Sender<u64>,
    /// `remove` deleted the folder; the connector must not create it again.
    removed: AtomicBool,
}

static GATES: LazyLock<Mutex<HashMap<String, Arc<Gate>>>> = LazyLock::new(Mutex::default);

pub(crate) fn gate(account_id: &str) -> Arc<Gate> {
    GATES
        .lock()
        .entry(account_id.to_string())
        .or_insert_with(|| {
            Arc::new(Gate {
                turn: Arc::default(),
                phase: watch::Sender::new(Phase::Down),
                wanted: watch::Sender::new(0),
                signed_in: watch::Sender::new(0),
                removed: AtomicBool::new(false),
            })
        })
        .clone()
}

/// The gate of an account something already used in this process.
pub(crate) fn known(account_id: &str) -> Option<Arc<Gate>> {
    GATES.lock().get(account_id).cloned()
}

pub(crate) fn data_dir(account_id: &str) -> anyhow::Result<PathBuf> {
    anyhow::ensure!(birdsong_core::storage::valid_component(account_id), "\"{account_id}\" can't be used as an account id");
    Ok(birdsong_core::paths::bridges().join(account_id))
}

pub(crate) fn delete_dir(dir: &Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

impl Gate {
    /// Waits for the turn without asking anyone to give it up.
    pub async fn wait_turn(&self) -> OwnedMutexGuard<()> {
        self.turn.clone().lock_owned().await
    }

    /// Takes the turn, telling the connector to stop its helper if it has it.
    pub async fn take_turn(&self) -> anyhow::Result<OwnedMutexGuard<()>> {
        let turn = self.turn.clone().lock_owned();
        tokio::pin!(turn);
        // Queue before asking, or the connector could take the turn again first.
        tokio::select! {
            biased;
            got = &mut turn => return Ok(got),
            () = std::future::ready(()) => {}
        }
        self.wanted.send_modify(|n| *n += 1);
        tokio::time::timeout(Duration::from_secs(20), turn)
            .await
            .map_err(|_| anyhow::anyhow!("This account is busy with another sign-in. Try again in a moment."))
    }

    pub fn set_phase(&self, phase: Phase) {
        self.phase.send_replace(phase);
    }

    pub fn set_live(&self, now: bool) {
        self.phase.send_if_modified(|p| match p {
            Phase::Up { live, .. } if *live != now => {
                *live = now;
                true
            }
            _ => false,
        });
    }

    pub fn set_removed(&self, removed: bool) {
        self.removed.store(removed, Ordering::SeqCst);
    }

    pub fn removed(&self) -> bool {
        self.removed.load(Ordering::SeqCst)
    }

    pub fn signed_out(&self) -> bool {
        matches!(&*self.phase.borrow(), Phase::SignedOut)
    }

    /// The running helper, if there is one right now.
    pub fn client(&self) -> Option<Client> {
        match &*self.phase.borrow() {
            Phase::Up { client, .. } => Some(client.clone()),
            _ => None,
        }
    }

    /// The running helper, waiting up to `limit` for one to come up (and, with
    /// `need_live`, to reach the network). Gives up at once when signed out.
    pub async fn wait_client(&self, limit: Duration, need_live: bool) -> Option<Client> {
        let mut phase = self.phase.subscribe();
        let ready = phase.wait_for(|p| match p {
            Phase::Up { live, .. } => *live || !need_live,
            Phase::SignedOut => true,
            Phase::Down => false,
        });
        let _ = tokio::time::timeout(limit, ready).await;
        self.client()
    }
}
