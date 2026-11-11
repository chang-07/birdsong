use std::fs;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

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
            ConfigKind::Matrix | ConfigKind::Beeper | ConfigKind::Imessage => AccountKind::Matrix,
            ConfigKind::Demo => self.presents_as.unwrap_or(AccountKind::Email),
        }
    }

    pub fn default_color(&self) -> String {
        self.color.clone().unwrap_or_else(|| {
            if self.account_kind() == AccountKind::Matrix { "#4DAB6D".into() } else { "#2383E2".into() }
        })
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
            fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("json.tmp");
        {
            let mut f = fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
            f.write_all(&serde_json::to_vec_pretty(self)?)?;
            f.sync_all()?;
        }
        fs::rename(tmp, path)?;
        Ok(())
    }
}
