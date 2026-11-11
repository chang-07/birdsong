use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail};
use base64::Engine as _;
use birdsong_core::secrets::{self, Purpose};
use birdsong_core::{Millis, now_millis};
use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, TimeZone, Utc};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::calendar::{Event, UNTITLED, sort_events};

pub const MICROSOFT_PUBLIC_CLIENT: &str = "9e5f94bc-e8a4-4e73-b8be-63364c29d753";
pub const FILE_NAME: &str = "calendars.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    Google,
    Microsoft,
}

impl Provider {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Google => "google",
            Self::Microsoft => "microsoft",
        }
    }

    pub fn oauth(self) -> OAuthProvider {
        match self {
            Self::Google => OAuthProvider {
                authorization_endpoint: "https://accounts.google.com/o/oauth2/v2/auth",
                token_endpoint: "https://oauth2.googleapis.com/token",
                scope: "https://www.googleapis.com/auth/calendar.readonly openid email",
                sends_scope_on_refresh: false,
            },
            Self::Microsoft => OAuthProvider {
                authorization_endpoint: "https://login.microsoftonline.com/common/oauth2/v2.0/authorize",
                token_endpoint: "https://login.microsoftonline.com/common/oauth2/v2.0/token",
                scope: "https://graph.microsoft.com/Calendars.Read https://graph.microsoft.com/User.Read offline_access openid email",
                sends_scope_on_refresh: true,
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OAuthProvider {
    pub authorization_endpoint: &'static str,
    pub token_endpoint: &'static str,
    pub scope: &'static str,
    pub sends_scope_on_refresh: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CalendarLink {
    #[serde(rename = "clientID")]
    pub client_id: String,
    pub email: String,
    pub id: String,
    pub provider: Provider,
}

impl CalendarLink {
    pub fn label(&self) -> String {
        match self.provider {
            Provider::Google => format!("Google · {}", self.email),
            Provider::Microsoft => format!("Outlook · {}", self.email),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tokens {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_at: Millis,
    pub email: Option<String>,
}

impl Tokens {
    pub fn is_expired(&self) -> bool {
        now_millis() + 60_000 >= self.expires_at
    }
}

pub fn link_id(provider: Provider, email: &str) -> String {
    let slug: String = email.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect();
    format!("{}-{slug}", provider.as_str())
}

pub fn secret_key(link_id: &str, purpose: Purpose) -> String {
    secrets::key(&format!("calendar-{link_id}"), purpose)
}

pub fn email_from_id_token(token: &str) -> Option<String> {
    let payload = token.split('.').nth(1)?;
    let data = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok()?;
    let json: Value = serde_json::from_slice(&data).ok()?;
    json.get("email")?.as_str().map(str::to_string)
}

pub fn parse_token_response(success: bool, json: &Value, now: Millis) -> anyhow::Result<Tokens> {
    let s = |k: &str| json.get(k).and_then(Value::as_str).map(str::to_string);
    if !success {
        bail!(s("error_description").or_else(|| s("error")).unwrap_or_else(|| "token request failed".into()));
    }
    let access_token = s("access_token").ok_or_else(|| anyhow!("token response contained no access token"))?;
    let lifetime = json.get("expires_in").and_then(Value::as_f64).filter(|v| v.is_finite()).unwrap_or(3600.0);
    Ok(Tokens {
        access_token,
        refresh_token: s("refresh_token"),
        expires_at: now.saturating_add((lifetime * 1000.0) as i64),
        email: s("id_token").as_deref().and_then(email_from_id_token),
    })
}

pub fn iso(ms: Millis) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms).unwrap_or_default().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

pub fn encode_calendar_id(id: &str) -> String {
    let mut out = String::with_capacity(id.len());
    for b in id.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=:".contains(&b) {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn google_events_url(calendar_id: &str, start: Millis, end: Millis) -> String {
    let base = format!("https://www.googleapis.com/calendar/v3/calendars/{}/events", encode_calendar_id(calendar_id));
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("timeMin", &iso(start))
        .append_pair("timeMax", &iso(end))
        .append_pair("singleEvents", "true")
        .append_pair("orderBy", "startTime")
        .append_pair("maxResults", "250")
        .finish();
    format!("{base}?{query}")
}

pub fn outlook_url(start: Millis, end: Millis) -> String {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("startDateTime", &iso(start))
        .append_pair("endDateTime", &iso(end))
        .append_pair("$top", "250")
        .append_pair("$select", "id,subject,start,end,isAllDay,location,isCancelled")
        .append_pair("$orderby", "start/dateTime")
        .finish();
    format!("https://graph.microsoft.com/v1.0/me/calendarView?{query}")
}

pub fn parse_google_time(field: &Value) -> Option<(Millis, bool)> {
    if let Some(dt) = field.get("dateTime").and_then(Value::as_str)
        && let Ok(d) = DateTime::parse_from_rfc3339(dt)
    {
        return Some((d.timestamp_millis(), false));
    }
    let day = field.get("date").and_then(Value::as_str)?;
    let date = NaiveDate::parse_from_str(day, "%Y-%m-%d").ok()?;
    let midnight = date.and_hms_opt(0, 0, 0)?;
    let local = Local.from_local_datetime(&midnight).earliest()?;
    Some((local.timestamp_millis(), true))
}

fn str_of<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str)
}

fn new_id() -> String {
    uuid::Uuid::new_v4().hyphenated().to_string().to_uppercase()
}

pub struct GoogleCalendar {
    pub id: String,
    pub name: String,
    pub color: String,
}

pub fn parse_google_calendars(list: &Value) -> Vec<GoogleCalendar> {
    let Some(items) = list.get("items").and_then(Value::as_array) else { return Vec::new() };
    items
        .iter()
        .filter(|c| c.get("selected").and_then(Value::as_bool).unwrap_or(true))
        .filter_map(|c| {
            Some(GoogleCalendar {
                id: str_of(c, "id")?.to_string(),
                name: str_of(c, "summaryOverride").or_else(|| str_of(c, "summary")).unwrap_or("Google").to_string(),
                color: str_of(c, "backgroundColor").unwrap_or("#4285F4").to_string(),
            })
        })
        .collect()
}

pub fn parse_google_events(cal: &GoogleCalendar, page: &Value) -> Vec<Event> {
    let Some(items) = page.get("items").and_then(Value::as_array) else { return Vec::new() };
    items
        .iter()
        .filter(|e| str_of(e, "status") != Some("cancelled"))
        .filter_map(|e| {
            let (start, all_day) = parse_google_time(e.get("start")?)?;
            let (end, _) = parse_google_time(e.get("end")?)?;
            Some(Event {
                id: format!("g-{}", str_of(e, "id").map(str::to_string).unwrap_or_else(new_id)),
                title: str_of(e, "summary").unwrap_or(UNTITLED).to_string(),
                start,
                end,
                all_day,
                calendar: cal.name.clone(),
                color_hex: cal.color.clone(),
                location: str_of(e, "location").map(str::to_string),
                notes: str_of(e, "description").map(str::to_string),
            })
        })
        .collect()
}

fn outlook_date(v: Option<&Value>) -> Option<Millis> {
    let s = v?.get("dateTime")?.as_str()?;
    let head: String = s.chars().take(19).collect();
    let dt = NaiveDateTime::parse_from_str(&head, "%Y-%m-%dT%H:%M:%S").ok()?;
    Some(dt.and_utc().timestamp_millis())
}

pub fn parse_outlook_events(page: &Value, label: &str) -> Vec<Event> {
    let Some(items) = page.get("value").and_then(Value::as_array) else { return Vec::new() };
    items
        .iter()
        .filter(|e| e.get("isCancelled").and_then(Value::as_bool) != Some(true))
        .filter_map(|e| {
            let start = outlook_date(e.get("start"))?;
            let end = outlook_date(e.get("end"))?;
            let place = e.get("location").and_then(|l| str_of(l, "displayName")).filter(|p| !p.is_empty());
            Some(Event {
                id: format!("o-{}", str_of(e, "id").map(str::to_string).unwrap_or_else(new_id)),
                title: str_of(e, "subject").unwrap_or(UNTITLED).to_string(),
                start,
                end,
                all_day: e.get("isAllDay").and_then(Value::as_bool).unwrap_or(false),
                calendar: label.to_string(),
                color_hex: "#0F6CBD".into(),
                location: place.map(str::to_string),
                notes: None,
            })
        })
        .collect()
}

pub struct CalendarLinks {
    file: PathBuf,
    tokens: Mutex<HashMap<String, Tokens>>,
    http: reqwest::Client,
}

impl CalendarLinks {
    pub fn new(directory: &Path) -> Self {
        Self { file: directory.join(FILE_NAME), tokens: Mutex::new(HashMap::new()), http: reqwest::Client::new() }
    }

    pub fn all(&self) -> Vec<CalendarLink> {
        std::fs::read(&self.file).ok().and_then(|d| serde_json::from_slice(&d).ok()).unwrap_or_default()
    }

    fn save(&self, links: &[CalendarLink]) -> anyhow::Result<()> {
        if let Some(dir) = self.file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = self.file.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(links)?)?;
        std::fs::rename(tmp, &self.file)?;
        Ok(())
    }

    pub async fn link_issued(
        &self,
        provider: Provider,
        client_id: &str,
        client_secret: Option<&str>,
        issued: Tokens,
        login_hint: Option<&str>,
    ) -> anyhow::Result<CalendarLink> {
        let Some(refresh) = issued.refresh_token.clone() else {
            bail!("the sign-in did not return a refresh token, so the calendar could not stay linked");
        };
        let mut email = issued.email.clone().or_else(|| login_hint.map(str::to_string)).unwrap_or_default();
        if email.is_empty() && provider == Provider::Microsoft {
            email = self.graph_email(&issued.access_token).await.ok().flatten().unwrap_or_else(|| "Outlook".into());
        }
        let id = link_id(provider, &email);
        secrets::set(&secret_key(&id, Purpose::OauthRefresh), &refresh)?;
        if let Some(s) = client_secret {
            secrets::set(&secret_key(&id, Purpose::OauthClientSecret), s)?;
        }
        let link = CalendarLink { id: id.clone(), provider, email, client_id: client_id.to_string() };
        let mut links: Vec<CalendarLink> = self.all().into_iter().filter(|l| l.id != id).collect();
        links.push(link.clone());
        self.save(&links)?;
        self.tokens.lock().insert(id, issued);
        Ok(link)
    }

    pub fn unlink(&self, id: &str) -> anyhow::Result<()> {
        let links: Vec<CalendarLink> = self.all().into_iter().filter(|l| l.id != id).collect();
        self.save(&links)?;
        secrets::delete(&secret_key(id, Purpose::OauthRefresh));
        secrets::delete(&secret_key(id, Purpose::OauthClientSecret));
        self.tokens.lock().remove(id);
        Ok(())
    }

    async fn refresh(&self, link: &CalendarLink, refresh_token: &str, secret: Option<&str>) -> anyhow::Result<Tokens> {
        let oauth = link.provider.oauth();
        let mut fields: Vec<(&str, &str)> =
            vec![("client_id", &link.client_id), ("refresh_token", refresh_token), ("grant_type", "refresh_token")];
        if let Some(s) = secret {
            fields.push(("client_secret", s));
        }
        if oauth.sends_scope_on_refresh {
            fields.push(("scope", oauth.scope));
        }
        let body = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(fields).finish();
        let resp = self
            .http
            .post(oauth.token_endpoint)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(body)
            .send()
            .await?;
        let ok = resp.status().is_success();
        let json: Value = resp.json().await.unwrap_or(Value::Null);
        let mut tokens = parse_token_response(ok, &json, now_millis())?;
        if tokens.refresh_token.is_none() {
            tokens.refresh_token = Some(refresh_token.to_string());
        }
        Ok(tokens)
    }

    async fn access_token(&self, link: &CalendarLink) -> anyhow::Result<String> {
        if let Some(t) = self.tokens.lock().get(&link.id).filter(|t| !t.is_expired()) {
            return Ok(t.access_token.clone());
        }
        let Some(refresh) = secrets::get(&secret_key(&link.id, Purpose::OauthRefresh)) else {
            bail!("{} is no longer signed in; link it again", link.label());
        };
        let secret = secrets::get(&secret_key(&link.id, Purpose::OauthClientSecret));
        let fresh = self.refresh(link, &refresh, secret.as_deref()).await?;
        if let Some(rotated) = fresh.refresh_token.as_deref()
            && rotated != refresh
        {
            let _ = secrets::set(&secret_key(&link.id, Purpose::OauthRefresh), rotated);
        }
        let token = fresh.access_token.clone();
        self.tokens.lock().insert(link.id.clone(), fresh);
        Ok(token)
    }

    async fn get_json(&self, url: &str, token: &str, headers: &[(&str, &str)]) -> anyhow::Result<Value> {
        let mut req = self.http.get(url).bearer_auth(token);
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let resp = req.send().await?;
        let status = resp.status();
        let json: Value = resp.json().await.unwrap_or(Value::Null);
        if status.as_u16() != 200 {
            let msg = json
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| format!("HTTP {}", status.as_u16()));
            bail!(msg);
        }
        Ok(json)
    }

    async fn graph_email(&self, token: &str) -> anyhow::Result<Option<String>> {
        let me = self.get_json("https://graph.microsoft.com/v1.0/me?$select=mail,userPrincipalName", token, &[]).await?;
        Ok(str_of(&me, "mail").or_else(|| str_of(&me, "userPrincipalName")).map(str::to_string))
    }

    async fn google(&self, token: &str, start: Millis, end: Millis) -> anyhow::Result<Vec<Event>> {
        let list = self
            .get_json("https://www.googleapis.com/calendar/v3/users/me/calendarList?minAccessRole=reader", token, &[])
            .await?;
        let mut out = Vec::new();
        for cal in parse_google_calendars(&list) {
            if let Ok(page) = self.get_json(&google_events_url(&cal.id, start, end), token, &[]).await {
                out.extend(parse_google_events(&cal, &page));
            }
        }
        Ok(out)
    }

    async fn outlook(&self, token: &str, start: Millis, end: Millis, label: &str) -> anyhow::Result<Vec<Event>> {
        let page = self.get_json(&outlook_url(start, end), token, &[("Prefer", "outlook.timezone=\"UTC\"")]).await?;
        Ok(parse_outlook_events(&page, label))
    }

    pub async fn events(&self, start: Millis, end: Millis) -> (Vec<Event>, Vec<String>) {
        let mut events = Vec::new();
        let mut errors = Vec::new();
        for link in self.all() {
            let result = async {
                let token = self.access_token(&link).await?;
                match link.provider {
                    Provider::Google => self.google(&token, start, end).await,
                    Provider::Microsoft => self.outlook(&token, start, end, &link.label()).await,
                }
            }
            .await;
            match result {
                Ok(e) => events.extend(e),
                Err(e) => errors.push(format!("{}: {e:#}", link.label())),
            }
        }
        sort_events(&mut events);
        (events, errors)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn ids_labels_and_keys() {
        assert_eq!(link_id(Provider::Google, "First.Last+cal@Example.com"), "google-firstlastcalexamplecom");
        assert_eq!(link_id(Provider::Microsoft, "Outlook"), "microsoft-outlook");
        assert_eq!(secret_key("google-x", Purpose::OauthRefresh), "calendar-google-x.oauth-refresh");
        assert_eq!(secret_key("google-x", Purpose::OauthClientSecret), "calendar-google-x.oauth-client-secret");
        let l = CalendarLink { id: "g".into(), provider: Provider::Microsoft, email: "a@b.example".into(), client_id: "c".into() };
        assert_eq!(l.label(), "Outlook · a@b.example");
        assert!(Provider::Microsoft.oauth().sends_scope_on_refresh);
        assert!(!Provider::Google.oauth().sends_scope_on_refresh);
    }

    #[test]
    fn reads_swift_calendars_json() {
        let swift = r#"[
          {
            "clientID" : "abc.apps.example",
            "email" : "fixture@example.com",
            "id" : "google-fixtureexamplecom",
            "provider" : "google"
          }
        ]"#;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("calendars.json"), swift).unwrap();
        let links = CalendarLinks::new(dir.path());
        let all = links.all();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].provider, Provider::Google);
        assert_eq!(all[0].client_id, "abc.apps.example");
        links.save(&all).unwrap();
        let written: Value = serde_json::from_slice(&std::fs::read(dir.path().join("calendars.json")).unwrap()).unwrap();
        assert_eq!(written[0]["clientID"], "abc.apps.example");
        std::fs::write(dir.path().join("calendars.json"), "garbage").unwrap();
        assert!(links.all().is_empty());
    }

    #[test]
    fn token_parsing() {
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(br#"{"email":"who@example.com"}"#);
        let id_token = format!("h.{payload}.s");
        assert_eq!(email_from_id_token(&id_token).as_deref(), Some("who@example.com"));
        assert_eq!(email_from_id_token("nodots"), None);
        assert_eq!(email_from_id_token("a.!!!.c"), None);
        let t = parse_token_response(true, &json!({"access_token": "A", "expires_in": 10, "id_token": id_token}), 1_000).unwrap();
        assert_eq!(t.expires_at, 11_000);
        assert_eq!(t.email.as_deref(), Some("who@example.com"));
        assert!(t.refresh_token.is_none());
        let t = parse_token_response(true, &json!({"access_token": "A"}), 0).unwrap();
        assert_eq!(t.expires_at, 3_600_000);
        let e = parse_token_response(false, &json!({"error": "invalid_grant", "error_description": "expired"}), 0).unwrap_err();
        assert_eq!(e.to_string(), "expired");
        let e = parse_token_response(false, &Value::Null, 0).unwrap_err();
        assert_eq!(e.to_string(), "token request failed");
        assert!(parse_token_response(true, &json!({}), 0).is_err());
    }

    #[test]
    fn urls() {
        assert_eq!(iso(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso(1_700_000_000_123), "2023-11-14T22:13:20Z");
        assert_eq!(encode_calendar_id("me@example.com"), "me%40example.com");
        assert_eq!(encode_calendar_id("a#b/c d"), "a%23b%2Fc%20d");
        let u = google_events_url("primary", 0, 1000);
        assert!(u.starts_with("https://www.googleapis.com/calendar/v3/calendars/primary/events?timeMin=1970-01-01T00%3A00%3A00Z"));
        assert!(u.ends_with("&singleEvents=true&orderBy=startTime&maxResults=250"));
        assert!(outlook_url(0, 0).contains("%24select=id%2Csubject%2Cstart%2Cend%2CisAllDay%2Clocation%2CisCancelled"));
    }

    #[test]
    fn google_parsing() {
        let cals = parse_google_calendars(&json!({"items": [
            {"id": "primary", "summary": "Work", "backgroundColor": "#123456"},
            {"id": "hidden", "selected": false},
            {"id": "x", "summary": "S", "summaryOverride": "Override"},
            {"summary": "no id"}
        ]}));
        assert_eq!(cals.len(), 2);
        assert_eq!(cals[1].name, "Override");
        assert_eq!(cals[1].color, "#4285F4");
        let events = parse_google_events(&cals[0], &json!({"items": [
            {"id": "e1", "summary": "Standup", "start": {"dateTime": "2026-11-10T10:00:00-05:00"}, "end": {"dateTime": "2026-11-10T10:15:00-05:00"}, "location": "Room"},
            {"id": "e2", "start": {"date": "2026-11-11"}, "end": {"date": "2026-11-12"}},
            {"id": "e3", "status": "cancelled", "start": {"date": "2026-11-11"}, "end": {"date": "2026-11-12"}},
            {"id": "e4", "start": {"date": "not a date"}, "end": {"date": "2026-11-12"}},
            {"id": "e5", "start": 5}
        ]}));
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].id, "g-e1");
        assert_eq!(events[0].start, 1_794_322_800_000);
        assert_eq!(events[0].end - events[0].start, 15 * 60_000);
        assert!(!events[0].all_day);
        assert_eq!(events[0].calendar, "Work");
        assert_eq!(events[0].color_hex, "#123456");
        assert_eq!(events[1].title, "(untitled)");
        assert!(events[1].all_day);
        assert!(parse_google_events(&cals[0], &json!({})).is_empty());
    }

    #[test]
    fn outlook_parsing() {
        let events = parse_outlook_events(
            &json!({"value": [
                {"id": "o1", "subject": "Review", "start": {"dateTime": "2026-11-10T15:00:00.0000000"}, "end": {"dateTime": "2026-11-10T16:00:00.0000000"}, "location": {"displayName": ""}},
                {"id": "o2", "isCancelled": true, "start": {"dateTime": "2026-11-10T15:00:00"}, "end": {"dateTime": "2026-11-10T16:00:00"}},
                {"id": "o3", "isAllDay": true, "start": {"dateTime": "2026-11-11T00:00:00"}, "end": {"dateTime": "2026-11-12T00:00:00"}, "location": {"displayName": "HQ"}},
                {"id": "o4", "start": {"dateTime": "bad"}, "end": {"dateTime": "2026-11-12T00:00:00"}}
            ]}),
            "Outlook · a@b.example",
        );
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].id, "o-o1");
        assert_eq!(events[0].start, 1_794_322_800_000);
        assert_eq!(events[0].location, None);
        assert_eq!(events[0].color_hex, "#0F6CBD");
        assert!(events[1].all_day);
        assert_eq!(events[1].location.as_deref(), Some("HQ"));
        assert_eq!(events[1].calendar, "Outlook · a@b.example");
    }
}
