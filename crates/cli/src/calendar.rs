use std::path::Path;
use std::time::Duration;

use chrono::{DateTime, NaiveDate, NaiveDateTime, TimeZone, Utc};
use serde::Deserialize;
use serde_json::Value;

use crate::error::{CliError, Res};
use crate::http;
use crate::oauth;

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

pub fn local_events(access: Access, start: i64, end: i64) -> Vec<CalendarEvent> {
    if access != Access::Granted {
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

fn access_token(link: &CalendarLink, tokens: &oauth::TokenCache) -> Res<String> {
    let key = |p: &str| format!("calendar-{}.{p}", link.id);
    let refresh = oauth::secret(&key("oauth-refresh"))
        .ok_or_else(|| CliError(format!("{} is no longer signed in; link it again", link.label())))?;
    tokens.access_token(&format!("{}|{}|{refresh}", link.id, link.client_id), || {
        let secret = oauth::secret(&key("oauth-client-secret"));
        let provider = if link.provider == "google" { oauth::google_calendar() } else { oauth::microsoft_calendar() };
        let fresh = oauth::refresh(provider, &link.client_id, secret.as_deref(), &refresh)?;
        if let Some(rotated) = fresh.refresh_token.as_ref().filter(|r| **r != refresh) {
            let _ = birdsong_core::secrets::set(&key("oauth-refresh"), rotated);
        }
        Ok(fresh)
    })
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

const GOOGLE: &str = "https://www.googleapis.com";
const PARALLEL: usize = 8;

fn google(token: &str, start: i64, end: i64) -> Res<Vec<CalendarEvent>> {
    google_at(GOOGLE, token, start, end)
}

fn google_at(base: &str, token: &str, start: i64, end: i64) -> Res<Vec<CalendarEvent>> {
    let list = get_json(&format!("{base}/calendar/v3/users/me/calendarList?minAccessRole=reader"), token, &[])?;
    let mut wanted: Vec<(String, String)> = vec![];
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
            "{base}/calendar/v3/calendars/{}/events?timeMin={}&timeMax={}&singleEvents=true&orderBy=startTime&maxResults=250",
            path_escape(id),
            http::query_encode(&iso(start)),
            http::query_encode(&iso(end))
        );
        wanted.push((url, name));
    }
    let mut pages: Vec<Option<Value>> = vec![];
    for batch in wanted.chunks(PARALLEL) {
        std::thread::scope(|s| {
            let running: Vec<_> = batch.iter().map(|(url, _)| s.spawn(move || get_json(url, token, &[]).ok())).collect();
            pages.extend(running.into_iter().map(|h| h.join().ok().flatten()));
        });
    }
    let mut out = vec![];
    for ((_, name), page) in wanted.iter().zip(pages) {
        let Some(page) = page else { continue };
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

pub fn remote_events(links: &[CalendarLink], start: i64, end: i64, tokens: &oauth::TokenCache) -> (Vec<CalendarEvent>, Vec<String>) {
    let mut events = vec![];
    let mut errors = vec![];
    let results: Vec<Res<Vec<CalendarEvent>>> = std::thread::scope(|s| {
        let running: Vec<_> = links
            .iter()
            .map(|link| {
                s.spawn(move || {
                    access_token(link, tokens).and_then(|t| {
                        if link.provider == "google" { google(&t, start, end) } else { outlook(&t, start, end, &link.label()) }
                    })
                })
            })
            .collect();
        running.into_iter().map(|h| h.join().unwrap_or_else(|_| Err(CliError::new("calendar read failed")))).collect()
    });
    for (link, r) in links.iter().zip(results) {
        match r {
            Ok(mut e) => events.append(&mut e),
            Err(e) => errors.push(format!("{}: {e}", link.label())),
        }
    }
    events.sort_by_key(|e| e.start);
    (events, errors)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    use super::*;

    struct Fake {
        port: u16,
        requests: Arc<AtomicUsize>,
        peak: Arc<AtomicUsize>,
    }

    fn fake_google(calendars: usize, delay: Duration) -> Fake {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let live = Arc::new(AtomicUsize::new(0));
        let (r, p) = (requests.clone(), peak.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (r, p, live) = (r.clone(), p.clone(), live.clone());
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut first = String::new();
                    reader.read_line(&mut first).unwrap();
                    loop {
                        let mut h = String::new();
                        if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                            break;
                        }
                    }
                    r.fetch_add(1, Ordering::SeqCst);
                    let now = live.fetch_add(1, Ordering::SeqCst) + 1;
                    p.fetch_max(now, Ordering::SeqCst);
                    std::thread::sleep(delay);
                    live.fetch_sub(1, Ordering::SeqCst);
                    let path = first.split_whitespace().nth(1).unwrap_or("");
                    let body = if path.contains("calendarList") {
                        let items: Vec<Value> =
                            (0..calendars).map(|i| serde_json::json!({"id": format!("cal{i}@x"), "summary": format!("Cal {i}")})).collect();
                        serde_json::json!({ "items": items })
                    } else {
                        let i: usize =
                            path.split("/calendars/cal").nth(1).and_then(|s| s.split('%').next()).and_then(|s| s.parse().ok()).unwrap();
                        serde_json::json!({"items": [{"summary": format!("Event {i}"),
                            "start": {"dateTime": "2026-11-10T10:00:00Z"}, "end": {"dateTime": "2026-11-10T11:00:00Z"}}]})
                    };
                    let body = body.to_string();
                    let mut s = stream;
                    let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                });
            }
        });
        Fake { port, requests, peak }
    }

    #[test]
    fn google_calendars_are_read_concurrently_and_keep_their_order() {
        let fake = fake_google(12, Duration::from_millis(20));
        let events = google_at(&format!("http://127.0.0.1:{}", fake.port), "t", 0, 1).unwrap();
        assert_eq!(fake.requests.load(Ordering::SeqCst), 13);
        assert!(fake.peak.load(Ordering::SeqCst) > 1);
        assert!(fake.peak.load(Ordering::SeqCst) <= PARALLEL);
        let names: Vec<String> = events.iter().map(|e| e.calendar.clone()).collect();
        assert_eq!(names, (0..12).map(|i| format!("Cal {i}")).collect::<Vec<_>>());
        assert_eq!(events[3].title, "Event 3");
    }

    #[test]
    fn local_events_skip_eventkit_without_access() {
        assert!(local_events(Access::Denied, 0, 1).is_empty());
        assert!(local_events(Access::NotDetermined, 0, 1).is_empty());
    }

    #[test]
    #[ignore]
    fn bench_google_calendars() {
        for n in [4, 12] {
            let fake = fake_google(n, Duration::from_millis(80));
            let t = Instant::now();
            let events = google_at(&format!("http://127.0.0.1:{}", fake.port), "t", 0, 1).unwrap();
            println!(
                "{n:>2} calendars, 80 ms/request: {:>7.1} ms, {} requests, {} in flight at peak, {} events",
                t.elapsed().as_secs_f64() * 1000.0,
                fake.requests.load(Ordering::SeqCst),
                fake.peak.load(Ordering::SeqCst),
                events.len()
            );
        }
    }
}
