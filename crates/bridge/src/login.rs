use std::collections::HashMap;

use birdsong_core::AccountConfig;

use crate::{Flow, Step};

/// One sign-in attempt. It runs its own helper process; dropping it stops the process.
pub struct Login {
    _private: (),
}

impl Login {
    pub async fn open(_network: &str, _account_id: &str) -> anyhow::Result<Login> {
        anyhow::bail!("not implemented")
    }

    pub async fn flows(&self) -> anyhow::Result<Vec<Flow>> {
        anyhow::bail!("not implemented")
    }

    pub async fn start(&self, _flow: &str) -> anyhow::Result<Step> {
        anyhow::bail!("not implemented")
    }

    pub async fn input(&self, _fields: HashMap<String, String>) -> anyhow::Result<Step> {
        anyhow::bail!("not implemented")
    }

    pub async fn cookies(&self, _fields: HashMap<String, String>) -> anyhow::Result<Step> {
        anyhow::bail!("not implemented")
    }

    pub async fn wait(&self) -> anyhow::Result<Step> {
        anyhow::bail!("not implemented")
    }

    /// Stops the attempt and deletes the account's data folder.
    pub async fn cancel(self) {}

    /// After `Step::Done`: stops the helper and keeps the data for the connector.
    pub async fn finish(self) -> anyhow::Result<()> {
        anyhow::bail!("not implemented")
    }
}

/// Signs out on the network and deletes the account's data folder.
pub async fn remove(_account: &AccountConfig) -> anyhow::Result<()> {
    anyhow::bail!("not implemented")
}
