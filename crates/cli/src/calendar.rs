use std::path::Path;
use std::time::Duration;

use chrono::{DateTime, NaiveDate, NaiveDateTime, TimeZone, Utc};
use serde::Deserialize;
use serde_json::Value;

use crate::error::{CliError, Res};
use crate::http;
use crate::oauth::{self, GOOGLE_CALENDAR, MICROSOFT_CALENDAR};

#[derive(Debug, Clone)]
pub struct CalendarEvent {
    pub title: String,
    pub start: i64,
    pub end: i64,
    pub all_day: bool,
    pub calendar: String,
    pub location: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CalendarLink {
    pub id: String,
    pub provider: String,
    pub email: String,
    #[serde(rename = "clientID")]
    pub client_id: String,
}

impl CalendarLink {
    pub fn label(&self) -> String {
        if self.provider == "google" { format!("Google · {}", self.email) } else { format!("Outlook · {}", self.email) }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Granted,
    Denied,
    NotDetermined,
}

pub fn links(dir: &Path) -> Vec<CalendarLink> {
    std::fs::read(dir.join("calendars.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<Vec<CalendarLink>>(&b).ok())
        .unwrap_or_default()
        .into_iter()
        .filter(|l| l.provider == "google" || l.provider == "microsoft")
        .collect()
}

fn eventkit_disabled() -> bool {
    std::env::var("BIRDSONG_NO_EVENTKIT").is_ok_and(|v| v == "1")
}

fn jxa(script: &str, args: &[String]) -> Option<String> {
    let out = std::process::Command::new("/usr/bin/osascript")
        .arg("-l")
        .arg("JavaScript")
        .arg("-e")
        .arg(script)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

pub fn access() -> Access {
    if eventkit_disabled() {
        return Access::Denied;
    }
    let status = jxa(
        "ObjC.import('EventKit'); function run() { return String($.EKEventStore.authorizationStatusForEntityType($.EKEntityTypeEvent)); }",
        &[],
    );
    match status.as_deref() {
        Some("3") => Access::Granted,
        Some("0") => Access::NotDetermined,
        _ => Access::Denied,
    }
}

const EVENTS_SCRIPT: &str = r#"ObjC.import('EventKit');
function run(argv) {
  const store = $.EKEventStore.alloc.init;
  const start = $.NSDate.dateWithTimeIntervalSince1970(Number(argv[0]));
  const end = $.NSDate.dateWithTimeIntervalSince1970(Number(argv[1]));
  const found = store.eventsMatchingPredicate(store.predicateForEventsWithStartDateEndDateCalendars(start, end, $()));
  const out = [];
  const s = (v) => { const x = ObjC.unwrap(v); return typeof x === 'string' ? x : null; };
  for (let i = 0; i < found.count; i++) {
    const e = found.objectAtIndex(i);
    out.push({ title: s(e.title), start: e.startDate.timeIntervalSince1970, end: e.endDate.timeIntervalSince1970,
      allDay: !!e.allDay, calendar: s(e.calendar.title) || '', location: s(e.location) });
  }
  return JSON.stringify(out);
}"#;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct JxaEvent {
    title: Option<String>,
    start: f64,
    end: f64,
    all_day: bool,
    calendar: String,
    location: Option<String>,
}

pub fn local_events(start: i64, end: i64) -> Vec<CalendarEvent> {
    if access() != Access::Granted {
        return vec![];
    }
    let args = [(start / 1000).to_string(), (end / 1000).to_string()];
    let Some(json) = jxa(EVENTS_SCRIPT, &args) else { return vec![] };
    let mut out: Vec<CalendarEvent> = serde_json::from_str::<Vec<JxaEvent>>(&json)
        .unwrap_or_default()
        .into_iter()
        .map(|e| CalendarEvent {
            title: e.title.unwrap_or_else(|| "(untitled)".into()),
            start: (e.start * 1000.0) as i64,
            end: (e.end * 1000.0) as i64,
            all_day: e.all_day,
            calendar: e.calendar,
            location: e.location,
        })
        .collect();
    out.sort_by_key(|e| e.start);
    out
}

fn iso(ms: i64) -> String {
    Utc.timestamp_millis_opt(ms).single().map(|d| d.format("%Y-%m-%dT%H:%M:%SZ").to_string()).unwrap_or_default()
}

fn get_json(url: &str, token: &str, extra: &[(&str, &str)]) -> Res<Value> {
    let auth = format!("Bearer {token}");
    let mut headers = vec![("Authorization", auth.as_str())];
    headers.extend_from_slice(extra);
    let resp = http::request("GET", url, &headers, None, Duration::from_secs(60))?;
    let json: Value = serde_json::from_slice(&resp.body).unwrap_or(Value::Null);
    if resp.status != 200 {
        let msg = json
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format!("HTTP {}", resp.status));
        return Err(CliError(msg));
    }
    Ok(json)
}

fn access_token(link: &CalendarLink) -> Res<String> {
    let key = |p: &str| format!("calendar-{}.{p}", link.id);
    let refresh = oauth::secret(&key("oauth-refresh"))
        .ok_or_else(|| CliError(format!("{} is no longer signed in; link it again", link.label())))?;
    let secret = oauth::secret(&key("oauth-client-secret"));
    let provider = if link.provider == "google" { &GOOGLE_CALENDAR } else { &MICROSOFT_CALENDAR };
    let fresh = oauth::refresh(provider, &link.client_id, secret.as_deref(), &refresh)?;
    if let Some(rotated) = fresh.refresh_token.as_ref().filter(|r| **r != refresh) {
        let _ = birdsong_core::secrets::set(&key("oauth-refresh"), rotated);
    }
    Ok(fresh.access_token)
}

fn path_escape(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=:".contains(&b) {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn parse_google(field: &Value) -> Option<(i64, bool)> {
    if let Some(dt) = field.get("dateTime").and_then(Value::as_str)
        && let Ok(d) = DateTime::parse_from_rfc3339(dt) {
            return Some((d.timestamp_millis(), false));
        }
    let day = field.get("date").and_then(Value::as_str)?;
    let d = NaiveDate::parse_from_str(day, "%Y-%m-%d").ok()?;
    crate::tz::midnight(d).map(|ms| (ms, true))
}

fn google(token: &str, start: i64, end: i64) -> Res<Vec<CalendarEvent>> {
    let list = get_json("https://www.googleapis.com/calendar/v3/users/me/calendarList?minAccessRole=reader", token, &[])?;
    let mut out = vec![];
    for cal in list.get("items").and_then(Value::as_array).cloned().unwrap_or_default() {
        if !cal.get("selected").and_then(Value::as_bool).unwrap_or(true) {
            continue;
        }
        let Some(id) = cal.get("id").and_then(Value::as_str) else { continue };
        let name = cal
            .get("summaryOverride")
            .and_then(Value::as_str)
            .or_else(|| cal.get("summary").and_then(Value::as_str))
            .unwrap_or("Google")
            .to_string();
        let url = format!(
            "https://www.googleapis.com/calendar/v3/calendars/{}/events?timeMin={}&timeMax={}&singleEvents=true&orderBy=startTime&maxResults=250",
            path_escape(id),
            http::query_encode(&iso(start)),
            http::query_encode(&iso(end))
        );
        let Ok(page) = get_json(&url, token, &[]) else { continue };
        for e in page.get("items").and_then(Value::as_array).cloned().unwrap_or_default() {
            if e.get("status").and_then(Value::as_str) == Some("cancelled") {
                continue;
            }
            let (Some(s), Some(f)) = (e.get("start").and_then(parse_google), e.get("end").and_then(parse_google)) else { continue };
            out.push(CalendarEvent {
                title: e.get("summary").and_then(Value::as_str).unwrap_or("(untitled)").to_string(),
                start: s.0,
                end: f.0,
                all_day: s.1,
                calendar: name.clone(),
                location: e.get("location").and_then(Value::as_str).map(str::to_string),
            });
        }
    }
    Ok(out)
}

fn outlook(token: &str, start: i64, end: i64, label: &str) -> Res<Vec<CalendarEvent>> {
    let url = format!(
        "https://graph.microsoft.com/v1.0/me/calendarView?startDateTime={}&endDateTime={}&$top=250&$select={}&$orderby={}",
        http::query_encode(&iso(start)),
        http::query_encode(&iso(end)),
        http::query_encode("id,subject,start,end,isAllDay,location,isCancelled"),
        http::query_encode("start/dateTime")
    );
    let page = get_json(&url, token, &[("Prefer", "outlook.timezone=\"UTC\"")])?;
    let date = |v: Option<&Value>| -> Option<i64> {
        let s = v?.get("dateTime")?.as_str()?;
        let head: String = s.chars().take(19).collect();
        NaiveDateTime::parse_from_str(&head, "%Y-%m-%dT%H:%M:%S").ok().map(|d| d.and_utc().timestamp_millis())
    };
    Ok(page
        .get("value")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|e| {
            if e.get("isCancelled").and_then(Value::as_bool) == Some(true) {
                return None;
            }
            let s = date(e.get("start"))?;
            let t = date(e.get("end"))?;
            let place = e.get("location").and_then(|l| l.get("displayName")).and_then(Value::as_str).filter(|p| !p.is_empty());
            Some(CalendarEvent {
                title: e.get("subject").and_then(Value::as_str).unwrap_or("(untitled)").to_string(),
                start: s,
                end: t,
                all_day: e.get("isAllDay").and_then(Value::as_bool).unwrap_or(false),
                calendar: label.to_string(),
                location: place.map(str::to_string),
            })
        })
        .collect())
}

pub fn remote_events(links: &[CalendarLink], start: i64, end: i64) -> (Vec<CalendarEvent>, Vec<String>) {
    let mut events = vec![];
    let mut errors = vec![];
    for link in links {
        let r = access_token(link).and_then(|t| {
            if link.provider == "google" { google(&t, start, end) } else { outlook(&t, start, end, &link.label()) }
        });
        match r {
            Ok(mut e) => events.append(&mut e),
            Err(e) => errors.push(format!("{}: {e}", link.label())),
        }
    }
    events.sort_by_key(|e| e.start);
    (events, errors)
}
