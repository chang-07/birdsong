//! The tokio runtime the app's connectors run on, shared with the headless idle
//! benchmark (`crates/cli/examples/idle.rs`) so both measure the same thing.

use tokio::runtime::{Builder, Runtime};

pub fn build(name: &str) -> std::io::Result<Runtime> {
    Builder::new_multi_thread().worker_threads(4).enable_all().thread_name(name).build()
}
