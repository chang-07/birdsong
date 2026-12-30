use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use birdsong_core::{AccountConfig, AuthMethod, ConfigKind, Configuration, Millis, now_millis, paths, secrets};
use birdsong_local::calendar::{self, CalendarAccess, Event};
use birdsong_local::calendar_join::{JoinLink, join_link};
use birdsong_local::calendar_links::{CalendarLink, CalendarLinks, MICROSOFT_PUBLIC_CLIENT, Provider, Tokens};
use chrono::{Datelike, Local, NaiveDate, NaiveTime, TimeZone, Weekday};
use gpui_kit::component::Sizable;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::*;
use gpui_kit::*;

#[allow(unused_imports)]
use crate::zoom::px;

use crate::format;
use crate::model::Model;
use crate::theme::{Theme, hex, tint};

pub const HOUR_HEIGHT: f32 = 52.;
const GUTTER: f32 = 56.;
const AGENDA_WIDTH: f32 = 300.;
/// The narrowest calendar that has room for the week and the agenda beside it.
const AGENDA_MIN_VIEW: f32 = 860.;
const DAY_MS: i64 = 86_400_000;
const HOUR_MS: f32 = 3_600_000.;
pub(crate) const SETTINGS_URL: &str = "x-apple.systempreferences:com.apple.preference.security?Privacy_Calendars";
const WEEK_PROMPT: &str =
    "Look at my calendar this week and my messages. Anything I should prepare for or reply to before these events?";

pub fn week_start(day: NaiveDate) -> NaiveDate {
    day - chrono::Duration::days(i64::from(day.weekday().num_days_from_sunday()))
}

pub fn midnight(day: NaiveDate) -> Millis {
    let naive = day.and_time(NaiveTime::MIN);
    Local
        .from_local_datetime(&naive)
        .earliest()
        .map(|t| t.timestamp_millis())
        .unwrap_or_else(|| naive.and_utc().timestamp_millis())
}

pub fn day_bounds(day: NaiveDate) -> (Millis, Millis) {
    let start = midnight(day);
    let end = day.succ_opt().map(midnight).unwrap_or(start + DAY_MS);
    (start, end)
}

pub fn week_range(start: NaiveDate) -> (Millis, Millis) {
    (midnight(start), midnight(start + chrono::Duration::days(7)))
}

fn local_date(ms: Millis) -> Option<NaiveDate> {
    Local.timestamp_millis_opt(ms).single().map(|t| t.date_naive())
}

fn today() -> NaiveDate {
    Local::now().date_naive()
}

pub fn week_days(start: NaiveDate) -> Vec<NaiveDate> {
    (0..7).map(|i| start + chrono::Duration::days(i)).collect()
}

pub fn is_weekend(day: NaiveDate) -> bool {
    matches!(day.weekday(), Weekday::Sat | Weekday::Sun)
}

pub fn hour_label(h: u32) -> String {
    match h {
        0 => String::new(),
        12 => "12 PM".into(),
        h if h < 12 => format!("{h} AM"),
        h => format!("{} PM", h - 12),
    }
}

pub fn month_title(start: NaiveDate) -> String {
    start.format("%B %Y").to_string()
}

pub fn range_title(start: NaiveDate) -> String {
    let end = start + chrono::Duration::days(6);
    format!("{} – {}", start.format("%b %-d"), end.format("%b %-d"))
}

#[derive(Debug, Clone, PartialEq)]
pub struct Placed {
    pub index: usize,
    pub top: f32,
    pub height: f32,
    pub lane: usize,
    pub lanes: usize,
}

/// Places the timed events of one day side by side. Lanes are counted per cluster of
/// events that overlap (directly or through a chain), so an event that overlaps
/// nothing keeps the full column width even when other events that day overlap.
pub fn layout(events: &[Event], day_start: Millis, day_end: Millis) -> Vec<Placed> {
    let mut timed: Vec<(usize, &Event)> =
        events.iter().enumerate().filter(|(_, e)| !e.all_day && e.start < day_end && e.end > day_start).collect();
    timed.sort_by_key(|(_, e)| e.start);
    let mut out = Vec::with_capacity(timed.len());
    let mut cluster: Vec<(usize, &Event, usize)> = Vec::new();
    let mut lane_ends: Vec<Millis> = Vec::new();
    let mut cluster_end = Millis::MIN;
    let place = |e: &Event, index: usize, lane: usize, lanes: usize| {
        let s = e.start.max(day_start);
        let f = e.end.min(day_end);
        Placed {
            index,
            top: (s - day_start) as f32 / HOUR_MS * HOUR_HEIGHT,
            height: (f - s) as f32 / HOUR_MS * HOUR_HEIGHT,
            lane,
            lanes,
        }
    };
    let flush = |cluster: &mut Vec<(usize, &Event, usize)>, lane_ends: &mut Vec<Millis>, out: &mut Vec<Placed>| {
        let lanes = lane_ends.len().max(1);
        out.extend(cluster.drain(..).map(|(index, e, lane)| place(e, index, lane, lanes)));
        lane_ends.clear();
    };
    for (i, e) in timed {
        if !cluster.is_empty() && e.start >= cluster_end {
            flush(&mut cluster, &mut lane_ends, &mut out);
        }
        let lane = match lane_ends.iter().position(|end| *end <= e.start) {
            Some(free) => {
                if let Some(slot) = lane_ends.get_mut(free) {
                    *slot = e.end;
                }
                free
            }
            None => {
                lane_ends.push(e.end);
                lane_ends.len() - 1
            }
        };
        cluster_end = if cluster.is_empty() { e.end } else { cluster_end.max(e.end) };
        cluster.push((i, e, lane));
    }
    flush(&mut cluster, &mut lane_ends, &mut out);
    out
}

pub fn all_day_on(e: &Event, day_start: Millis, day_end: Millis) -> bool {
    e.all_day && ((e.start >= day_start && e.start < day_end) || (e.start < day_start && e.end > day_start))
}

fn dedupe_key(e: &Event) -> String {
    format!("{}|{}", e.title.to_lowercase(), e.start.div_euclid(60_000))
}

pub fn merge(local: Vec<Event>, remote: Vec<Event>) -> Vec<Event> {
    let mut seen: HashSet<String> = local.iter().map(dedupe_key).collect();
    let mut out = local;
    out.extend(remote.into_iter().filter(|e| seen.insert(dedupe_key(e))));
    calendar::sort_events(&mut out);
    out
}

