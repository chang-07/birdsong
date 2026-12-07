use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use parking_lot::Mutex;

static LOG: Mutex<Option<Log>> = Mutex::new(None);

/// Largest the live log may grow before it is rotated to `crypto.log.1`.
pub const MAX_BYTES: u64 = 5 * 1024 * 1024;
const RECHECK_EVERY: u32 = 64;

pub fn file() -> PathBuf {
    birdsong_core::paths::support_dir().join("crypto.log")
}

fn rotated(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".1");
    PathBuf::from(name)
}

struct Log {
    path: PathBuf,
    file: Option<File>,
    len: u64,
    writes: u32,
}

impl Log {
    fn new(path: PathBuf) -> Self {
        Self { path, file: None, len: 0, writes: 0 }
    }

    fn open(&mut self) {
        if let Some(parent) = self.path.parent() {
            let _ = fs::create_dir_all(parent);
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
        self.file = OpenOptions::new().create(true).append(true).mode(0o600).open(&self.path).ok();
        if let Some(f) = &self.file {
            let _ = f.set_permissions(fs::Permissions::from_mode(0o600));
            self.len = f.metadata().map(|m| m.len()).unwrap_or(0);
        }
    }

    fn append(&mut self, max: u64, message: &str) {
        self.writes = self.writes.wrapping_add(1);
        if self.file.is_some() && self.writes.is_multiple_of(RECHECK_EVERY) && !self.path.exists() {
            self.file = None;
        }
        if self.file.is_none() {
            self.open();
        }
        if self.len >= max {
            self.file = None;
            let _ = fs::rename(&self.path, rotated(&self.path));
            self.open();
        }
        let stamp = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ");
        let line = format!("[{stamp}] {message}\n");
        if let Some(f) = self.file.as_mut()
            && f.write_all(line.as_bytes()).is_ok()
        {
            self.len = self.len.saturating_add(line.len() as u64);
        }
    }
}

pub fn write(message: &str) {
    let path = file();
    let mut slot = LOG.lock();
    let log = match slot.as_mut() {
        Some(l) if l.path == path => l,
        _ => slot.insert(Log::new(path)),
    };
    log.append(MAX_BYTES, message);
    tracing::debug!(target: "birdsong_matrix::crypto", "{message}");
}

pub fn reset() {
    let mut slot = LOG.lock();
    *slot = None;
    let _ = fs::remove_file(file());
    let _ = fs::remove_file(rotated(&file()));
}

#[cfg(test)]
pub(crate) fn write_capped(path: &Path, max: u64, message: &str) {
    Log::new(path.to_path_buf()).append(max, message);
}

#[cfg(test)]
pub(crate) fn kept_open(path: &Path) -> impl FnMut(u64, &str) {
    let mut log = Log::new(path.to_path_buf());
    move |max, message| log.append(max, message)
}
