//! The tokio runtime the app's connectors run on, shared with the headless idle
//! benchmark (`crates/cli/examples/idle.rs`) so both measure the same thing.

use std::time::Duration;

use tokio::runtime::{Builder, Runtime};

/// Connectors spend their lives waiting on sockets, kqueue and timers; the CPU work
/// (parsing, SQLite) is short. Two workers keep one free while the other parses a
/// big sync, and each extra idle worker is one more thread to wake when work lands.
const WORKERS: usize = 2;

/// iMessage and Apple Mail poll on blocking threads every 15–30 s. Tokio's default
/// 10 s keep-alive let each of those threads exit and be re-created on the next
/// poll; a minute keeps them parked (no wakeups while parked) instead.
const BLOCKING_KEEP_ALIVE: Duration = Duration::from_secs(60);

pub fn build(name: &str) -> std::io::Result<Runtime> {
    Builder::new_multi_thread()
        .worker_threads(WORKERS)
        .thread_keep_alive(BLOCKING_KEEP_ALIVE)
        .enable_all()
        .thread_name(name)
        .build()
}