pub fn upcoming(events: &[Event], now: Millis) -> Vec<&Event> {
    events.iter().filter(|e| e.end >= now).take(12).collect()
}

pub fn next_event_label(events: &[Event], now: Millis) -> Option<String> {
    let day = local_date(now)?;
    let e = events.iter().find(|e| !e.all_day && e.end > now && local_date(e.start) == Some(day))?;
    Some(if e.start <= now { "Now".into() } else { format::time(e.start) })
}

pub fn agenda_subtitle(e: &Event, now: Millis) -> String {
    let today = local_date(now);
    let start = local_date(e.start);
    let day = match (start, today) {
        (Some(s), Some(t)) if s == t => "Today".to_string(),
        (Some(s), Some(t)) if t.succ_opt() == Some(s) => "Tomorrow".to_string(),
        (Some(s), _) => s.format("%a").to_string(),
        _ => String::new(),
    };
    let time = if e.all_day { "all day".to_string() } else { format::time(e.start) };
    [Some(day), Some(time), e.location.clone()]
        .into_iter()
        .flatten()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
}

pub fn chip_subtitle(e: &Event) -> String {
    if e.all_day {
        return "All day".into();
    }
    match &e.location {
        Some(place) if !place.is_empty() => format!("{} · {place}", format::time(e.start)),
        _ => format::time(e.start),
    }
}

pub fn event_prompt(e: &Event) -> String {
    let day = Local.timestamp_millis_opt(e.start).single().map(|t| t.format("%A, %b %-d").to_string()).unwrap_or_default();
    format!(
        "I have {} on {day} at {}. Is there anything in my messages or mail about it?",
        e.title,
        format::time(e.start)
    )
}

pub fn demo_events(week: NaiveDate) -> Vec<Event> {
    let at = |day: i64, hour: f32, len: f32, title: &str, cal: &str, color: &str, place: Option<&str>| {
        let start = midnight(week + chrono::Duration::days(day)) + (hour * HOUR_MS) as i64;
        Event {
            id: format!("demo-{day}-{hour}"),
            title: title.into(),
            start,
            end: start + (len * HOUR_MS) as i64,
            all_day: false,
            calendar: cal.into(),
            color_hex: color.into(),
            location: place.map(str::to_string),
            notes: None,
        }
    };
    let (work, home, club) = ("#3B82F6", "#10B981", "#8B5CF6");
    let mut events = vec![
        at(1, 9.5, 0.5, "Standup", "Work", work, None),
        at(1, 11., 1., "Design review", "Work", work, Some("https://example.zoom.us/j/5550100")),
        at(1, 11.5, 1., "Vendor intro", "Work", work, None),
        at(1, 18., 1.5, "Climbing gym", "Personal", home, Some("North Wall")),
        at(2, 9.5, 0.5, "Standup", "Work", work, None),
        at(2, 14., 1., "Roadmap sync", "Work", work, Some("https://meet.google.com/abc-defg-hij")),
        at(3, 9.5, 0.5, "Standup", "Work", work, None),
        at(3, 12.5, 1., "Lunch with Rowan", "Personal", home, Some("Juniper Café")),
        at(3, 16., 0.5, "1:1 with Ada", "Work", work, None),
        at(4, 9.5, 0.5, "Standup", "Work", work, None),
        at(4, 15., 1., "Customer demo", "Work", work, Some("https://example.zoom.us/j/5550199")),
        at(4, 19., 2., "Book club", "Book club", club, Some("Library, room 2")),
        at(5, 10., 2., "Quarterly planning", "Work", work, Some("Atlas room")),
        at(6, 11., 1.5, "Farmers market", "Personal", home, None),
    ];
    events.push(Event {
        id: "demo-offsite".into(),
        title: "Team offsite".into(),
        start: midnight(week + chrono::Duration::days(2)),
        end: midnight(week + chrono::Duration::days(4)),
        all_day: true,
        calendar: "Work".into(),
        color_hex: work.into(),
        location: None,
        notes: None,
    });
    calendar::sort_events(&mut events);
    events
}

pub fn demo_mode() -> bool {
    if std::env::var_os("BIRDSONG_SNAPSHOT_DIR").is_some() || std::env::var_os("BIRDSONG_DEMO_CALENDAR").is_some() {
        return true;
    }
    Configuration::load(&paths::config())
        .map(|c| !c.accounts.is_empty() && c.accounts.iter().all(|a| a.kind == ConfigKind::Demo))
        .unwrap_or(false)
}

pub fn google_accounts(config: &Configuration) -> Vec<AccountConfig> {
    config
        .accounts
        .iter()
        .filter(|a| {
            a.kind == ConfigKind::Imap
                && a.auth_method() == AuthMethod::Oauth
                && a.oauth_provider.as_deref().is_none_or(|p| p.eq_ignore_ascii_case("google"))
        })
        .cloned()
        .collect()
}

pub fn microsoft_accounts(config: &Configuration) -> Vec<AccountConfig> {
    config
        .accounts
        .iter()
        .filter(|a| a.oauth_provider.as_deref().is_some_and(|p| p.eq_ignore_ascii_case("microsoft")))
        .cloned()
        .collect()
}

struct Credentials {
    client_id: String,
    secret: Option<String>,
}

fn credentials(provider: Provider, hint: Option<&AccountConfig>, google: &[AccountConfig]) -> Option<Credentials> {
    match provider {
        Provider::Google => {
            let apps = birdsong_mail::AppCredentials::load(&birdsong_mail::AppCredentials::default_path());
            let fallback = hint.or(google.first());
            let client_id = apps
                .google_client_id
                .filter(|s| !s.is_empty())
                .or_else(|| hint.and_then(|h| h.oauth_client_id.clone()))
                .or_else(|| google.first().and_then(|a| a.oauth_client_id.clone()))?;
            let secret = apps
                .google_client_secret
                .filter(|s| !s.is_empty())
                .or_else(|| fallback.and_then(|a| secrets::get_for(&a.id, secrets::Purpose::OauthClientSecret)));
            Some(Credentials { client_id, secret })
        }
        Provider::Microsoft => Some(Credentials {
            client_id: hint
                .and_then(|h| h.oauth_client_id.clone())
                .unwrap_or_else(|| MICROSOFT_PUBLIC_CLIENT.to_string()),
            secret: None,
        }),
    }
}

