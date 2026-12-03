use std::fs;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::PathBuf;

use crate::paths;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    Imap,
    Smtp,
    Matrix,
    MatrixToken,
    OauthRefresh,
    OauthClientSecret,
    BackupKey,
}

impl Purpose {
    pub const ALL: [Purpose; 7] = [
        Self::Imap,
        Self::Smtp,
        Self::Matrix,
        Self::MatrixToken,
        Self::OauthRefresh,
        Self::OauthClientSecret,
        Self::BackupKey,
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
        }
    }
}

pub fn key(account_id: &str, purpose: Purpose) -> String {
    format!("{account_id}.{}", purpose.as_str())
}

fn dir() -> PathBuf {
    let d = paths::support_dir().join("secrets");
    let _ = fs::create_dir_all(&d);
    let _ = fs::set_permissions(&d, fs::Permissions::from_mode(0o700));
    d
}

fn file(key: &str) -> PathBuf {
    dir().join(key.replace('/', "_"))
}

pub fn get(key: &str) -> Option<String> {
    let s = fs::read_to_string(file(key)).ok()?;
    if s.is_empty() { None } else { Some(s) }
}

pub fn get_for(account_id: &str, purpose: Purpose) -> Option<String> {
    get(&key(account_id, purpose))
}

pub fn set(key: &str, value: &str) -> std::io::Result<()> {
    let path = file(key);
    let tmp = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4().simple()));
    {
        let mut f = fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
        f.write_all(value.as_bytes())?;
        f.sync_all()?;
    }
    fs::rename(tmp, path)
}

pub fn delete(key: &str) {
    let _ = fs::remove_file(file(key));
}

pub fn delete_all(account_id: &str) {
    for p in Purpose::ALL {
        delete(&key(account_id, p));
    }
}
