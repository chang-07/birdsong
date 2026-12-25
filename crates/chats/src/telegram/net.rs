//! Starting a grammers client on a session, and reading its errors.

use std::sync::Arc;

use grammers_client::sender::{ConnectionParams, UpdatesConfiguration};
use grammers_client::session::updates::UpdatesLike;
use grammers_client::{Client, InvocationError, SenderPool};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use super::keys::AppKeys;
use super::map::{Problem, explain_rpc};
use super::session::FileSession;

/// A running client. Dropping it stops the connection.
pub struct Running {
    pub client: Client,
    pub session: Arc<FileSession>,
    pub updates: Option<mpsc::Receiver<UpdatesLike>>,
    quit: grammers_client::sender::SenderPoolHandle,
    task: JoinHandle<()>,
}

impl Running {
    /// Start the connection pool. Must run inside a Tokio runtime.
    pub fn start(keys: &AppKeys, session: Arc<FileSession>) -> Self {
        let params = ConnectionParams {
            device_model: "Mac".into(),
            app_version: format!("Birdsong {}", env!("CARGO_PKG_VERSION")),
            ..ConnectionParams::default()
        };
        let SenderPool { runner, handle, updates } = SenderPool::with_configuration(Arc::clone(&session), keys.api_id, params);
        let quit = handle.thin.clone();
        let client = Client::new(handle);
        let task = tokio::spawn(runner.run());
        Self { client, session, updates: Some(updates), quit, task }
    }

    pub fn updates_configuration() -> UpdatesConfiguration {
        UpdatesConfiguration { catch_up: true }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.session.flush();
        self.quit.quit();
        self.task.abort();
    }
}

pub fn problem(e: &InvocationError) -> Problem {
    match e {
        InvocationError::Rpc(rpc) => explain_rpc(rpc.code, &rpc.name, rpc.value),
        InvocationError::Io(e) => Problem::Other(format!("Could not reach Telegram: {e}")),
        InvocationError::Transport(e) => {
            let text = e.to_string();
            // A 404 from the transport means the server no longer knows this key.
            if text.contains("negative length -404") {
                Problem::SignedOut("Telegram no longer knows this session. Remove the account and add Telegram again to sign in again.".into())
            } else {
                Problem::Other(format!("Could not reach Telegram: {text}"))
            }
        }
        other => Problem::Other(format!("Telegram: {other}")),
    }
}

/// The seconds of a flood wait, when `e` is one.
pub fn flood_wait(e: &InvocationError) -> Option<u32> {
    match e {
        InvocationError::Rpc(rpc) => super::map::flood_wait_secs(rpc.code, &rpc.name, rpc.value),
        _ => None,
    }
}

pub fn explain(e: &InvocationError) -> String {
    match problem(e) {
        Problem::SignedOut(s) | Problem::Other(s) => s,
    }
}
