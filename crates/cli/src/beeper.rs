use std::time::Duration;

use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::error::{CliError, Res};
use crate::http;

pub const DEFAULT_URL: &str = "http://localhost:23373";
const DECODE_ERROR: &str = "The data couldn’t be read because it isn’t in the correct format.";

#[derive(Debug, Clone, Deserialize)]
pub struct BeeperList<T> {
    pub items: Vec<T>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BeeperUser {
    pub id: Option<String>,
    pub username: Option<String>,
    pub full_name: Option<String>,
    pub is_self: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct BeeperAccount {
    #[serde(rename = "accountID")]
    pub account_id: String,
    pub network: Option<String>,
    pub user: Option<BeeperUser>,
    pub status: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BeeperChat {
    pub id: String,
    pub network: Option<String>,
    pub title: Option<String>,
    pub last_activity: Option<String>,
    pub unread_count: Option<i64>,
    pub participants: Option<BeeperList<BeeperUser>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BeeperAttachment {
    #[serde(rename = "type")]
    pub kind: Option<String>,
    pub file_name: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BeeperMessage {
    pub id: String,
    pub sender_name: Option<String>,
    pub timestamp: Option<String>,
    pub text: Option<String>,
    pub is_sender: Option<bool>,
    pub attachments: Option<Vec<BeeperAttachment>>,
}

#[derive(Debug, Clone)]
pub struct BeeperClient {
    base: String,
    token: String,
}

pub fn security_token(service: &str, account: &str) -> Option<String> {
    let out = std::process::Command::new("/usr/bin/security")
        .args(["find-generic-password", "-s", service, "-a", account, "-w"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if s.is_empty() { None } else { Some(s) }
}

impl BeeperClient {
    pub fn new(base: impl Into<String>, token: impl Into<String>) -> Self {
        Self { base: base.into().trim_end_matches('/').to_string(), token: token.into() }
    }

    pub fn from_env() -> Res<Self> {
        let env = std::env::var("BEEPER_TOKEN").ok().filter(|t| !t.is_empty());
        let token = env
            .or_else(|| security_token("beeper-desktop-api", "beeper"))
            .ok_or_else(|| CliError::new("no Beeper token (set BEEPER_TOKEN or add it to the keychain)"))?;
        let base = std::env::var("BIRDSONG_BEEPER_URL").ok().filter(|u| !u.is_empty()).unwrap_or_else(|| DEFAULT_URL.into());
        Ok(Self::new(base, token))
    }

    fn get<T: DeserializeOwned>(&self, path: &str, query: &[(&str, String)]) -> Res<T> {
        let mut url = format!("{}{}", self.base, path);
        if !query.is_empty() {
            let q: Vec<String> = query.iter().map(|(k, v)| format!("{}={}", http::query_encode(k), http::query_encode(v))).collect();
            url.push('?');
            url.push_str(&q.join("&"));
        }
        let auth = format!("Bearer {}", self.token);
        let resp = http::request("GET", &url, &[("Authorization", &auth)], None, Duration::from_secs(60))?;
        if !(200..300).contains(&resp.status) {
            let detail: String = String::from_utf8_lossy(&resp.body).chars().take(200).collect();
            return Err(CliError(format!("Beeper API {}: {detail}", resp.status)));
        }
        serde_json::from_slice(&resp.body).map_err(|_| CliError::new(DECODE_ERROR))
    }

    pub fn accounts(&self) -> Res<Vec<BeeperAccount>> {
        self.get("/v1/accounts", &[])
    }

    pub fn chats(&self, limit: i64) -> Res<BeeperList<BeeperChat>> {
        self.get("/v1/chats", &[("limit", limit.to_string())])
    }

    pub fn chat(&self, id: &str) -> Res<BeeperChat> {
        self.get(&format!("/v1/chats/{id}"), &[])
    }

    pub fn messages(&self, chat_id: &str) -> Res<BeeperList<BeeperMessage>> {
        self.get(&format!("/v1/chats/{chat_id}/messages"), &[])
    }
}
