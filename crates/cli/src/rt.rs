//! The CLI is synchronous; the mail crate is async. One shared runtime, built on
//! first use, lets the CLI call into the mail crate with `block_on`. IMAP
//! connections must keep using the runtime that opened them, hence the single
//! static instance.

use std::future::Future;
use std::sync::OnceLock;

use tokio::runtime::{Builder, Runtime};

use crate::error::{CliError, Res};

static RUNTIME: OnceLock<Result<Runtime, String>> = OnceLock::new();

pub fn block_on<F: Future>(future: F) -> Res<F::Output> {
    let rt = RUNTIME
        .get_or_init(|| Builder::new_multi_thread().worker_threads(1).enable_all().thread_name("birdsong-cli").build().map_err(|e| e.to_string()))
        .as_ref()
        .map_err(|e| CliError(format!("could not start the async runtime: {e}")))?;
    Ok(rt.block_on(future))
}
