use std::sync::Once;

use chrono::{DateTime, FixedOffset, NaiveDate, TimeZone, Utc};

unsafe extern "C" {
    fn tzset();
}

static INIT: Once = Once::new();

fn init() {
    INIT.call_once(|| unsafe { tzset() });
}

pub fn offset_secs(ts: i64) -> i32 {
    init();
    let t = ts as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let ok = unsafe { !libc::localtime_r(&t, &mut tm).is_null() };
    if ok { i32::try_from(tm.tm_gmtoff).unwrap_or(0) } else { 0 }
}

pub fn local(ms: i64) -> Option<DateTime<FixedOffset>> {
    let off = FixedOffset::east_opt(offset_secs(ms.div_euclid(1000)))?;
    Utc.timestamp_millis_opt(ms).single().map(|d| d.with_timezone(&off))
}

pub fn midnight(date: NaiveDate) -> Option<i64> {
    use chrono::Datelike;
    init();
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    tm.tm_year = date.year() - 1900;
    tm.tm_mon = i32::try_from(date.month0()).ok()?;
    tm.tm_mday = i32::try_from(date.day()).ok()?;
    tm.tm_isdst = -1;
    let t = unsafe { libc::mktime(&mut tm) };
    if t == -1 { None } else { Some(t.saturating_mul(1000)) }
}
