//! The Telegram app keys (`api_id` and `api_hash` from my.telegram.org).
//!
//! Telegram's client API only accepts registered apps. Like the Google OAuth
//! client, the user registers once and pastes the keys; they live in the
//! secrets folder (mode 0600), never in config.json, and every Telegram account
//! added later reuses them.

use serde::{Deserialize, Serialize};

const SECRET_KEY: &str = "telegram-app";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppKeys {
    pub api_id: i32,
    pub api_hash: String,
}

impl AppKeys {
    /// Check pasted values. The api_id is a positive number and the api_hash
    /// is 32 hex characters.
    pub fn parse(api_id: &str, api_hash: &str) -> Result<Self, String> {
        let api_id = api_id.trim().parse::<i32>().ok().filter(|id| *id > 0).ok_or("The api_id is a number, such as 1234567.")?;
        let api_hash = api_hash.trim().to_lowercase();
        if api_hash.len() != 32 || !api_hash.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err("The api_hash has 32 letters and digits (0-9, a-f).".into());
        }
        Ok(Self { api_id, api_hash })
    }

    pub fn from_json(s: &str) -> Option<Self> {
        serde_json::from_str::<Self>(s).ok().and_then(|k| Self::parse(&k.api_id.to_string(), &k.api_hash).ok())
    }

    pub fn load() -> Option<Self> {
        birdsong_core::secrets::get(SECRET_KEY).as_deref().and_then(Self::from_json)
    }

    pub fn save(&self) -> anyhow::Result<()> {
        birdsong_core::secrets::set(SECRET_KEY, &serde_json::to_string(self)?)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn parses_pasted_keys() {
        let k = AppKeys::parse(" 1234567 ", " 0123456789ABCDEF0123456789abcdef ").unwrap();
        assert_eq!(k.api_id, 1_234_567);
        assert_eq!(k.api_hash, "0123456789abcdef0123456789abcdef");
        assert!(AppKeys::parse("abc", "0123456789abcdef0123456789abcdef").is_err());
        assert!(AppKeys::parse("0", "0123456789abcdef0123456789abcdef").is_err());
        assert!(AppKeys::parse("1", "short").is_err());
        assert!(AppKeys::parse("1", "z123456789abcdef0123456789abcdef").is_err());
    }

    #[test]
    fn round_trips_json() {
        let k = AppKeys::parse("42", "0123456789abcdef0123456789abcdef").unwrap();
        assert_eq!(AppKeys::from_json(&serde_json::to_string(&k).unwrap()), Some(k));
        assert_eq!(AppKeys::from_json("{}"), None);
    }
}
