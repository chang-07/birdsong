use chrono::{DateTime, Datelike, Local, TimeZone};

fn local(ms: i64) -> Option<DateTime<Local>> {
    Local.timestamp_millis_opt(ms).single()
}

pub fn inbox_label(ms: i64) -> String {
    let Some(t) = local(ms) else { return String::new() };
    let now = Local::now();
    if t.date_naive() == now.date_naive() {
        return t.format("%-I:%M %p").to_string();
    }
    let days = (now.date_naive() - t.date_naive()).num_days();
    if (0..7).contains(&days) {
        return t.format("%a").to_string();
    }
    if t.year() == now.year() { t.format("%b %-d").to_string() } else { t.format("%b %-d, %Y").to_string() }
}

pub fn time(ms: i64) -> String {
    local(ms).map(|t| t.format("%-I:%M %p").to_string()).unwrap_or_default()
}

pub fn full(ms: i64) -> String {
    local(ms).map(|t| t.format("%b %-d, %Y at %-I:%M %p").to_string()).unwrap_or_default()
}

pub fn day_heading(ms: i64) -> String {
    let Some(t) = local(ms) else { return String::new() };
    let now = Local::now();
    let days = (now.date_naive() - t.date_naive()).num_days();
    match days {
        0 => "Today".into(),
        1 => "Yesterday".into(),
        2..=6 => t.format("%A").to_string(),
        _ if t.year() == now.year() => t.format("%A, %B %-d").to_string(),
        _ => t.format("%B %-d, %Y").to_string(),
    }
}

pub fn same_day(a: i64, b: i64) -> bool {
    match (local(a), local(b)) {
        (Some(x), Some(y)) => x.date_naive() == y.date_naive(),
        _ => false,
    }
}
