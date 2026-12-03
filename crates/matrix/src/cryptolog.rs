use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::PathBuf;

use parking_lot::Mutex;

static LOCK: Mutex<()> = Mutex::new(());

/// Largest the live log may grow before it is rotated to `crypto.log.1`.
pub const MAX_BYTES: u64 = 5 * 1024 * 1024;

pub fn file() -> PathBuf {
    birdsong_core::paths::support_dir().join("crypto.log")
}

fn rotated(path: &std::path::Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".1");
    PathBuf::from(name)
}

/// Moves `path` to `path.1` (replacing any older one) once it reaches `max` bytes.
fn rotate_if_needed(path: &std::path::Path, max: u64) {
    if fs::metadata(path).is_ok_and(|m| m.len() >= max) {
        let _ = fs::rename(path, rotated(path));
    }
}

fn write_to(path: &std::path::Path, max: u64, message: &str) {
    let stamp = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ");
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
        let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
    }
    rotate_if_needed(path, max);
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).mode(0o600).open(path) {
        let _ = f.set_permissions(fs::Permissions::from_mode(0o600));
        let _ = writeln!(f, "[{stamp}] {message}");
    }
}

pub fn write(message: &str) {
    let _g = LOCK.lock();
    write_to(&file(), MAX_BYTES, message);
    tracing::debug!(target: "birdsong_matrix::crypto", "{message}");
}

pub fn reset() {
    let _g = LOCK.lock();
    let _ = fs::remove_file(file());
    let _ = fs::remove_file(rotated(&file()));
}

#[cfg(test)]
pub(crate) fn write_capped(path: &std::path::Path, max: u64, message: &str) {
    write_to(path, max, message);
}
