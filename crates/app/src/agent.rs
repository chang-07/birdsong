use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use birdsong_core::{AccountKind, Draft, Message, OutboxStatus, Store, now_millis, text};
use gpui_kit::*;
use regex::Regex;

use crate::model::{Mode, Model, ModelEvent};

actions!(agent, [ToggleAutoDraft, ToggleOpenAtLogin]);

const DEBOUNCE: Duration = Duration::from_secs(45);
const MAX_PER_HOUR: usize = 20;
const DEFAULTS_KEY: &str = "agent.autoDraft";

static CODE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?i)(code|verification|passcode|one-time|otp|2fa|login)\D{0,40}\d{4,8}|\d{4,8}\D{0,40}(code|verification|passcode)").ok());

static FORCED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(feature = "snapshot")]
pub fn force_for_probe() {
    FORCED.store(true, std::sync::atomic::Ordering::Relaxed);
}

fn forced() -> bool {
    FORCED.load(std::sync::atomic::Ordering::Relaxed)
}

fn debounce() -> Duration {
    if forced() { Duration::from_secs(2) } else { DEBOUNCE }
}

#[derive(Default)]
struct AgentState {
    enabled: bool,
    due: HashMap<String, Instant>,
    queue: VecDeque<String>,
    running: bool,
    runs: VecDeque<Instant>,
}

impl Global for AgentState {}

pub fn looks_like_code(body: &str) -> bool {
    CODE.as_ref().is_some_and(|r| r.is_match(body))
}

/// How the transcript marks the user's own messages.
const ME: &str = "Me";

