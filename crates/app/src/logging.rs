//! Logs go to stderr and to `~/Library/Logs/Birdsong/birdsong.log`, so a launch from
//! Finder (where stderr goes nowhere) still leaves a record. The file is rotated at
//! about 5 MB and one older file is kept (`birdsong.1.log`). A panic hook writes the
//! panic message, its location and a backtrace to the same file.
//!
//! Default level: `warn` for Birdsong's own crates, `error` for everything else.
//! `RUST_LOG` overrides it. Never log message bodies, addresses or tokens here.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use gpui_kit::actions;
use parking_lot::Mutex;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

actions!(birdsong_logs, [RevealLogs]);

/// Rotate once the file passes this size.
const MAX_BYTES: u64 = 5 * 1024 * 1024;
const FILE_NAME: &str = "birdsong.log";
const OLD_FILE_NAME: &str = "birdsong.1.log";

pub const DEFAULT_FILTER: &str = "error,birdsong=warn,birdsong_app=warn,birdsong_core=warn,birdsong_mail=warn,birdsong_local=warn,birdsong_matrix=warn,birdsong_chats=warn,birdsong_cli=warn";

/// `~/Library/Logs/Birdsong`.
pub fn dir() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join("Library/Logs/Birdsong"))
}

pub fn file() -> Option<PathBuf> {
    dir().map(|d| d.join(FILE_NAME))
}

/// The filter to use: `RUST_LOG` when it is set and valid, otherwise [`DEFAULT_FILTER`].
fn filter() -> EnvFilter {
    match std::env::var("RUST_LOG") {
        Ok(v) if !v.trim().is_empty() => EnvFilter::try_new(&v).unwrap_or_else(|_| EnvFilter::new(DEFAULT_FILTER)),
        _ => EnvFilter::new(DEFAULT_FILTER),
    }
}

/// Starts logging. Call once, first thing in `main`.
pub fn init() {
    let file_layer = file().and_then(|path| RotatingFile::open(path).ok()).map(|f| {
        tracing_subscriber::fmt::layer().with_ansi(false).with_writer(f)
    });
    let _ = tracing_subscriber::registry()
        .with(filter())
        .with(tracing_subscriber::fmt::layer().with_writer(io::stderr))
        .with(file_layer)
        .try_init();
    install_panic_hook();
}

/// Writes each panic to the log file, then runs the default hook (which prints to stderr).
fn install_panic_hook() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if let Some(path) = file() {
            let thread = std::thread::current();
            let name = thread.name().unwrap_or("<unnamed>");
            let message = info
                .payload()
                .downcast_ref::<&str>()
                .map(|s| (*s).to_string())
                .or_else(|| info.payload().downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "<non-string panic payload>".into());
            let location = info.location().map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column())).unwrap_or_else(|| "<unknown>".into());
            let backtrace = std::backtrace::Backtrace::force_capture();
            let record = format!(
                "{} PANIC in thread '{name}' at {location}: {}\n{backtrace}\n",
                chrono::Local::now().format("%Y-%m-%dT%H:%M:%S%.3f%:z"),
                truncate(&message, 2000),
            );
            // A separate handle, so a panic inside the log writer cannot deadlock here.
            if let Ok(mut f) = open_append(&path) {
                let _ = f.write_all(record.as_bytes());
            }
        }
        default(info);
    }));
}

fn truncate(s: &str, max: usize) -> &str {
    match s.char_indices().nth(max) {
        Some((i, _)) => s.get(..i).unwrap_or(s),
        None => s,
    }
}

fn open_append(path: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
}

/// Shows the log file (or its folder) in Finder.
pub fn reveal() {
    let Some(dir) = dir() else { return };
    let _ = std::fs::create_dir_all(&dir);
    let target = file().filter(|f| f.exists()).unwrap_or(dir);
    let _ = std::process::Command::new("open").arg("-R").arg(target).spawn();
}

struct Inner {
    path: PathBuf,
    file: File,
    written: u64,
}

/// An append-only log file that moves itself to `birdsong.1.log` past [`MAX_BYTES`].
pub struct RotatingFile {
    inner: Mutex<Inner>,
    max: u64,
}

impl RotatingFile {
    pub fn open(path: PathBuf) -> io::Result<Self> {
        Self::with_limit(path, MAX_BYTES)
    }

    fn with_limit(path: PathBuf, max: u64) -> io::Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let file = open_append(&path)?;
        let written = file.metadata().map(|m| m.len()).unwrap_or(0);
        let rf = RotatingFile { inner: Mutex::new(Inner { path, file, written }), max };
        {
            let mut inner = rf.inner.lock();
            if inner.written >= max {
                rotate(&mut inner)?;
            }
        }
        Ok(rf)
    }
}

fn old_path(path: &Path) -> PathBuf {
    path.with_file_name(OLD_FILE_NAME)
}

fn rotate(inner: &mut Inner) -> io::Result<()> {
    let _ = inner.file.flush();
    let old = old_path(&inner.path);
    let _ = std::fs::remove_file(&old);
    std::fs::rename(&inner.path, &old)?;
    inner.file = open_append(&inner.path)?;
    inner.written = 0;
    Ok(())
}

pub struct Handle<'a>(&'a RotatingFile);

impl Write for Handle<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut inner = self.0.inner.lock();
        if inner.written > 0 && inner.written + buf.len() as u64 > self.0.max {
            // If rotation fails, keep writing to the current file.
            let _ = rotate(&mut inner);
        }
        let n = inner.file.write(buf)?;
        inner.written += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.inner.lock().file.flush()
    }
}

impl<'a> MakeWriter<'a> for RotatingFile {
    type Writer = Handle<'a>;

    fn make_writer(&'a self) -> Self::Writer {
        Handle(self)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]
    use ::core::prelude::v1::test;

    use super::*;

    #[test]
    fn rotates_past_the_limit_and_keeps_one_old_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        let rf = RotatingFile::with_limit(path.clone(), 100).unwrap();
        for _ in 0..5 {
            rf.make_writer().write_all(&[b'a'; 40]).unwrap();
        }
        let current = std::fs::metadata(&path).unwrap().len();
        let old = std::fs::metadata(dir.path().join(OLD_FILE_NAME)).unwrap().len();
        assert!(current <= 100, "current file is {current} bytes");
        assert!(old <= 100 && old > 0);
        let names: Vec<_> = std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names.len(), 2);
    }

    #[test]
    fn an_oversized_file_is_rotated_on_open() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        std::fs::write(&path, [b'x'; 200]).unwrap();
        let _rf = RotatingFile::with_limit(path.clone(), 100).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 0);
        assert_eq!(std::fs::metadata(dir.path().join(OLD_FILE_NAME)).unwrap().len(), 200);
    }

    #[test]
    fn default_filter_parses() {
        assert!(EnvFilter::try_new(DEFAULT_FILTER).is_ok());
    }

    #[test]
    fn truncate_respects_char_boundaries() {
        assert_eq!(truncate("héllo", 2), "hé");
        assert_eq!(truncate("hi", 10), "hi");
    }
}
