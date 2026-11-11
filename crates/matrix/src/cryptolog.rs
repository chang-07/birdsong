use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;

use parking_lot::Mutex;

static LOCK: Mutex<()> = Mutex::new(());

pub fn file() -> PathBuf {
    birdsong_core::paths::support_dir().join("crypto.log")
}

pub fn write(message: &str) {
    let _g = LOCK.lock();
    let stamp = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ");
    let path = file();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "[{stamp}] {message}");
    }
    tracing::debug!(target: "birdsong_matrix::crypto", "{message}");
}

pub fn reset() {
    let _g = LOCK.lock();
    let _ = fs::remove_file(file());
}
