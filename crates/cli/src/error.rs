use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliError(pub String);

pub type Res<T> = Result<T, CliError>;

impl CliError {
    pub fn new(s: impl Into<String>) -> Self {
        Self(s.into())
    }
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for CliError {}

pub fn fail<T>(s: impl Into<String>) -> Res<T> {
    Err(CliError(s.into()))
}

macro_rules! from_display {
    ($($t:ty),*) => {$(
        impl From<$t> for CliError {
            fn from(e: $t) -> Self { CliError(e.to_string()) }
        }
    )*};
}

from_display!(
    birdsong_core::StoreError,
    birdsong_core::OutboxError,
    std::io::Error,
    serde_json::Error,
    anyhow::Error,
    birdsong_mail::imap::ImapError,
    birdsong_mail::oauth::OAuthError
);

impl From<rusqlite::Error> for CliError {
    fn from(e: rusqlite::Error) -> Self {
        CliError(sqlite_message(&e))
    }
}

pub fn sqlite_message(e: &rusqlite::Error) -> String {
    match e {
        rusqlite::Error::SqliteFailure(_, Some(msg)) => msg.clone(),
        rusqlite::Error::SqliteFailure(code, None) => code.to_string(),
        other => other.to_string(),
    }
}
