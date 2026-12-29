use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::model::{Account, AccountKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AuthMethod {
    Password,
    Oauth,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConfigKind {
    Imap,
    Matrix,
    Demo,
    Beeper,
    Imessage,
    Applemail,
    Telegram,
    Slack,
    Teams,
    Googlechat,
    Whatsapp,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ServerConfig {
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<i64>,
    pub user: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
}

impl ServerConfig {
    pub fn port_or(&self, default: u16) -> u16 {
        self.port.and_then(|p| u16::try_from(p).ok()).filter(|p| *p != 0).unwrap_or(default)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountConfig {
    pub id: String,
    pub kind: ConfigKind,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    pub address: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<AuthMethod>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imap: Option<ServerConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub smtp: Option<ServerConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mailbox: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backfill: Option<i64>,
    #[serde(default, rename = "oauthClientID", skip_serializing_if = "Option::is_none")]
    pub oauth_client_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub homeserver: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presents_as: Option<AccountKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_interval: Option<f64>,
    /// Personal or Work, once the user picks one. Read it with [`AccountConfig::space`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space: Option<Space>,
}

/// The part of the user's life an account belongs to. The sidebar switches between them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Space {
    Personal,
    Work,
}

impl Space {
    pub const ALL: [Space; 2] = [Space::Personal, Space::Work];

    pub fn name(self) -> &'static str {
        match self {
            Self::Personal => "Personal",
            Self::Work => "Work",
        }
    }
}

/// Mail domains that anyone can sign up to. An address anywhere else is taken as Work.
const PERSONAL_DOMAINS: [&str; 24] = [
    "gmail.com", "googlemail.com", "icloud.com", "me.com", "mac.com", "outlook.com", "hotmail.com", "hotmail.co.uk", "live.com",
    "msn.com", "yahoo.com", "yahoo.co.uk", "ymail.com", "aol.com", "proton.me", "protonmail.com", "pm.me", "fastmail.com",
    "fastmail.fm", "gmx.com", "gmx.de", "hey.com", "mail.com", "qq.com",
];

impl AccountConfig {
    pub fn auth_method(&self) -> AuthMethod {
        self.auth.unwrap_or(AuthMethod::Password)
    }

    /// The user's choice of Personal or Work, or a first guess from the kind and address.
    pub fn space(&self) -> Space {
        self.space.unwrap_or_else(|| match self.kind {
            ConfigKind::Slack | ConfigKind::Teams | ConfigKind::Googlechat => Space::Work,
            ConfigKind::Imap | ConfigKind::Demo if self.account_kind() == AccountKind::Email => {
                let domain = self.address.rsplit_once('@').map_or("", |(_, d)| d).trim().to_ascii_lowercase();
                if domain.is_empty() || PERSONAL_DOMAINS.contains(&domain.as_str()) { Space::Personal } else { Space::Work }
            }
            _ => Space::Personal,
        })
    }

    pub fn account_kind(&self) -> AccountKind {
        match self.kind {
            ConfigKind::Imap | ConfigKind::Applemail => AccountKind::Email,
            ConfigKind::Matrix
            | ConfigKind::Beeper
            | ConfigKind::Imessage
            | ConfigKind::Telegram
            | ConfigKind::Slack
            | ConfigKind::Teams
            | ConfigKind::Googlechat
            | ConfigKind::Whatsapp => AccountKind::Matrix,
            ConfigKind::Demo => self.presents_as.unwrap_or(AccountKind::Email),
        }
    }

    pub fn default_color(&self) -> String {
        self.color.clone().unwrap_or_else(|| {
            if self.account_kind() == AccountKind::Matrix { "#4DAB6D".into() } else { "#2383E2".into() }
        })
    }

    /// The display name when it looks like a person's name (see [`crate::names`]), else None.
    /// Use it for the From name of outgoing mail.
    pub fn person_name(&self) -> Option<String> {
        crate::names::display_name(self.display_name.as_deref(), &self.address)
    }

    /// The given name from [`Self::person_name`].
    pub fn first_name(&self) -> Option<String> {
        crate::names::first_name(self.display_name.as_deref(), &self.address)
    }

    pub fn can_send(&self) -> bool {
        self.kind != ConfigKind::Imap || self.smtp.is_some()
    }

    pub fn account(&self) -> Account {
        Account {
            id: self.id.clone(),
            kind: self.account_kind(),
            label: self.label.clone(),
            self_handle: self.address.clone(),
            color_hex: self.default_color(),
        }
    }

    pub fn make_id(label: &str, address: &str) -> String {
        let base = format!("{label}-{address}").to_lowercase();
        let mapped: String = base.chars().map(|c| if c.is_alphanumeric() { c } else { '-' }).collect();
        mapped.replace("--", "-")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Configuration {
    pub accounts: Vec<AccountConfig>,
}

impl Configuration {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        match fs::read(path) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let empty = Self::default();
                empty.write(path)?;
                Ok(empty)
            }
            Err(e) => Err(e.into()),
        }
    }

    pub fn write(&self, path: &Path) -> anyhow::Result<()> {
        if let Some(parent) = path.parent() {
            crate::storage::ensure_private_dir(parent)?;
        }
        crate::storage::write_private(path, &serde_json::to_vec_pretty(self)?)?;
        Ok(())
    }

    /// Copy an unreadable config to `<name>.bak-<timestamp>` (0600) next to it so
    /// the user can recover it. Returns the copy's path.
    pub fn back_up_bad_file(path: &Path, stamp: &str) -> std::io::Result<PathBuf> {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "config.json".into());
        let mut copy = path.with_file_name(format!("{name}.bak-{stamp}"));
        let mut n = 1;
        while copy.exists() {
            copy = path.with_file_name(format!("{name}.bak-{stamp}-{n}"));
            n += 1;
        }
        let bytes = fs::read(path)?;
        crate::storage::write_private(&copy, &bytes)?;
        Ok(copy)
    }
}