async fn sign_in(
    links: Arc<CalendarLinks>,
    provider: Provider,
    creds: Credentials,
    hint: Option<String>,
) -> anyhow::Result<CalendarLink> {
    let o = provider.oauth();
    let oauth = birdsong_mail::OAuthProvider {
        authorization_endpoint: o.authorization_endpoint.into(),
        token_endpoint: o.token_endpoint.into(),
        scope: o.scope.into(),
        sends_scope_on_refresh: o.sends_scope_on_refresh,
    };
    let client = birdsong_mail::OAuthClient::new(oauth, creds.client_id.clone(), creds.secret.clone());
    let opener: birdsong_mail::UrlOpener = Arc::new(|url: &str| {
        std::process::Command::new("/usr/bin/open").arg(url).spawn()?;
        Ok(())
    });
    let issued = client.authorize(hint.as_deref(), &opener).await.map_err(|e| anyhow::anyhow!(e.0))?;
    let tokens = Tokens {
        access_token: issued.access_token,
        refresh_token: issued.refresh_token,
        expires_at: issued.expires_at.timestamp_millis(),
        email: issued.email,
    };
    links.link_issued(provider, &creds.client_id, creds.secret.as_deref(), tokens, hint.as_deref()).await
}

#[derive(Clone, Debug)]
pub enum CalendarViewEvent {
    Ask(String),
}

pub struct CalendarView {
    model: Entity<Model>,
    store: Arc<CalendarLinks>,
    pub week_start: NaiveDate,
    pub events: Vec<Event>,
    pub access: CalendarAccess,
    pub links: Vec<CalendarLink>,
    pub errors: Vec<String>,
    pub linking: bool,
    demo: bool,
    google: Vec<AccountConfig>,
    microsoft: Vec<AccountConfig>,
    load_gen: u64,
    scroll: ScrollHandle,
    scrolled: bool,
}

impl EventEmitter<CalendarViewEvent> for CalendarView {}

