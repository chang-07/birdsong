use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use birdsong_core::AccountConfig;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::OwnedMutexGuard;

use crate::gate::{Gate, data_dir, delete_dir, gate};
use crate::networks::{Network, available, binary, missing, network};
use crate::process::{Client, Process};
use crate::protocol::{BridgeError, Event};
use crate::{Flow, Step};

/// Signing in talks to the network and can take a while on a slow line.
const STEP: Duration = Duration::from_secs(180);
const QUICK: Duration = Duration::from_secs(30);
const LIVE: Duration = Duration::from_secs(20);

/// One sign-in attempt. It runs its own helper process; dropping it stops the process and
/// leaves the data folder. While it exists, the account's connector (if any) waits.
pub struct Login {
    // Dropped in this order: the helper is gone before anyone else gets the folder.
    process: Process,
    client: Client,
    dir: PathBuf,
    /// The folder holds no earlier sign-in that `cancel` would destroy.
    fresh: bool,
    gate: Arc<Gate>,
    _turn: OwnedMutexGuard<()>,
}

fn find(id: &str) -> anyhow::Result<&'static Network> {
    network(id).ok_or_else(|| anyhow::anyhow!("Birdsong doesn't know the chat network \"{id}\""))
}

impl Login {
    /// Starts a helper for a new or signed-out account. `account_id` is the id the
    /// account's `AccountConfig` has or will have.
    pub async fn open(network: &str, account_id: &str) -> anyhow::Result<Login> {
        let network = find(network)?;
        let dir = data_dir(account_id)?;
        let Some(binary) = binary().filter(|_| available()) else { return Err(missing(network)) };
        let gate = gate(account_id);
        let turn = gate.take_turn().await?;
        let existed = dir.exists();
        let (process, events) = Process::spawn(&binary, network, &dir)?;
        // Nothing is started, so there is nothing to hear; unread events would block.
        drop(events);
        let client = process.client();
        match client.hello().await {
            Ok(hello) => {
                gate.set_removed(false);
                Ok(Login { process, client, dir, fresh: hello.logins.is_empty(), gate, _turn: turn })
            }
            Err(e) => {
                process.stop().await;
                if !existed {
                    let _ = delete_dir(&dir);
                }
                Err(e)
            }
        }
    }

    pub async fn flows(&self) -> anyhow::Result<Vec<Flow>> {
        #[derive(Deserialize)]
        struct Flows {
            #[serde(default, deserialize_with = "crate::step::nullable")]
            flows: Vec<Flow>,
        }
        Ok(self.client.request::<Flows>("login_flows", json!({}), Some(QUICK)).await?.flows)
    }

    async fn step(&self, method: &str, params: Value, limit: Option<Duration>) -> anyhow::Result<Step> {
        Ok(self.client.request(method, params, limit).await?)
    }

    pub async fn start(&self, flow: &str) -> anyhow::Result<Step> {
        self.step("login_start", json!({ "flow": flow }), Some(STEP)).await
    }

    pub async fn input(&self, fields: HashMap<String, String>) -> anyhow::Result<Step> {
        self.step("login_input", json!({ "fields": fields }), Some(STEP)).await
    }

    pub async fn cookies(&self, fields: HashMap<String, String>) -> anyhow::Result<Step> {
        self.step("login_cookies", json!({ "fields": fields }), Some(STEP)).await
    }

    /// Waits, for as long as it takes, until the code on screen is used or replaced.
    pub async fn wait(&self) -> anyhow::Result<Step> {
        self.step("login_wait", json!({}), None).await
    }

    /// Stops the attempt and deletes the account's data folder, unless the folder held a
    /// sign-in from before: signing in again and changing your mind keeps the old one.
    pub async fn cancel(self) {
        let _ = self.client.request::<Value>("login_cancel", json!({}), Some(Duration::from_secs(3))).await;
        self.process.stop().await;
        if self.fresh
            && let Err(e) = delete_dir(&self.dir)
        {
            tracing::warn!("could not delete the data of a cancelled sign-in: {e}");
        }
    }

    /// After `Step::Done`: stops the helper and keeps the data. A connector that waits for
    /// this sign-in starts by itself.
    pub async fn finish(self) -> anyhow::Result<()> {
        self.process.stop().await;
        self.gate.signed_in.send_modify(|n| *n += 1);
        Ok(())
    }
}

/// Signs out on the network and deletes the account's data folder. The folder is deleted
/// even when signing out fails; the error then says so, and calling again succeeds.
pub async fn remove(account: &AccountConfig) -> anyhow::Result<()> {
    let dir = data_dir(&account.id)?;
    let network = find(account.network.as_deref().unwrap_or_default());
    let gate = gate(&account.id);
    gate.set_removed(true);
    if !dir.exists() {
        return Ok(());
    }
    // The connector's helper is already connected, which signing out needs.
    let mut signed_out = match gate.client() {
        Some(client) => logout(&client).await,
        None => Err(BridgeError::stopped()),
    };
    let _turn = gate.take_turn().await?;
    if let (Err(_), Ok(network)) = (&signed_out, &network) {
        signed_out = logout_with_own_helper(network, &dir).await;
    }
    delete_dir(&dir)?;
    signed_out.map_err(|e| {
        let name = network.map_or("the chat network", |n| n.name);
        anyhow::anyhow!("The account was removed from this Mac, but Birdsong couldn't sign out of {name}: {e} You can end the session in {name}'s own settings.")
    })
}

async fn logout(client: &Client) -> Result<(), BridgeError> {
    match client.request::<Value>("logout", json!({}), Some(QUICK)).await {
        Err(e) if !e.signed_out() => Err(e),
        _ => Ok(()),
    }
}

async fn logout_with_own_helper(network: &'static Network, dir: &std::path::Path) -> Result<(), BridgeError> {
    let failed = |e: anyhow::Error| BridgeError::new("internal", format!("{e:#}"));
    let binary = binary().filter(|_| available()).ok_or_else(|| failed(missing(network)))?;
    let (process, mut events) = Process::spawn(&binary, network, dir).map_err(failed)?;
    let client = process.client();
    let out = async {
        if client.hello().await.map_err(failed)?.logins.is_empty() {
            return Ok(());
        }
        let connected = async {
            while let Some(e) = events.recv().await {
                if matches!(&e.event, Event::State { state, .. } if state == "live" || state == "logged_out") {
                    break;
                }
            }
        };
        client.notify("start", &json!({}));
        let _ = tokio::time::timeout(LIVE, connected).await;
        drop(events);
        logout(&client).await
    }
    .await;
    process.stop().await;
    out
}
