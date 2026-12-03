//! Cross-process lock around OAuth refresh-token refreshes.
//!
//! Microsoft and Fastmail rotate refresh tokens: whoever refreshes second with the
//! old token gets `invalid_grant`. The app and the CLI both refresh, so they take
//! this advisory file lock, then re-read the stored token, before talking to the
//! provider.

use std::fs::{File, OpenOptions};
use std::io;
use std::path::Path;

pub const LOCK_FILE: &str = "oauth-refresh.lock";

/// Held while a refresh is in flight; released on drop (when the file closes).
#[derive(Debug)]
pub struct RefreshLock {
    _file: File,
}

/// Blocks until the lock in `dir` is free. Call from a blocking context.
pub fn acquire_blocking(dir: &Path) -> io::Result<RefreshLock> {
    std::fs::create_dir_all(dir)?;
    let file = OpenOptions::new().create(true).truncate(false).read(true).write(true).open(dir.join(LOCK_FILE))?;
    file.lock()?;
    Ok(RefreshLock { _file: file })
}

/// Async wrapper that waits for the lock on a blocking thread.
pub async fn acquire(dir: &Path) -> io::Result<RefreshLock> {
    let dir = dir.to_path_buf();
    tokio::task::spawn_blocking(move || acquire_blocking(&dir)).await.map_err(io::Error::other)?
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn second_holder_waits_for_the_first() {
        let dir = tempfile::tempdir().unwrap();
        let first = acquire_blocking(dir.path()).unwrap();
        // A separate open file description conflicts with the held lock, even in-process.
        let other = OpenOptions::new().read(true).write(true).open(dir.path().join(LOCK_FILE)).unwrap();
        assert!(matches!(other.try_lock(), Err(std::fs::TryLockError::WouldBlock)));
        drop(first);
        assert!(other.try_lock().is_ok());
    }
}