impl CalendarView {
    pub fn new(model: Entity<Model>, cx: &mut Context<Self>) -> Self {
        let demo = demo_mode();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(60)).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        })
        .detach();
        let mut v = Self {
            model,
            store: Arc::new(CalendarLinks::new(&paths::support_dir())),
            week_start: week_start(today()),
            events: vec![],
            access: if demo { CalendarAccess::Granted } else { CalendarAccess::NotDetermined },
            links: vec![],
            errors: vec![],
            linking: false,
            demo,
            google: vec![],
            microsoft: vec![],
            load_gen: 0,
            scroll: ScrollHandle::new(),
            scrolled: false,
        };
        v.load(cx);
        v
    }

    pub fn has_any_calendar(&self) -> bool {
        self.access == CalendarAccess::Granted || !self.links.is_empty()
    }

    pub fn next_event_label(&self) -> Option<String> {
        next_event_label(&self.events, now_millis())
    }

    pub fn load(&mut self, cx: &mut Context<Self>) {
        self.load_gen += 1;
        let generation = self.load_gen;
        let week = self.week_start;
        if self.demo {
            self.access = CalendarAccess::Granted;
            self.events = demo_events(week);
            self.links.clear();
            self.errors.clear();
            cx.notify();
            return;
        }
        let (start, end) = week_range(week);
        let store = self.store.clone();
        let rt = self.model.read(cx).engine.runtime().clone();
        let first = cx.background_executor().spawn({
            let store = store.clone();
            async move {
                let config = Configuration::load(&paths::config()).unwrap_or(Configuration { accounts: vec![] });
                (calendar::access(), calendar::events(start..end), store.all(), config)
            }
        });
        cx.spawn(async move |this, cx| {
            let (access, local, links, config) = first.await;
            let has_links = !links.is_empty();
            let current = this
                .update(cx, |v, cx| {
                    if v.load_gen != generation {
                        return false;
                    }
                    v.access = access;
                    v.events = local.clone();
                    v.links = links;
                    v.google = google_accounts(&config);
                    v.microsoft = microsoft_accounts(&config);
                    if !has_links {
                        v.errors.clear();
                    }
                    cx.notify();
                    true
                })
                .unwrap_or(false);
            if !current || !has_links {
                return;
            }
            let remote = cx
                .background_executor()
                .spawn(async move { rt.spawn(async move { store.events(start, end).await }).await })
                .await;
            let _ = this.update(cx, |v, cx| {
                if v.load_gen != generation || v.week_start != week {
                    return;
                }
                match remote {
                    Ok((remote, errors)) => {
                        v.events = merge(local, remote);
                        v.errors = errors;
                    }
                    Err(e) => v.errors = vec![e.to_string()],
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn shift_week(&mut self, by: i64, cx: &mut Context<Self>) {
        self.week_start = if by == 0 {
            week_start(today())
        } else {
            self.week_start + chrono::Duration::days(7 * by)
        };
        self.load(cx);
    }

    fn request_access(&mut self, cx: &mut Context<Self>) {
        if self.access == CalendarAccess::Denied {
            cx.open_url(SETTINGS_URL);
            return;
        }
        let rt = self.model.read(cx).engine.runtime().clone();
        let task = cx.background_executor().spawn(async move { rt.spawn(calendar::request_access()).await });
        cx.spawn(async move |this, cx| {
            let _ = task.await;
            let _ = this.update(cx, |v, cx| v.load(cx));
        })
        .detach();
    }

    fn report(&self, message: String, cx: &mut Context<Self>) {
        self.model.update(cx, |m, cx| {
            m.error = Some(message);
            cx.notify();
        });
    }

    pub fn link(&mut self, provider: Provider, hint: Option<AccountConfig>, cx: &mut Context<Self>) {
        if self.linking {
            return;
        }
        let Some(creds) = credentials(provider, hint.as_ref(), &self.google) else {
            self.report("Set up Google sign-in in Accounts first, then link Google Calendar.".into(), cx);
            return;
        };
        self.linking = true;
        cx.notify();
        let store = self.store.clone();
        let rt = self.model.read(cx).engine.runtime().clone();
        let address = hint.map(|h| h.address);
        let task = cx
            .background_executor()
            .spawn(async move { rt.spawn(sign_in(store, provider, creds, address)).await });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |v, cx| {
                v.linking = false;
                match result {
                    Ok(Ok(_)) => v.load(cx),
                    Ok(Err(e)) => v.report(format!("Could not link the calendar: {e:#}"), cx),
                    Err(e) => v.report(format!("Could not link the calendar: {e}"), cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn unlink(&mut self, id: String, cx: &mut Context<Self>) {
        let store = self.store.clone();
        let task = cx.background_executor().spawn(async move { store.unlink(&id) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |v, cx| {
                if let Err(e) = result {
                    v.report(format!("Could not unlink the calendar: {e:#}"), cx);
                }
                v.load(cx);
            });
        })
        .detach();
    }

    fn ask(&mut self, prompt: String, cx: &mut Context<Self>) {
        cx.emit(CalendarViewEvent::Ask(prompt));
    }
}

fn pill(id: &'static str, label: &'static str, filled: bool, t: &Theme) -> Stateful<Div> {
    let el = div()
        .id(id)
        .h(px(28.))
        .px(px(10.))
        .flex()
        .items_center()
        .rounded(px(6.))
        .border_1()
        .border_color(t.border)
        .text_size(px(12.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(if filled { t.text } else { t.text2 })
        .hover(|s| s.bg(t.hover))
        .cursor_pointer()
        .child(label);
    crate::components::with_a11y(el, t, label)
}

fn icon_button(id: &'static str, glyph: &'static str, help: &'static str, t: &Theme) -> Stateful<Div> {
    let el = div()
        .id(id)
        .size(px(28.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(6.))
        .text_size(px(16.))
        .text_color(t.text3)
        .hover(|s| s.bg(t.hover))
        .cursor_pointer()
        .tooltip(move |w, cx| Tooltip::new(help).build(w, cx))
        .child(glyph);
    crate::components::with_a11y(el, t, help)
}

fn calendar_glyph(t: &Theme, size: f32) -> Div {
    div()
        .size(px(size))
        .rounded(px(size * 0.2))
        .border_1()
        .border_color(t.text3)
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(div().h(px(size * 0.26)).bg(t.text3))
        .child(div().flex_1().flex().items_center().justify_center().text_size(px(size * 0.42)).text_color(t.text3).child(
            today().day().to_string(),
        ))
}

fn connect_row(id: SharedString, title: &str, detail: &str, badge: AnyElement, t: &Theme) -> Stateful<Div> {
    div()
        .id(id)
        .w_full()
        .px(px(14.))
        .py(px(10.))
        .flex()
        .items_center()
        .gap(px(12.))
        .rounded(px(14.))
        .bg(t.raised)
        .border_1()
        .border_color(t.border)
        .hover(|s| s.bg(t.hover))
        .cursor_pointer()
        .child(badge)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(1.))
                .child(div().text_size(px(14.5)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(title.to_string()))
                .child(div().text_size(px(12.5)).text_color(t.text3).truncate().child(detail.to_string())),
        )
        .child(div().text_size(px(13.)).text_color(t.text3).child("→"))
}

fn letter_badge(letter: &'static str, t: &Theme) -> AnyElement {
    div()
        .size(px(20.))
        .rounded_full()
        .border_1()
        .border_color(t.text2)
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(11.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(t.text2)
        .child(letter)
        .into_any_element()
}

/// How much text an event block has room for. A block shows only whole lines: a
/// line that does not fit is left out, never cut through the middle.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ChipFit {
    /// One line: the title, cut short with an ellipsis.
    Line,
    /// The title on one line and the time under it.
    TitleAndTime,
    /// A title of up to two lines and the time under it.
    Full,
}

impl ChipFit {
    /// `height` is the block's height in points; `lanes` is how many events share its
    /// day column. In a shared column a long word would break across lines, so the
    /// title stays on one line there.
    fn for_block(height: f32, lanes: usize) -> Self {
        // Two lines need 4 + 16 + 1 + 15 + 4 points of padding and text, plus the border.
        if height < 44. {
            Self::Line
        } else if height < 68. || lanes > 1 {
            Self::TitleAndTime
        } else {
            Self::Full
        }
    }
}

fn event_chip(id: SharedString, e: &Event, fit: ChipFit, join: Option<JoinLink>, t: &Theme) -> Stateful<Div> {
    let tip = format!("{}\n{}\n{}", e.title, chip_subtitle(e), e.calendar);
    let compact = fit == ChipFit::Line;
    div()
        .id(id)
        .size_full()
        .px(px(7.))
        .py(px(if compact { 2. } else { 4. }))
        .rounded(px(6.))
        .bg(tint(&e.color_hex, if t.dark { 0.16 } else { 0.10 }))
        .border_1()
        .border_color(tint(&e.color_hex, if t.dark { 0.38 } else { 0.34 }))
        .overflow_hidden()
        .flex()
        .flex_col()
        .gap(px(1.))
        .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
        .child(
            div()
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.text)
                .line_height(px(15.))
                .when(fit != ChipFit::Full, |d| d.truncate())
                .when(fit == ChipFit::Full, |d| d.line_clamp(2))
                .child(e.title.clone()),
        )
        .when(!compact, |d| d.child(div().text_size(px(10.5)).line_height(px(14.)).text_color(t.text3).truncate().child(chip_subtitle(e))))
        .when_some(join, |d, link| {
            d.cursor_pointer().on_click(move |_, _, cx| cx.open_url(&link.url))
        })
}

impl CalendarView {
    fn render_connect(&self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let mut rows: Vec<AnyElement> = Vec::new();
        for (i, acct) in self.google.iter().enumerate() {
            let hint = acct.clone();
            rows.push(
                connect_row(format!("link-g-{i}").into(), "Google Calendar", &acct.address, letter_badge("G", t), t)
                    .on_click(cx.listener(move |v, _, _, cx| v.link(Provider::Google, Some(hint.clone()), cx)))
                    .into_any_element(),
            );
        }
        if self.google.is_empty() {
            rows.push(
                connect_row("link-g".into(), "Google Calendar", "Sign in with Google", letter_badge("G", t), t)
                    .on_click(cx.listener(|v, _, _, cx| v.link(Provider::Google, None, cx)))
                    .into_any_element(),
            );
        }
        for (i, acct) in self.microsoft.iter().enumerate() {
            let hint = acct.clone();
            rows.push(
                connect_row(format!("link-m-{i}").into(), "Outlook", &acct.address, letter_badge("O", t), t)
                    .on_click(cx.listener(move |v, _, _, cx| v.link(Provider::Microsoft, Some(hint.clone()), cx)))
                    .into_any_element(),
            );
        }
        let other = if self.microsoft.is_empty() { "Sign in with Microsoft" } else { "Another Microsoft account" };
        rows.push(
            connect_row("link-m".into(), "Outlook", other, letter_badge("O", t), t)
                .on_click(cx.listener(|v, _, _, cx| v.link(Provider::Microsoft, None, cx)))
                .into_any_element(),
        );
        if self.access != CalendarAccess::Granted {
            let detail = if self.access == CalendarAccess::Denied {
                "Turn on in System Settings"
            } else {
                "iCloud and anything already in Calendar"
            };
            rows.push(
                connect_row("link-local".into(), "Calendar app", detail, calendar_glyph(t, 20.).into_any_element(), t)
                    .on_click(cx.listener(|v, _, _, cx| v.request_access(cx)))
                    .into_any_element(),
            );
        }
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(16.))
            .px(px(24.))
            .window_control_area(WindowControlArea::Drag)
            .child(calendar_glyph(t, 34.))
            .child(div().text_size(px(22.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child("Link a calendar"))
            .child(
                div().max_w(px(440.)).text_center().text_size(px(14.)).text_color(t.text2).child(
                    "See your week next to your messages, and let the assistant check when you are free. Read-only: Birdsong never changes events.",
                ),
            )
            .child(div().w_full().max_w(px(320.)).flex().flex_col().gap(px(8.)).children(rows))
            .when(self.linking, |d| {
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(Spinner::new().small().color(t.text3))
                        .child(div().text_size(px(13.)).text_color(t.text3).child("Finish signing in in your browser…")),
                )
            })
            .into_any_element()
    }

    fn render_header(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let sidebar_hidden = self.model.read(cx).sidebar_hidden;
        let errors = self.errors.join("\n");
        let links = self.links.clone();
        let google = self.google.clone();
        let microsoft = self.microsoft.clone();
        let local_on = self.access == CalendarAccess::Granted;
        let view = cx.entity().downgrade();
        let menu = Button::new("calendars-menu").label("Calendars").ghost().small().dropdown_menu(move |mut menu, window, cx| {
            for link in &links {
                let id = link.id.clone();
                let view = view.clone();
                menu = menu.submenu(link.label(), window, cx, move |m, _, _| {
                    let id = id.clone();
                    let view = view.clone();
                    m.item(PopupMenuItem::new("Unlink").on_click(move |_, _, cx| {
                        let _ = view.update(cx, |v, cx| v.unlink(id.clone(), cx));
                    }))
                });
            }
            if local_on {
                menu = menu.item(PopupMenuItem::label("Calendar app: on"));
            }
            menu = menu.separator();
            for acct in &google {
                let (view, acct2) = (view.clone(), acct.clone());
                menu = menu.item(PopupMenuItem::new(format!("Link Google Calendar · {}", acct.address)).on_click(
                    move |_, _, cx| {
                        let _ = view.update(cx, |v, cx| v.link(Provider::Google, Some(acct2.clone()), cx));
                    },
                ));
            }
            for acct in &microsoft {
                let (view, acct2) = (view.clone(), acct.clone());
                menu = menu.item(PopupMenuItem::new(format!("Link Outlook · {}", acct.address)).on_click(
                    move |_, _, cx| {
                        let _ = view.update(cx, |v, cx| v.link(Provider::Microsoft, Some(acct2.clone()), cx));
                    },
                ));
            }
            let v2 = view.clone();
            menu = menu.item(PopupMenuItem::new("Link another Outlook account").on_click(move |_, _, cx| {
                let _ = v2.update(cx, |v, cx| v.link(Provider::Microsoft, None, cx));
            }));
            if !local_on {
                let v3 = view.clone();
                menu = menu.item(PopupMenuItem::new("Use Calendar app calendars").on_click(move |_, _, cx| {
                    let _ = v3.update(cx, |v, cx| v.request_access(cx));
                }));
            }
            menu
        });
        div()
            .flex_none()
            .h(px(48.))
            .pl(px(if sidebar_hidden { 76. } else { 20. }))
            .pr(px(8.))
            .border_b_1()
            .border_color(t.divider)
            .flex()
            .items_center()
            .gap(px(10.))
            .window_control_area(WindowControlArea::Drag)
            .child(div().flex_none().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(month_title(self.week_start)))
            .child(div().min_w_0().truncate().text_size(px(12.)).text_color(t.text3).child(range_title(self.week_start)))
            .child(div().flex_1())
            .when(self.linking, |d| d.child(Spinner::new().small().color(t.text3)))
            .when(!errors.is_empty(), |d| {
                d.child(
                    div()
                        .id("calendar-errors")
                        .text_size(px(13.))
                        .text_color(t.destructive)
                        .tooltip(move |w, cx| Tooltip::new(errors.clone()).build(w, cx))
                        .child("⚠︎"),
                )
            })
            .child(menu)
            .child(
                pill("ask-week", "Ask about my week", false, t)
                    .on_click(cx.listener(|v, _, _, cx| v.ask(WEEK_PROMPT.into(), cx))),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .child(
                        icon_button("prev-week", "‹", "Previous week", t)
                            .on_click(cx.listener(|v, _, _, cx| v.shift_week(-1, cx))),
                    )
                    .child(pill("this-week", "Today", true, t).on_click(cx.listener(|v, _, _, cx| v.shift_week(0, cx))))
                    .child(
                        icon_button("next-week", "›", "Next week", t)
                            .on_click(cx.listener(|v, _, _, cx| v.shift_week(1, cx))),
                    ),
            )
    }

    fn render_day_headers(&self, t: &Theme) -> impl IntoElement {
        let now = today();
        div().flex_none().flex().border_b_1().border_color(t.divider).child(div().w(px(GUTTER)).flex_none()).children(week_days(self.week_start).into_iter().map(
            |day| {
                let is_today = day == now;
                div()
                    .flex_1()
                    .min_w_0()
                    .h(px(40.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(6.))
                    .border_l_1()
                    .border_color(t.divider)
                    .text_size(px(12.))
                    .child(div().text_color(if is_today { t.text } else { t.text3 }).child(day.format("%a").to_string()))
                    .child(
                        div()
                            .min_w(px(22.))
                            .h(px(22.))
                            .px(px(4.))
                            .rounded(px(11.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .font_weight(FontWeight::SEMIBOLD)
                            .when(is_today, |d| d.bg(t.primary).text_color(t.primary_fg))
                            .when(!is_today, |d| d.text_color(t.text))
                            .child(day.day().to_string()),
                    )
            },
        ))
    }

    fn render_all_day(&self, t: &Theme) -> Option<AnyElement> {
        if !self.events.iter().any(|e| e.all_day) {
            return None;
        }
        let days = week_days(self.week_start);
        Some(
            div()
                .flex_none()
                .flex()
                .items_start()
                .py(px(6.))
                .child(
                    div()
                        .w(px(GUTTER))
                        .flex_none()
                        .pr(px(8.))
                        .flex()
                        .justify_end()
                        .text_size(px(11.))
                        .text_color(t.text3)
                        .child("all-day"),
                )
                .children(days.into_iter().enumerate().map(|(d, day)| {
                    let (start, end) = day_bounds(day);
                    div().flex_1().min_w_0().px(px(2.)).flex().flex_col().gap(px(3.)).children(
                        self.events.iter().enumerate().filter(|(_, e)| all_day_on(e, start, end)).map(|(i, e)| {
                            div().h(px(20.)).child(event_chip(format!("allday-{d}-{i}").into(), e, ChipFit::Line, join_link(e), t))
                        }),
                    )
                }))
                .into_any_element(),
        )
    }

    fn render_grid(&self, t: &Theme) -> impl IntoElement {
        let now = now_millis();
        let today = today();
        let gutter = div().w(px(GUTTER)).flex_none().relative().h_full().children((1..24).map(|h| {
            div()
                .absolute()
                .top(px(h as f32 * HOUR_HEIGHT - 7.))
                .right(px(8.))
                .text_size(px(10.5))
                .text_color(t.text4)
                .child(hour_label(h))
        }));
        let columns = week_days(self.week_start).into_iter().enumerate().map(|(d, day)| {
            let (start, end) = day_bounds(day);
            let placed = layout(&self.events, start, end);
            let now_line = (day == today && now >= start && now < end).then(|| {
                let y = (now - start) as f32 / HOUR_MS * HOUR_HEIGHT;
                div()
                    .absolute()
                    .top(px(y - 4.))
                    .left(px(-4.))
                    .right_0()
                    .h(px(8.))
                    .flex()
                    .items_center()
                    .child(div().size(px(8.)).flex_none().rounded_full().bg(t.accent))
                    .child(div().flex_1().h(px(2.)).bg(t.accent))
            });
            let mut weekend = t.hover;
            weekend.a *= 0.6;
            div()
                .flex_1()
                .min_w_0()
                .h_full()
                .relative()
                .border_l_1()
                .border_color(t.divider)
                .when(is_weekend(day), |c| c.bg(weekend))
                .children((0..24).map(|h| {
                    div().absolute().top(px(h as f32 * HOUR_HEIGHT)).left_0().right_0().h(px(1.)).bg(t.divider)
                }))
                .children(placed.into_iter().filter_map(|p| {
                    let e = self.events.get(p.index)?;
                    let lanes = p.lanes as f32;
                    Some(
                        div()
                            .absolute()
                            .top(px(p.top + 1.))
                            .left(relative(p.lane as f32 / lanes))
                            .w(relative(1. / lanes))
                            .h(px((p.height - 2.).max(18.)))
                            .px(px(2.))
                            .child(event_chip(
                                format!("event-{d}-{}", p.index).into(),
                                e,
                                ChipFit::for_block(p.height - 2., p.lanes),
                                join_link(e),
                                t,
                            )),
                    )
                }))
                .children(now_line)
        });
        div().w_full().h(px(HOUR_HEIGHT * 24.)).flex().child(gutter).children(columns)
    }

    fn render_agenda(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let now = now_millis();
        let upcoming: Vec<Event> = upcoming(&self.events, now).into_iter().cloned().collect();
        let empty = upcoming.is_empty();
        div()
            .w(px(AGENDA_WIDTH))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .border_l_1()
            .border_color(t.divider)
            .child(
                div()
                    .px(px(18.))
                    .pt(px(16.))
                    .pb(px(8.))
                    .text_size(px(13.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.text)
                    .child("Coming up"),
            )
            .when(empty, |d| {
                d.child(div().px(px(18.)).text_size(px(13.5)).text_color(t.text3).child("Nothing else this week."))
            })
            .child(
                div().id("agenda").flex_1().min_h_0().overflow_y_scroll().px(px(8.)).flex().flex_col().gap(px(2.)).children(
                    upcoming.into_iter().enumerate().map(|(i, e)| {
                        let join = join_link(&e);
                        let prompt = event_prompt(&e);
                        let group: SharedString = format!("agenda-{i}").into();
                        div()
                            .id(group.clone())
                            .group(group.clone())
                            .px(px(8.))
                            .py(px(6.))
                            .flex()
                            .items_start()
                            .gap(px(10.))
                            .rounded(px(8.))
                            .hover(|s| s.bg(t.hover))
                            .cursor_pointer()
                            .tooltip(|w, cx| Tooltip::new("Ask the assistant about this event").build(w, cx))
                            .on_click(cx.listener(move |v, _, _, cx| v.ask(prompt.clone(), cx)))
                            .child(div().mt(px(5.)).size(px(8.)).flex_none().rounded_full().bg(hex(&e.color_hex)))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.))
                                    .child(
                                        div()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(t.text)
                                            .line_clamp(2)
                                            .child(e.title.clone()),
                                    )
                                    .child(div().text_size(px(11.5)).text_color(t.text3).truncate().child(agenda_subtitle(&e, now))),
                            )
                            .when_some(join, |d, link| {
                                let url = link.url.clone();
                                let service = link.service;
                                d.child(
                                    div()
                                        .id(SharedString::from(format!("join-{i}")))
                                        .flex_none()
                                        .h(px(24.))
                                        .px(px(8.))
                                        .flex()
                                        .items_center()
                                        .rounded(px(6.))
                                        .border_1()
                                        .border_color(t.border)
                                        .text_color(t.text2)
                                        .hover(|s| s.bg(t.hover))
                                        .text_size(px(12.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .cursor_pointer()
                                        .tooltip(move |w, cx| Tooltip::new(format!("Join on {service}")).build(w, cx))
                                        .on_click(move |_, _, cx| {
                                            cx.stop_propagation();
                                            cx.open_url(&url);
                                        })
                                        .child("Join"),
                                )
                            })
                            .child(
                                div()
                                    .flex_none()
                                    .mt(px(3.))
                                    .text_size(px(12.))
                                    .text_color(t.text3)
                                    .opacity(0.)
                                    .group_hover(group, |s| s.opacity(1.))
                                    .child("⌕"),
                            )
                    }),
                ),
            )
    }

    fn render_week(&mut self, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if !self.scrolled {
            let max = self.scroll.max_offset().y;
            if self.scroll.bounds().size.height > px(0.) {
                if max > px(0.) {
                    // Stop a little above 8 AM so its hour label, drawn 7 points above the line, is not cut off.
                    self.scroll.set_offset(point(px(0.), -px(8. * HOUR_HEIGHT - 12.).min(max)));
                }
                self.scrolled = true;
            } else {
                window.request_animation_frame();
            }
        }
        let viewport = crate::zoom::unscale(window.viewport_size().width.to_f64() as f32);
        let sidebar = if self.model.read(cx).sidebar_hidden { 0. } else { crate::workspace::SIDEBAR_WIDTH };
        let wide = viewport - sidebar >= AGENDA_MIN_VIEW;
        div()
            .size_full()
            .flex()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .child(self.render_header(t, cx))
                    .child(self.render_day_headers(t))
                    .children(self.render_all_day(t))
                    .child(div().flex_none().h(px(1.)).bg(t.divider))
                    .child(
                        div()
                            .id("calendar-grid")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .child(self.render_grid(t)),
                    ),
            )
            .when(wide, |d| d.child(self.render_agenda(t, cx)))
            .into_any_element()
    }
}

impl Render for CalendarView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx);
        let body = if self.has_any_calendar() { self.render_week(&t, window, cx) } else { self.render_connect(&t, cx) };
        div().size_full().bg(t.page).text_color(t.text).child(body)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::{
        Configuration, Event, MICROSOFT_PUBLIC_CLIENT, Millis, NaiveDate, Provider, agenda_subtitle, all_day_on,
        chip_subtitle, credentials, day_bounds, demo_events, event_prompt, format, google_accounts, hour_label,
        is_weekend, join_link, layout, merge, microsoft_accounts, month_title, next_event_label, range_title, upcoming,
        week_days, week_range, week_start, HOUR_HEIGHT,
    };

    fn ev(title: &str, start: Millis, end: Millis, all_day: bool) -> Event {
        Event {
            id: format!("{title}-{start}"),
            title: title.into(),
            start,
            end,
            all_day,
            calendar: "Work".into(),
            color_hex: "#3B82F6".into(),
            location: None,
            notes: None,
        }
    }

    const H: i64 = 3_600_000;

    fn date(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    #[test]
    fn event_blocks_show_only_whole_lines() {
        use super::ChipFit;
        assert!(ChipFit::for_block(0.5 * HOUR_HEIGHT - 2., 1) == ChipFit::Line);
        assert!(ChipFit::for_block(0.75 * HOUR_HEIGHT - 2., 1) == ChipFit::Line);
        assert!(ChipFit::for_block(HOUR_HEIGHT - 2., 1) == ChipFit::TitleAndTime);
        assert!(ChipFit::for_block(1.5 * HOUR_HEIGHT - 2., 1) == ChipFit::Full);
        assert!(ChipFit::for_block(1.5 * HOUR_HEIGHT - 2., 2) == ChipFit::TitleAndTime);
    }

    #[test]
    fn weeks_start_on_sunday() {
        assert_eq!(week_start(date(2026, 11, 10)), date(2026, 11, 8));
        assert_eq!(week_start(date(2026, 11, 8)), date(2026, 11, 8));
        assert_eq!(week_start(date(2026, 11, 14)), date(2026, 11, 8));
        assert_eq!(week_days(date(2026, 11, 8)).len(), 7);
        assert!(is_weekend(date(2026, 11, 8)) && is_weekend(date(2026, 11, 14)) && !is_weekend(date(2026, 11, 10)));
    }

    #[test]
    fn titles_and_labels() {
        assert_eq!(month_title(date(2026, 11, 8)), "November 2026");
        assert_eq!(range_title(date(2026, 11, 29)), "Nov 29 – Dec 5");
        assert_eq!(hour_label(0), "");
        assert_eq!(hour_label(9), "9 AM");
        assert_eq!(hour_label(12), "12 PM");
        assert_eq!(hour_label(17), "5 PM");
    }

    #[test]
    fn overlapping_events_share_lanes() {
        let (s, e) = day_bounds(date(2026, 11, 10));
        let events = vec![
            ev("C", s + 10 * H, s + 11 * H, false),
            ev("A", s + 9 * H, s + 10 * H, false),
            ev("B", s + 9 * H + H / 2, s + 10 * H + H / 2, false),
            ev("All", s, e, true),
            ev("Tomorrow", e + H, e + 2 * H, false),
        ];
        let placed = layout(&events, s, e);
        assert_eq!(placed.len(), 3);
        let by = |i: usize| placed.iter().find(|p| p.index == i).unwrap();
        assert_eq!((by(1).lane, by(2).lane, by(0).lane), (0, 1, 0));
        assert!(placed.iter().all(|p| p.lanes == 2));
        assert!((by(1).top - 9. * HOUR_HEIGHT).abs() < 0.01);
        assert!((by(1).height - HOUR_HEIGHT).abs() < 0.01);
    }

    #[test]
    fn lanes_are_counted_per_overlapping_cluster() {
        let (s, e) = day_bounds(date(2026, 11, 10));
        let events = vec![
            ev("A", s + 9 * H, s + 10 * H, false),
            ev("B", s + 9 * H, s + 10 * H, false),
            ev("C", s + 9 * H + H / 2, s + 10 * H + H / 2, false),
            ev("Lunch", s + 12 * H, s + 13 * H, false),
            ev("D", s + 15 * H, s + 16 * H, false),
            ev("E", s + 15 * H + H / 2, s + 16 * H + H / 2, false),
        ];
        let placed = layout(&events, s, e);
        let by = |i: usize| placed.iter().find(|p| p.index == i).unwrap();
        assert_eq!((by(0).lanes, by(1).lanes, by(2).lanes), (3, 3, 3));
        assert_eq!((by(3).lane, by(3).lanes), (0, 1));
        assert_eq!((by(4).lane, by(5).lane), (0, 1));
        assert_eq!((by(4).lanes, by(5).lanes), (2, 2));
    }

    #[test]
    fn back_to_back_events_do_not_share_a_cluster() {
        let (s, e) = day_bounds(date(2026, 11, 10));
        let events = vec![
            ev("A", s + 9 * H, s + 11 * H, false),
            ev("B", s + 9 * H, s + 10 * H, false),
            ev("C", s + 11 * H, s + 12 * H, false),
        ];
        let placed = layout(&events, s, e);
        let by = |i: usize| placed.iter().find(|p| p.index == i).unwrap();
        assert_eq!((by(0).lanes, by(1).lanes), (2, 2));
        assert_eq!((by(2).lane, by(2).lanes), (0, 1));
    }

    #[test]
    fn events_crossing_midnight_are_clipped() {
        let (s, e) = day_bounds(date(2026, 11, 10));
        let events = vec![ev("Late", s - H, s + 2 * H, false)];
        let placed = layout(&events, s, e);
        assert_eq!(placed.len(), 1);
        assert!(placed[0].top.abs() < 0.01);
        assert!((placed[0].height - 2. * HOUR_HEIGHT).abs() < 0.01);
    }

    #[test]
    fn all_day_spans_days() {
        let (mon, mon_end) = day_bounds(date(2026, 11, 9));
        let (tue, tue_end) = day_bounds(date(2026, 11, 10));
        let (wed, wed_end) = day_bounds(date(2026, 11, 11));
        let trip = ev("Trip", mon, wed, true);
        assert!(all_day_on(&trip, mon, mon_end));
        assert!(all_day_on(&trip, tue, tue_end));
        assert!(!all_day_on(&trip, wed, wed_end));
        assert!(!all_day_on(&ev("Timed", tue, tue + H, false), tue, tue_end));
    }

    #[test]
    fn merge_drops_remote_duplicates() {
        let local = vec![ev("Standup", 10 * H, 11 * H, false)];
        let remote = vec![
            ev("standup", 10 * H + 30_000, 11 * H, false),
            ev("Review", 9 * H, 10 * H, false),
            ev("Review", 9 * H, 10 * H, false),
        ];
        let merged = merge(local, remote);
        assert_eq!(merged.iter().map(|e| e.title.as_str()).collect::<Vec<_>>(), vec!["Review", "Standup"]);
    }

    #[test]
    fn agenda_and_next_event() {
        let (s, _) = day_bounds(date(2026, 11, 10));
        let events = vec![
            ev("Done", s + 8 * H, s + 9 * H, false),
            ev("Now", s + 9 * H, s + 11 * H, false),
            ev("Later", s + 15 * H, s + 16 * H, false),
        ];
        let now = s + 10 * H;
        assert_eq!(upcoming(&events, now).len(), 2);
        assert_eq!(next_event_label(&events, now).as_deref(), Some("Now"));
        assert_eq!(next_event_label(&events[2..], now), Some(format::time(s + 15 * H)));
        assert_eq!(next_event_label(&events[..1], now), None);
        let mut later = events[2].clone();
        later.location = Some("Room 4".into());
        assert_eq!(agenda_subtitle(&later, now), format!("Today · {} · Room 4", format::time(later.start)));
        let mut tomorrow = later.clone();
        tomorrow.start += 24 * H;
        tomorrow.all_day = true;
        tomorrow.location = None;
        assert_eq!(agenda_subtitle(&tomorrow, now), "Tomorrow · all day");
    }

    #[test]
    fn prompts_and_chip_text() {
        let (s, _) = day_bounds(date(2026, 11, 10));
        let mut e = ev("Design review", s + 14 * H, s + 15 * H, false);
        assert_eq!(chip_subtitle(&e), format::time(e.start));
        e.location = Some("Atlas".into());
        assert_eq!(chip_subtitle(&e), format!("{} · Atlas", format::time(e.start)));
        assert!(event_prompt(&e).starts_with("I have Design review on Tuesday, Nov 10 at "));
        e.all_day = true;
        assert_eq!(chip_subtitle(&e), "All day");
    }

    #[test]
    fn demo_week_is_self_consistent() {
        let week = date(2026, 11, 8);
        let events = demo_events(week);
        let (start, end) = week_range(week);
        assert!(events.iter().all(|e| e.start >= start && e.end <= end && e.end > e.start));
        assert!(events.windows(2).all(|w| w[0].start <= w[1].start));
        assert!(events.iter().any(|e| e.all_day));
        assert!(events.iter().filter_map(join_link).count() >= 2);
        let (mon, mon_end) = day_bounds(date(2026, 11, 9));
        assert!(layout(&events, mon, mon_end).iter().any(|p| p.lanes > 1));
    }

    #[test]
    fn account_hints() {
        let config: Configuration = serde_json::from_str(
            r#"{ "accounts": [
            { "id": "g", "kind": "imap", "label": "G", "address": "a@example.com", "auth": "oauth" },
            { "id": "p", "kind": "imap", "label": "P", "address": "b@example.com", "auth": "password" },
            { "id": "m", "kind": "imap", "label": "M", "address": "c@example.com", "auth": "oauth", "oauthProvider": "Microsoft" }
        ]}"#,
        )
        .unwrap();
        assert_eq!(google_accounts(&config).iter().map(|a| a.id.as_str()).collect::<Vec<_>>(), vec!["g"]);
        assert_eq!(microsoft_accounts(&config).iter().map(|a| a.id.as_str()).collect::<Vec<_>>(), vec!["m"]);
        let ms = credentials(Provider::Microsoft, None, &[]).unwrap();
        assert_eq!(ms.client_id, MICROSOFT_PUBLIC_CLIENT);
        assert!(ms.secret.is_none());
    }
}
