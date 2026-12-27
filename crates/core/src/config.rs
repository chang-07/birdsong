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
}

impl AccountConfig {
    pub fn auth_method(&self) -> AuthMethod {
        self.auth.unwrap_or(AuthMethod::Password)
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
    /// iPhone sync. Missing or unreadable means off, so a bad value never stops the
    /// accounts from loading.
    #[serde(default, skip_serializing_if = "SyncConfig::is_default", deserialize_with = "lenient_sync")]
    pub sync: SyncConfig,
}

/// How the Mac reaches paired phones.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum SyncMode {
    /// Through the Birdsong relay (or one the user runs). Frames are end-to-end encrypted.
    #[default]
    OnServer,
    /// Direct connections between the devices.
    PeerToPeer,
}

impl SyncMode {
    pub const ALL: [SyncMode; 2] = [SyncMode::OnServer, SyncMode::PeerToPeer];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::OnServer => "on-server",
            Self::PeerToPeer => "peer-to-peer",
        }
    }

    /// Reads a saved value. Unknown values mean On-server sync.
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "peer-to-peer" | "p2p" | "peer_to_peer" | "direct" => Self::PeerToPeer,
            _ => Self::OnServer,
        }
    }
}

impl Serialize for SyncMode {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for SyncMode {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Ok(Self::parse(&s))
    }
}

/// The `sync` key of config.json.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SyncConfig {
    /// iPhone sync is on. Off by default.
    pub enabled: bool,
    pub mode: SyncMode,
    /// The relay for On-server sync. `None` means the Birdsong relay.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relay_url: Option<String>,
    /// Peer-to-peer: use only direct connections, with no public relay and no DNS
    /// discovery. Off by default.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub direct_only: bool,
}

impl SyncConfig {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// The relay to use: `relay_url` when it is a `wss://` or `ws://` URL, else `default`.
    pub fn relay_url_or<'a>(&'a self, default: &'a str) -> &'a str {
        match self.relay_url.as_deref().map(str::trim) {
            Some(u) if (u.starts_with("wss://") || u.starts_with("ws://")) && u.len() > "wss://".len() => u,
            _ => default,
        }
    }
}

fn lenient_sync<'de, D: serde::Deserializer<'de>>(d: D) -> Result<SyncConfig, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    Ok(serde_json::from_value(value).unwrap_or_else(|e| {
        tracing::warn!("ignoring the sync settings in config.json: {e}");
        SyncConfig::default()
    }))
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