pub fn transcript(msgs: &[Message]) -> String {
    let start = msgs.len().saturating_sub(25);
    msgs.iter()
        .skip(start)
        .map(|m| {
            let who = if m.outbound { ME } else { m.sender_name.as_str() };
            let when = chrono::DateTime::from_timestamp_millis(m.sent_at)
                .map(|d| d.with_timezone(&chrono::Local).format("%a %-I:%M %p").to_string())
                .unwrap_or_default();
            let body: String = text::plain(&m.body).chars().take(600).collect();
            let body = if body.trim().is_empty() && !m.attachments.is_empty() { "[attachment]".into() } else { body };
            format!("[{when}] {who}: {body}")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn prompt(title: &str, network: &str, transcript: &str) -> String {
    prompt_for(&crate::assistant::owner_or("the user"), title, network, transcript)
}

/// `user` is the user's first name, or "the user" when the app doesn't know it.
fn prompt_for(user: &str, title: &str, network: &str, transcript: &str) -> String {
    format!(
        "You help {user} triage messages. Below are the latest messages in the {network} chat \"{title}\", oldest first; lines from {user} are marked \"{ME}\".\n\n\
         {transcript}\n\n\
         Does {user} owe a reply to the most recent messages? Yes if someone asked {user} something, asked them to do something, is making plans with them, \
         or is waiting on them. No for FYIs, reactions, jokes or group chatter not aimed at {user}, automated or marketing messages, verification codes, \
         or anything {user} already answered.\n\
         Also answer No if a real reply needs something only {user} knows and the chat doesn't show: whether they're free, what they think, \
         what happened, a plan, a promise, a name or a number. Don't paper over that with a vague or made-up answer; {user} will write those themselves.\n\
         If yes, write the reply {user} would send, using only what this chat already says: short, in {user}'s voice and register from this chat \
         (casual and lowercase if they write that way), no greeting or sign-off unless they use them, no new facts, people, times or commitments. \
         Answer with exactly one line and nothing else:\n\
         REPLY: <the message text>\n\
         or\n\
         NO_REPLY: <a few words why>"
    )
}

pub fn parse_reply(out: &str) -> Option<String> {
    let line = out.lines().map(str::trim).rev().find(|l| l.starts_with("REPLY:") || l.starts_with("NO_REPLY:"))?;
    let body = line.strip_prefix("REPLY:")?.trim().trim_matches('"').trim();
    (!body.is_empty() && body.chars().count() <= 1000).then(|| body.to_string())
}

/// Auto-draft sends message text to Anthropic through Claude Code, so it stays off until the user turns it on.
const DEFAULT_ENABLED: bool = false;

pub fn install(model: &Entity<Model>, cx: &mut App) {
    cx.set_global(AgentState { enabled: load().unwrap_or(DEFAULT_ENABLED), ..Default::default() });
    let m = model.clone();
    cx.on_action(move |_: &ToggleAutoDraft, cx| {
        let on = !enabled(cx);
        set_enabled(on, cx);
        toast(&m, if on { "Auto-drafting is on" } else { "Auto-drafting is off" }, cx);
    });
    let m = model.clone();
    cx.on_action(move |_: &ToggleOpenAtLogin, cx| {
        let on = !crate::background::open_at_login();
        let msg = match crate::background::set_open_at_login(on) {
            Ok(()) if on => "Birdsong will open at login".to_string(),
            Ok(()) => "Birdsong won't open at login".to_string(),
            Err(e) => format!("Couldn't change open at login: {e}"),
        };
        toast(&m, &msg, cx);
    });
}

/// Turns auto-draft on or off and saves the choice.
pub fn set_enabled(on: bool, cx: &mut App) {
    if !cx.has_global::<AgentState>() {
        return;
    }
    cx.update_global::<AgentState, _>(|s, _| {
        s.enabled = on;
        if !on {
            s.due.clear();
            s.queue.clear();
        }
    });
    save(on);
}

pub fn enabled(cx: &App) -> bool {
    cx.try_global::<AgentState>().is_some_and(|s| s.enabled)
}

fn toast(model: &Entity<Model>, text: &str, cx: &mut App) {
    let text = text.to_string();
    model.update(cx, |_, cx| cx.emit(ModelEvent::Toast(text)));
}

pub fn delivered(store: &Arc<Store>, ids: Vec<String>, cx: &mut App) {
    if ids.is_empty() || !enabled(cx) || !(crate::notify::enabled() || forced()) {
        return;
    }
    let store = store.clone();
    let task = cx.background_executor().spawn(async move {
        let now = now_millis();
        let mut seen = HashSet::new();
        ids.into_iter()
            .filter(|id| seen.insert(id.clone()))
            .filter_map(|id| {
                let (conv, msgs) = store.conversation_tail(&id, 1).ok().flatten()?;
                let last = msgs.last()?;
                if conv.kind == AccountKind::Email || crate::companion::is_companion(&conv.account_id) || looks_like_code(&last.body) {
                    return None;
                }
                crate::notify::banner_for(&conv, last, now).map(|_| conv.id)
            })
            .collect::<Vec<_>>()
    });
    cx.spawn(async move |cx: &mut AsyncApp| {
        let ids = task.await;
        for id in ids {
            cx.update(|cx| schedule(id, cx));
        }
    })
    .detach();
}

pub(crate) fn schedule(id: String, cx: &mut App) {
    cx.update_global::<AgentState, _>(|s, _| {
        s.due.insert(id.clone(), Instant::now() + debounce());
    });
    cx.spawn(async move |cx: &mut AsyncApp| {
        cx.background_executor().timer(debounce() + Duration::from_millis(500)).await;
        cx.update(|cx| fire(&id, cx));
    })
    .detach();
}

fn fire(id: &str, cx: &mut App) {
    let ready = cx.update_global::<AgentState, _>(|s, _| match s.due.get(id) {
        Some(at) if *at <= Instant::now() => {
            s.due.remove(id);
            if !s.queue.iter().any(|q| q == id) {
                s.queue.push_back(id.to_string());
            }
            true
        }
        _ => false,
    });
    if ready {
        next(cx);
    }
}

fn next(cx: &mut App) {
    let Some(model) = crate::background::model(cx) else { return };
    let picked = cx.update_global::<AgentState, _>(|s, _| {
        if s.running || !s.enabled {
            return None;
        }
        let hour_ago = Instant::now().checked_sub(Duration::from_secs(3600));
        while s.runs.front().is_some_and(|t| hour_ago.is_some_and(|h| *t < h)) {
            s.runs.pop_front();
        }
        if s.runs.len() >= MAX_PER_HOUR {
            s.queue.clear();
            return None;
        }
        let id = s.queue.pop_front()?;
        s.running = true;
        s.runs.push_back(Instant::now());
        Some(id)
    });
    let Some(id) = picked else { return };
    let m = model.read(cx);
    let viewing = crate::notify::app_active() && m.mode == Mode::Inbox && m.selected.as_deref() == Some(id.as_str());
    let store = m.store.clone();
    let info = m.items.iter().find(|i| i.conversation.id == id).map(crate::sources::SourceInfo::of_item);
    let title = info.as_ref().map(|i| i.title.clone());
    let network = info.map_or_else(|| "chat".to_string(), |i| i.name);
    if viewing {
        finish(None, cx);
        return;
    }
    let task = cx.background_executor().spawn(async move { run(&store, &id, title, network) });
    cx.spawn(async move |cx: &mut AsyncApp| {
        let drafted = task.await;
        cx.update(|cx| finish(drafted, cx));
    })
    .detach();
}

fn run(store: &Store, id: &str, title: Option<String>, network: String) -> Option<(String, String)> {
    let (conv, msgs) = store.conversation_tail(id, 25).ok().flatten()?;
    let last = msgs.last()?;
    if last.outbound || last.read {
        return None;
    }
    let _ = store.delete_stale_auto_drafts(crate::model::editing_draft().as_deref());
    let has_pending = store
        .outbox(Some(OutboxStatus::Pending))
        .ok()
        .is_some_and(|items| items.iter().any(|i| i.conversation_id == conv.id));
    if has_pending {
        return None;
    }
    let title = title.unwrap_or_else(|| conv.title.clone());
    let out = match crate::assistant::run_plain(&prompt(&title, &network, &transcript(&msgs))) {
        Ok(out) => out,
        Err(e) => {
            tracing::warn!("auto-draft {} failed: {e}", conv.id);
            return None;
        }
    };
    let body = parse_reply(&out)?;
    let fresh = store.conversation_tail(id, 1).ok().flatten().and_then(|(_, m)| m.last().map(|l| (l.outbound, l.read)));
    if fresh.is_some_and(|(outbound, read)| outbound || read) {
        return None;
    }
    store
        .enqueue_draft(&Draft {
            account_id: conv.account_id.clone(),
            conversation_id: conv.id.clone(),
            conversation_external_id: conv.external_id.clone(),
            conversation_title: title.clone(),
            network: Some(network),
            body: body.clone(),
            created_by: "auto-draft".into(),
            envelope: None,
        })
        .ok()?;
    Some((title, body))
}

fn finish(drafted: Option<(String, String)>, cx: &mut App) {
    cx.update_global::<AgentState, _>(|s, _| s.running = false);
    if let Some((title, body)) = drafted {
        crate::notify::post_text(&format!("draft-{}", now_millis()), &format!("Drafted a reply to {title}"), "Waiting in Drafts", &body);
        if let Some(model) = crate::background::model(cx) {
            model.update(cx, |m, cx| m.load_outbox(cx));
        }
    }
    next(cx);
}

#[cfg(target_os = "macos")]
fn load() -> Option<bool> {
    use objc2_foundation::{NSString, NSUserDefaults};
    let d = NSUserDefaults::standardUserDefaults();
    let key = NSString::from_str(DEFAULTS_KEY);
    d.objectForKey(&key).map(|_| d.boolForKey(&key))
}

#[cfg(target_os = "macos")]
fn save(on: bool) {
    use objc2_foundation::{NSString, NSUserDefaults};
    NSUserDefaults::standardUserDefaults().setBool_forKey(on, &NSString::from_str(DEFAULTS_KEY));
}

#[cfg(not(target_os = "macos"))]
fn load() -> Option<bool> {
    let _ = DEFAULTS_KEY;
    None
}

#[cfg(not(target_os = "macos"))]
fn save(_: bool) {}

#[cfg(test)]
mod tests {
    use super::{DEFAULT_ENABLED, looks_like_code, parse_reply, prompt, prompt_for};

    #[test]
    fn auto_draft_is_off_by_default() {
        const { assert!(!DEFAULT_ENABLED) };
    }

    #[test]
    fn codes_are_skipped() {
        assert!(looks_like_code("Your verification code is 482913"));
        assert!(looks_like_code("G-552310 is your Google code"));
        assert!(!looks_like_code("see you at 7 tomorrow?"));
        assert!(!looks_like_code("call me at 4165550134"));
    }

    #[test]
    fn prompt_carries_the_transcript() {
        let p = prompt("Design crit", "WhatsApp", "[Tue 3:00 PM] Mei: free thursday?");
        assert!(p.contains("WhatsApp chat \"Design crit\""));
        assert!(p.contains("Mei: free thursday?"));
        assert!(p.contains("NO_REPLY:"));
        let p = prompt_for("Ana", "Design crit", "WhatsApp", "");
        assert!(p.starts_with("You help Ana triage messages."));
        assert!(p.contains("lines from Ana are marked \"Me\"") && !p.contains("Chang"));
    }

    #[test]
    fn replies_are_parsed_strictly() {
        assert_eq!(parse_reply("REPLY: yeah thursday works"), Some("yeah thursday works".into()));
        assert_eq!(parse_reply("thinking...\nREPLY: \"sure, 3pm?\""), Some("sure, 3pm?".into()));
        assert_eq!(parse_reply("NO_REPLY: just an fyi"), None);
        assert_eq!(parse_reply("REPLY:   "), None);
        assert_eq!(parse_reply("here is a reply: hi"), None);
    }

    #[test]
    #[ignore]
    fn live_drafts_only_what_the_chat_supports() {
        let run = |t: &str| {
            let out = crate::assistant::run_plain(&prompt("Mei Lin", "WhatsApp", t)).unwrap_or_default();
            eprintln!("---\n{t}\n=> {out}");
            out
        };
        let out = run("[Tue 2:58 PM] Me: link to the mock is figma.example/abc\n[Tue 3:40 PM] Mei: wait where was the mock again?");
        assert!(parse_reply(&out).is_some_and(|r| r.contains("figma.example/abc")), "{out}");
        let out = run("[Tue 3:01 PM] Mei: fyi the mock is in figma now\n[Tue 3:02 PM] Me: nice thanks\n[Tue 3:02 PM] Mei: 👍");
        assert!(out.contains("NO_REPLY"), "{out}");
        let out = run("[Tue 3:01 PM] Mei: are you free thursday afternoon to go through it?");
        assert!(out.contains("NO_REPLY"), "{out}");
        let out = run("[Tue 3:01 PM] Mei: how did the call with the vendor go?");
        assert!(out.contains("NO_REPLY"), "{out}");
    }
}
