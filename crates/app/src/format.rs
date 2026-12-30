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

pub fn day(ms: i64) -> Option<i32> {
    local(ms).map(|t| t.date_naive().num_days_from_ce())
}

/// Characters that reorder text on screen without being visible: the bidi embeddings,
/// overrides and isolates, the left-to-right and right-to-left marks, and the Arabic
/// letter mark. A sender can use them to make `invoice\u{202E}fdp.command` show as
/// "invoicednammoc.pdf".
pub fn is_bidi_control(c: char) -> bool {
    matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200E}' | '\u{200F}' | '\u{061C}')
}

/// A name from someone else (a file name, a contact, a sender), made safe to show:
/// bidi control characters are removed, so the text shows in the order it is stored.
/// It borrows when there is nothing to remove.
pub fn display_name(name: &str) -> std::borrow::Cow<'_, str> {
    if name.chars().any(is_bidi_control) {
        std::borrow::Cow::Owned(name.chars().filter(|c| !is_bidi_control(*c)).collect())
    } else {
        std::borrow::Cow::Borrowed(name)
    }
}

/// A list row's second line: who wrote it, then the text. The sender is left out when
/// the row's title already names them, or when the network gave an id and no name.
pub fn preview_line(sender: &str, outbound: bool, title: &str, text: &str) -> String {
    if outbound {
        return format!("You: {text}");
    }
    let name = display_name(sender);
    let name = name.trim();
    // A Matrix id, as in "@sam:example.org": the part before the server is the readable one.
    let name = name.strip_prefix('@').and_then(|n| n.split_once(':')).map_or(name, |(local, _)| local);
    if name.is_empty() || name.starts_with("urn:") || name == display_name(title).trim() {
        return text.to_string();
    }
    format!("{name}: {text}")
}

#[cfg(test)]
mod tests {
    use ::core::prelude::v1::test;

    use super::{display_name, preview_line};

    #[test]
    fn preview_names_the_sender_only_when_it_helps() {
        assert_eq!(preview_line("me", true, "Han Han", "hurry up"), "You: hurry up");
        assert_eq!(preview_line("@sam:beeper.com", true, "ella", "ok"), "You: ok");
        assert_eq!(preview_line("Han Han", false, "Han Han", "Ok"), "Ok");
        assert_eq!(preview_line("aarnav", false, "Trip", "lets see"), "aarnav: lets see");
        assert_eq!(preview_line("@sam:beeper.com", false, "Trip", "ok"), "sam: ok");
        assert_eq!(preview_line("urn:biz:6e67a89b", false, "Poke", "Hi"), "Hi");
        assert_eq!(preview_line("", false, "News", "Hi"), "Hi");
    }

    #[test]
    fn display_name_removes_bidi_controls() {
        assert_eq!(display_name("invoice\u{202E}fdp.command"), "invoicefdp.command");
        let all = "a\u{202A}\u{202B}\u{202C}\u{202D}\u{202E}\u{2066}\u{2067}\u{2068}\u{2069}\u{200E}\u{200F}\u{061C}b";
        assert_eq!(display_name(all), "ab");
    }

    #[test]
    fn display_name_keeps_normal_text() {
        for name in ["Report.pdf", "Zoë Müller", "محمد", "שלום", "李雷", "👋 team", "a\u{200D}b"] {
            assert!(matches!(display_name(name), std::borrow::Cow::Borrowed(_)), "{name}");
            assert_eq!(display_name(name), name);
        }
    }
}
