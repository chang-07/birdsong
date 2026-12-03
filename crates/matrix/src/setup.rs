use std::time::Duration;

use birdsong_core::secrets::{self, Purpose};
use serde_json::{Value, json};
use url::Url;

use crate::transport::{build_url, read_limited};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Login {
    pub access_token: String,
    pub device_id: Option<String>,
}

pub fn login_body(user_id: &str, password: &str, device_id: Option<&str>) -> Value {
    let mut body = json!({
        "type": "m.login.password",
        "identifier": { "type": "m.id.user", "user": user_id },
        "password": password,
        "initial_device_display_name": "Birdsong",
    });
    if let (Some(d), Some(o)) = (device_id, body.as_object_mut()) {
        o.insert("device_id".into(), json!(d));
    }
    body
}

fn parse_base(homeserver: &str) -> Result<Url, String> {
    Url::parse(homeserver)
        .ok()
        .filter(|u| matches!(u.scheme(), "http" | "https") && !u.cannot_be_a_base())
        .ok_or_else(|| format!("{homeserver} is not a valid homeserver URL"))
}

pub async fn login(homeserver: &str, user_id: &str, password: &str) -> Result<Login, String> {
    let base = parse_base(homeserver)?;
    let url = build_url(&base, "/_matrix/client/v3/login", &[]).ok_or("could not build the login URL")?;
    let client = crate::transport::client(Duration::from_secs(20));
    let resp = client.post(url).json(&login_body(user_id, password, None)).send().await.map_err(|e| e.to_string())?;
    let status = resp.status().as_u16();
    let data = read_limited(resp, 1024 * 1024).await.map_err(|e| e.to_string())?;
    let json: Value = serde_json::from_slice(&data).unwrap_or(Value::Null);
    if !(200..300).contains(&status) {
        return Err(json.get("error").and_then(Value::as_str).map_or_else(|| format!("sign-in failed (HTTP {status})"), str::to_string));
    }
    let token = json.get("access_token").and_then(Value::as_str).ok_or("the homeserver returned no access token")?;
    Ok(Login {
        access_token: token.to_string(),
        device_id: json.get("device_id").and_then(Value::as_str).map(str::to_string),
    })
}

pub fn save_login(account_id: &str, login: &Login, password: &str) -> std::io::Result<()> {
    secrets::set(&secrets::key(account_id, Purpose::MatrixToken), &login.access_token)?;
    secrets::set(&secrets::key(account_id, Purpose::Matrix), password)?;
    if let Some(d) = &login.device_id {
        let file = crate::matrix::crypto_dir(account_id).join(crate::matrix::keys::DEVICE_ID_FILE);
        crate::matrix::write_private(&file, d.as_bytes())?;
    }
    Ok(())
}

pub fn server_name(user_id: &str) -> Option<&str> {
    user_id.split_once(':').map(|(_, d)| d).filter(|d| !d.is_empty())
}

pub async fn discover_homeserver(user_id: &str) -> Option<String> {
    discover_with(user_id, "https").await
}

pub(crate) async fn discover_with(user_id: &str, scheme: &str) -> Option<String> {
    let domain = server_name(user_id)?;
    let fallback = Url::parse(&format!("{scheme}://{domain}")).ok().map(|u| u.as_str().trim_end_matches('/').to_string());
    let Ok(well_known) = Url::parse(&format!("{scheme}://{domain}/.well-known/matrix/client")) else { return fallback };
    let client = crate::transport::client(Duration::from_secs(8));
    if let Ok(resp) = client.get(well_known).send().await
        && resp.status().is_success()
        && let Ok(data) = read_limited(resp, 256 * 1024).await
        && let Ok(json) = serde_json::from_slice::<Value>(&data)
        && let Some(base) = json.get("m.homeserver").and_then(|h| h.get("base_url")).and_then(Value::as_str)
        && let Ok(url) = parse_base(base.strip_suffix('/').unwrap_or(base))
    {
        return Some(url.as_str().trim_end_matches('/').to_string());
    }
    fallback
}

pub async fn probe_homeserver(homeserver: &str) -> bool {
    let Ok(base) = parse_base(homeserver) else { return false };
    let Some(url) = build_url(&base, "/_matrix/client/versions", &[]) else { return false };
    let client = crate::transport::client(Duration::from_secs(10));
    client.get(url).send().await.is_ok_and(|r| r.status().is_success())
}
