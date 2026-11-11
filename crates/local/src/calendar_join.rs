use crate::calendar::Event;

const HOSTS: &[(&str, &str)] = &[
    ("zoom.us", "Zoom"),
    ("zoom.com", "Zoom"),
    ("zoomgov.com", "Zoom"),
    ("meet.google.com", "Google Meet"),
    ("teams.microsoft.com", "Teams"),
    ("teams.live.com", "Teams"),
    ("webex.com", "Webex"),
    ("whereby.com", "Whereby"),
    ("around.co", "Around"),
    ("meet.jit.si", "Jitsi"),
    ("chime.aws", "Chime"),
    ("gotomeeting.com", "GoTo"),
    ("facetime.apple.com", "FaceTime"),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JoinLink {
    pub url: String,
    pub service: &'static str,
}

fn service(url: &url::Url) -> Option<&'static str> {
    let host = url.host_str()?.to_ascii_lowercase();
    HOSTS.iter().find(|(h, _)| host == *h || host.ends_with(&format!(".{h}"))).map(|(_, name)| *name)
}

fn urls(text: &str) -> impl Iterator<Item = url::Url> + '_ {
    text.match_indices("https://").filter_map(move |(i, _)| {
        let rest = text.get(i..)?;
        let end = rest
            .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\'' | ')' | ']' | '}' | '|'))
            .unwrap_or(rest.len());
        let raw = rest.get(..end)?.trim_end_matches(['.', ',', ';', ':']);
        url::Url::parse(raw).ok()
    })
}

pub fn find_join_link(texts: &[Option<&str>]) -> Option<JoinLink> {
    texts
        .iter()
        .flatten()
        .flat_map(|t| urls(t))
        .find_map(|u| service(&u).map(|s| JoinLink { url: u.to_string(), service: s }))
}

pub fn join_link(event: &Event) -> Option<JoinLink> {
    find_join_link(&[event.location.as_deref(), event.notes.as_deref()])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(location: Option<&str>, notes: Option<&str>) -> Event {
        Event {
            id: "e".into(),
            title: "Sync".into(),
            start: 0,
            end: 1,
            all_day: false,
            calendar: "Work".into(),
            color_hex: "#3B82F6".into(),
            location: location.map(str::to_string),
            notes: notes.map(str::to_string),
        }
    }

    #[test]
    fn finds_zoom_in_location() {
        let link = join_link(&event(Some("https://example.zoom.us/j/123456789?pwd=abc"), None)).unwrap();
        assert_eq!(link.service, "Zoom");
        assert_eq!(link.url, "https://example.zoom.us/j/123456789?pwd=abc");
    }

    #[test]
    fn finds_meet_in_notes_with_punctuation() {
        let notes = "Agenda below.\nJoin: <https://meet.google.com/abc-defg-hij>.\nThanks";
        let link = join_link(&event(Some("Room 4"), Some(notes))).unwrap();
        assert_eq!(link.service, "Google Meet");
        assert_eq!(link.url, "https://meet.google.com/abc-defg-hij");
    }

    #[test]
    fn location_wins_over_notes() {
        let link = join_link(&event(
            Some("Teams https://teams.microsoft.com/l/meetup-join/19%3ameeting"),
            Some("https://meet.google.com/zzz-zzzz-zzz"),
        ))
        .unwrap();
        assert_eq!(link.service, "Teams");
    }

    #[test]
    fn ignores_ordinary_links_and_lookalikes() {
        assert_eq!(join_link(&event(Some("https://example.com/agenda"), Some("http://zoom.us/j/1"))), None);
        assert_eq!(join_link(&event(Some("https://notzoom.us/j/1"), None)), None);
        assert_eq!(join_link(&event(None, None)), None);
    }

    #[test]
    fn trims_trailing_sentence_punctuation() {
        let link = join_link(&event(None, Some("Call at https://whereby.com/team-room, see you."))).unwrap();
        assert_eq!(link.url, "https://whereby.com/team-room");
    }
}
