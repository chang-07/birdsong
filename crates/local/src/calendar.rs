use std::ops::Range;

use birdsong_core::Millis;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Event {
    pub id: String,
    pub title: String,
    pub start: Millis,
    pub end: Millis,
    pub all_day: bool,
    pub calendar: String,
    pub color_hex: String,
    pub location: Option<String>,
    pub notes: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CalendarAccess {
    Granted,
    Denied,
    NotDetermined,
}

pub const UNTITLED: &str = "(untitled)";
pub const FALLBACK_COLOR: &str = "#8A8A8A";

pub fn event_id(identifier: Option<&str>, start_unix_seconds: f64) -> String {
    let ident = identifier.map(str::to_string).unwrap_or_else(|| uuid::Uuid::new_v4().hyphenated().to_string().to_uppercase());
    let secs = if start_unix_seconds.is_finite() { start_unix_seconds as i64 } else { 0 };
    format!("{ident}@{secs}")
}

pub fn hex_rgb(r: f64, g: f64, b: f64) -> String {
    let c = |v: f64| if v.is_finite() { (v * 255.0).clamp(0.0, 255.0) as u8 } else { 0 };
    format!("#{:02X}{:02X}{:02X}", c(r), c(g), c(b))
}

pub fn sort_events(events: &mut [Event]) {
    events.sort_by_key(|e| e.start);
}

#[cfg(target_os = "macos")]
mod mac {
    use std::sync::Arc;
    use std::time::Duration;

    use block2::RcBlock;
    use objc2::rc::{Retained, autoreleasepool};
    use objc2::runtime::Bool;
    use objc2::{msg_send, sel};
    use objc2_app_kit::{NSColor, NSColorSpace};
    use objc2_event_kit::{EKAuthorizationStatus, EKCalendar, EKEntityType, EKEvent, EKEventStore};
    use objc2_foundation::{NSDate, NSError, NSObjectProtocol, NSString};
    use parking_lot::Mutex;

    use super::*;

    pub fn access() -> CalendarAccess {
        let status = unsafe { EKEventStore::authorizationStatusForEntityType(EKEntityType::Event) };
        if status == EKAuthorizationStatus::FullAccess {
            CalendarAccess::Granted
        } else if status == EKAuthorizationStatus::NotDetermined {
            CalendarAccess::NotDetermined
        } else {
            CalendarAccess::Denied
        }
    }

    fn string(s: Option<Retained<NSString>>) -> Option<String> {
        s.map(|s| s.to_string())
    }

    fn color_hex(calendar: Option<&EKCalendar>) -> String {
        let Some(cal) = calendar else { return FALLBACK_COLOR.into() };
        let color: Option<Retained<NSColor>> = unsafe { msg_send![cal, color] };
        let Some(color) = color else { return FALLBACK_COLOR.into() };
        let space = NSColorSpace::sRGBColorSpace();
        match color.colorUsingColorSpace(&space) {
            Some(c) => hex_rgb(c.redComponent(), c.greenComponent(), c.blueComponent()),
            None => FALLBACK_COLOR.into(),
        }
    }

    fn convert(e: &EKEvent) -> Option<Event> {
        let start: Option<Retained<NSDate>> = unsafe { msg_send![e, startDate] };
        let end: Option<Retained<NSDate>> = unsafe { msg_send![e, endDate] };
        let start = start?.timeIntervalSince1970();
        let end = end.map(|d| d.timeIntervalSince1970()).unwrap_or(start);
        let ident: Option<Retained<NSString>> = unsafe { msg_send![e, eventIdentifier] };
        let title: Option<Retained<NSString>> = unsafe { msg_send![e, title] };
        let location: Option<Retained<NSString>> = unsafe { msg_send![e, location] };
        let notes: Option<Retained<NSString>> = unsafe { msg_send![e, notes] };
        let calendar: Option<Retained<EKCalendar>> = unsafe { msg_send![e, calendar] };
        let cal_title: Option<Retained<NSString>> = calendar.as_deref().and_then(|c| unsafe { msg_send![c, title] });
        let all_day: bool = unsafe { msg_send![e, isAllDay] };
        let ms = |s: f64| if s.is_finite() { (s * 1000.0).round() as i64 } else { 0 };
        Some(Event {
            id: event_id(string(ident).as_deref(), start),
            title: string(title).unwrap_or_else(|| UNTITLED.into()),
            start: ms(start),
            end: ms(end),
            all_day,
            calendar: string(cal_title).unwrap_or_default(),
            color_hex: color_hex(calendar.as_deref()),
            location: string(location),
            notes: string(notes),
        })
    }

    pub fn events(range: Range<Millis>) -> Vec<Event> {
        if range.end <= range.start || access() != CalendarAccess::Granted {
            return Vec::new();
        }
        autoreleasepool(|_| {
            let store = unsafe { EKEventStore::new() };
            let start = NSDate::dateWithTimeIntervalSince1970(range.start as f64 / 1000.0);
            let end = NSDate::dateWithTimeIntervalSince1970(range.end as f64 / 1000.0);
            let predicate = unsafe { store.predicateForEventsWithStartDate_endDate_calendars(&start, &end, None) };
            let found = unsafe { store.eventsMatchingPredicate(&predicate) };
            let mut out: Vec<Event> = found.iter().filter_map(|e| convert(&e)).collect();
            sort_events(&mut out);
            out
        })
    }

    pub fn request_access_blocking(timeout: Duration) -> bool {
        let (tx, rx) = std::sync::mpsc::channel::<bool>();
        let slot = Arc::new(Mutex::new(Some(tx)));
        let store = unsafe { EKEventStore::new() };
        let completion = RcBlock::new(move |granted: Bool, _error: *mut NSError| {
            if let Some(tx) = slot.lock().take() {
                let _ = tx.send(granted.as_bool());
            }
        });
        let ptr = (&*completion as *const block2::DynBlock<dyn Fn(Bool, *mut NSError)>).cast_mut();
        if store.respondsToSelector(sel!(requestFullAccessToEventsWithCompletion:)) {
            unsafe { store.requestFullAccessToEventsWithCompletion(ptr) };
        } else {
            #[allow(deprecated)]
            unsafe {
                store.requestAccessToEntityType_completion(EKEntityType::Event, ptr)
            };
        }
        let granted = rx.recv_timeout(timeout).unwrap_or(false);
        drop(store);
        granted
    }
}

#[cfg(target_os = "macos")]
pub use mac::{access, events, request_access_blocking};

#[cfg(target_os = "macos")]
pub async fn request_access() -> bool {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let spawned = std::thread::Builder::new().name("eventkit-access".into()).spawn(move || {
        let granted = objc2::rc::autoreleasepool(|_| request_access_blocking(std::time::Duration::from_secs(600)));
        let _ = tx.send(granted);
    });
    if spawned.is_err() {
        return false;
    }
    rx.await.unwrap_or(false)
}

#[cfg(not(target_os = "macos"))]
pub fn access() -> CalendarAccess {
    CalendarAccess::Denied
}

#[cfg(not(target_os = "macos"))]
pub fn events(_range: Range<Millis>) -> Vec<Event> {
    Vec::new()
}

#[cfg(not(target_os = "macos"))]
pub async fn request_access() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_match_swift_format() {
        assert_eq!(event_id(Some("ABC:123"), 1_700_000_000.9), "ABC:123@1700000000");
        assert_eq!(event_id(Some("x"), -1.5), "x@-1");
        assert_eq!(event_id(Some("x"), f64::NAN), "x@0");
        let generated = event_id(None, 5.0);
        assert!(generated.ends_with("@5") && generated.len() == 38);
    }

    #[test]
    fn hex_truncates_like_swift() {
        assert_eq!(hex_rgb(1.0, 0.5, 0.0), "#FF7F00");
        assert_eq!(hex_rgb(0.2, 0.4, 0.6), "#336699");
        assert_eq!(hex_rgb(-0.1, 1.2, f64::NAN), "#00FF00");
    }

    #[test]
    fn empty_range_returns_nothing() {
        assert!(events(10..10).is_empty());
        let (hi, lo) = (10, 5);
        assert!(events(hi..lo).is_empty());
    }
}
