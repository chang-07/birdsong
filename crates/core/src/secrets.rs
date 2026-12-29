use std::fs;
use std::path::PathBuf;

use crate::{paths, storage};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    Imap,
    Smtp,
    Matrix,
    MatrixToken,
    OauthRefresh,
    OauthClientSecret,
    BackupKey,
    /// A chat platform's saved session (Telegram's auth key and state).
    ChatSession,
    /// A chat platform's user token (Slack `xoxp-`).
    ChatToken,
    /// A chat platform's app-level token (Slack `xapp-`, for Socket Mode).
    ChatAppToken,
}

impl Purpose {
    pub const ALL: [Purpose; 10] = [
        Self::Imap,
        Self::Smtp,
        Self::Matrix,
        Self::MatrixToken,
        Self::OauthRefresh,
        Self::OauthClientSecret,
        Self::BackupKey,
        Self::ChatSession,
        Self::ChatToken,
        Self::ChatAppToken,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Imap => "imap",
            Self::Smtp => "smtp",
            Self::Matrix => "matrix",
            Self::MatrixToken => "matrix-token",
            Self::OauthRefresh => "oauth-refresh",
            Self::OauthClientSecret => "oauth-client-secret",
            Self::BackupKey => "backup-key",
            Self::ChatSession => "chat-session",
            Self::ChatToken => "chat-token",
            Self::ChatAppToken => "chat-app-token",
        }
    }
}

pub fn key(account_id: &str, purpose: Purpose) -> String {
    format!("{account_id}.{}", purpose.as_str())
}

fn dir() -> PathBuf {
    let d = paths::support_dir().join("secrets");
    let _ = storage::ensure_private_dir(&d);
    d
}

fn file(key: &str) -> PathBuf {
    dir().join(key.replace('/', "_"))
}

/// Where the secret `key` lives (in the 0600 `secrets` folder, which this creates).
/// For state that a crate saves itself, such as the sync hub's keys.
pub fn path(key: &str) -> PathBuf {
    file(key)
}

pub fn get(key: &str) -> Option<String> {
    let s = fs::read_to_string(file(key)).ok()?;
    if s.is_empty() { None } else { Some(s) }
}

pub fn get_for(account_id: &str, purpose: Purpose) -> Option<String> {
    get(&key(account_id, purpose))
}

/// Atomically replace the secret. The temp file is 0600 from creation and is
/// removed if the write or the rename fails.
pub fn set(key: &str, value: &str) -> std::io::Result<()> {
    storage::write_private(&file(key), value.as_bytes())
}

pub fn delete(key: &str) {
    let _ = fs::remove_file(file(key));
}

pub fn delete_all(account_id: &str) {
    delete_all_in(&paths::support_dir(), account_id);
}

/// `delete_all` against an explicit support directory (creates nothing).
pub fn delete_all_in(support: &std::path::Path, account_id: &str) {
    let dir = support.join("secrets");
    for p in Purpose::ALL {
        let _ = fs::remove_file(dir.join(key(account_id, p).replace('/', "_")));
    }
}
