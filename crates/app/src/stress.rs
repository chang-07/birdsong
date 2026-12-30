//! Presses every shortcut from every page, types in every text field, sends random clicks
//! and keys, and opens every conversation of a copied database. Nothing here connects to
//! an account: there are only demo accounts, or none. Run `scripts/stress-headless.sh`.

use ::core::prelude::v1::test;
use std::path::PathBuf;
use std::time::Instant;

use birdsong_core::FeedFilter;

use crate::headless::Stage;
use crate::keymap::{ALL, ShortcutAction as S};
use crate::model::Mode;
use crate::palette::Scope;
use crate::theme::Theme;
use crate::views::View;
use crate::workspace::Shown;

fn start(width: f32, height: f32) -> Stage {
    let home = PathBuf::from(std::env::var("HOME").unwrap());
    assert!(home.join(".birdsong-journey").exists(), "run scripts/stress-headless.sh: HOME must be a throwaway folder");
    let out = std::env::var("BIRDSONG_JOURNEY_DIR").unwrap().into();
    let mut s = Stage::launch(out, width, height);
    s.step();
    s.theme(Theme::dark());
    s
}

fn shown(s: &mut Stage) -> Shown {
    let ws = s.workspace.clone();
    s.cx.update_window(s.window, |_, w, cx| {
        w.refresh();
        w.draw(cx).clear(cx);
        ws.read(cx).shown(w, cx)
    })
    .unwrap()
}

#[derive(Debug, Clone, PartialEq)]
struct Data {
    mode: Mode,
    view: View,
    filter: FeedFilter,
    selected: Option<String>,
    chats: Vec<(String, bool, bool)>,
    outbox_open: bool,
    sidebar_hidden: bool,
}

fn data(s: &mut Stage) -> Data {
    s.model(|m, _| Data {
        mode: m.mode,
        view: m.view,
        filter: m.filter,
        selected: m.selected.clone(),
        chats: {
            let mut all: Vec<_> = [FeedFilter::All, FeedFilter::Archived]
                .into_iter()
                .flat_map(|filter| m.store.feed(&birdsong_core::FeedQuery { filter, limit: 1000, ..Default::default() }).unwrap())
                .map(|i| (i.conversation.id, i.conversation.archived, i.conversation.muted))
                .collect();
            all.sort();
            all.dedup();
            all
        },
        outbox_open: m.outbox_open,
        sidebar_hidden: m.sidebar_hidden,
    })
}

fn sheet(s: &mut Stage) -> &'static str {
    let ui = s.ui.clone();
    s.cx.update(|cx| {
        if crate::settings::is_open(cx) {
            "settings"
        } else if crate::shortcuts::is_open(cx) {
            "shortcuts"
        } else if ui.read(cx).is_open() {
            "accounts"
        } else {
            ""
        }
    })
}

/// Back to the first chat, with nothing open and nothing archived.
fn reset(s: &mut Stage) {
    s.cx.update(crate::settings::close);
    s.cx.update(crate::shortcuts::close);
    s.ui(|a, w, cx| while a.dismiss(w, cx) {});
    let ws = s.workspace.clone();
    s.cx.update_window(s.window, |_, w, cx| ws.update(cx, |ws, cx| ws.type_for_snapshot("", w, cx))).unwrap();
    for _ in 0..3 {
        s.quick("escape");
    }
    s.model(|m, cx| {
        for (id, _) in m.store.feed(&birdsong_core::FeedQuery { filter: FeedFilter::Archived, limit: 100, ..Default::default() }).unwrap().into_iter().map(|i| (i.conversation.id, ())) {
            m.store.set_archived(&id, false).unwrap();
        }
        m.sidebar_hidden = false;
        m.outbox_open = false;
        m.show_view(View::Chats, cx);
    });
    s.step();
    s.tap(420., 88.);
}

/// A place to press a key from.
#[derive(Debug, Clone, Copy, PartialEq)]
enum From {
    List,
    Composer,
    Mail,
    Calendar,
    Ask,
    Search,
    NoSidebar,
}

const PLACES: [From; 7] = [From::List, From::Composer, From::Mail, From::Calendar, From::Ask, From::Search, From::NoSidebar];

fn go(s: &mut Stage, from: From) {
    reset(s);
    match from {
        From::List => {}
        From::Composer => s.tap(800., 728.),
        From::Mail => {
            s.quick("cmd-3");
            s.tap(420., 88.);
        }
        From::Calendar => s.quick("cmd-7"),
        From::Ask => s.quick("cmd-n"),
        From::Search => s.quick("cmd-f"),
        From::NoSidebar => s.model(|m, cx| {
            m.sidebar_hidden = true;
            cx.notify();
        }),
    }
    s.step();
}

fn default_key(a: S) -> Option<&'static str> {
    Some(match a {
        S::NewAsk => "cmd-n",
        S::Palette => "cmd-k",
        S::ChatSwitcher => "cmd-l",
        S::AgentSwitcher => "cmd-p",
        S::Search => "cmd-f",
        S::Shortcuts => "cmd-/",
        S::Settings => "cmd-,",
        S::Accounts => return None,
        S::Approvals => "cmd-5",
        S::NextChat => "cmd-}",
        S::PreviousChat => "cmd-{",
        S::NextSection => "alt-down",
        S::PreviousSection => "alt-up",
        S::ToggleSidebar => "cmd-ctrl-s",
        S::Inbox => "cmd-1",
        S::Chats => "cmd-2",
        S::Mail => "cmd-3",
        S::Assistant => "cmd-4",
        S::Archived => "cmd-6",
        S::Calendar => "cmd-7",
        S::Reply => "cmd-j",
        S::Summarize => "cmd-shift-s",
        S::SuggestReply => "cmd-shift-r",
        S::ToggleRead => "cmd-shift-u",
        S::Archive => "cmd-e",
        S::Mute => "cmd-shift-m",
        S::ZoomIn => "cmd-=",
        S::ZoomOut => "cmd--",
        S::ActualSize => "cmd-0",
    })
}

/// What a key did wrong, if anything.
fn verdict(a: S, from: From, before: &Data, now: &Data, w: &Shown, sheet: &str) -> Result<(), &'static str> {
    let ok = |good: bool, why: &'static str| if good { Ok(()) } else { Err(why) };
    let reading = matches!(from, From::List | From::Composer | From::Mail | From::Search | From::NoSidebar);
    // Only Archive and Mute may change a conversation.
    if !matches!(a, S::Archive | S::Mute) && before.chats != now.chats {
        return Err("changed a conversation");
    }
    match a {
        S::NewAsk | S::Assistant => ok(now.mode == Mode::Assistant && w.focus.iter().any(|f| f == "Input"), "no ask page with its field focused"),
        S::Palette => ok(w.palette == Some(Scope::All), "no palette"),
        S::ChatSwitcher => ok(w.palette == Some(Scope::Chats), "no chat switcher"),
        S::AgentSwitcher => ok(w.palette == Some(Scope::Agent), "no assistant switcher"),
        S::Search => ok(w.search_open && !now.sidebar_hidden && now.mode == Mode::Inbox && w.focus.iter().any(|f| f == "Input"), "search is not open and focused"),
        S::Shortcuts => ok(sheet == "shortcuts", "no shortcuts sheet"),
        S::Settings => ok(sheet == "settings", "no settings"),
        S::Approvals => ok(now.outbox_open, "no drafts sheet"),
        S::ToggleSidebar => ok(now.sidebar_hidden != before.sidebar_hidden, "the sidebar did not change"),
        S::Inbox => ok(now.mode == Mode::Inbox && now.view == View::Inbox && now.filter != FeedFilter::Archived, "not Inbox"),
        S::Chats => ok(now.mode == Mode::Inbox && now.view == View::Chats && now.filter != FeedFilter::Archived, "not Chats"),
        S::Mail => ok(now.mode == Mode::Inbox && now.view == View::Mail && now.filter != FeedFilter::Archived, "not Mail"),
        S::Archived => ok(now.mode == Mode::Inbox && now.filter == FeedFilter::Archived, "not Archive"),
        S::Calendar => ok(now.mode == Mode::Calendar, "not Calendar"),
        S::Reply => ok(!reading || w.focus.iter().any(|f| f == "Composer"), "the message box has no focus"),
        S::NextChat => ok(!reading || now.selected != before.selected, "the selection did not move"),
        S::Archive => {
            let changed = before.chats.iter().zip(&now.chats).filter(|(a, b)| a != b).count();
            ok(if reading { changed == 1 } else { changed == 0 }, "archive changed the wrong number of chats")
        }
        S::Mute => {
            let changed = before.chats.iter().zip(&now.chats).filter(|(a, b)| a != b).count();
            ok(if reading { changed == 1 } else { changed == 0 }, "mute changed the wrong number of chats")
        }
        _ => Ok(()),
    }
}

#[test]
#[ignore = "run scripts/stress-headless.sh"]
fn every_shortcut_from_every_page() {
    let mut s = start(1280., 820.);
    let mut bad = vec![];
    let mut done = 0;
    for from in PLACES {
        for a in ALL {
            let Some(key) = default_key(a) else { continue };
            go(&mut s, from);
            let before = data(&mut s);
            s.quick(key);
            s.step();
            let (now, w, sh) = (data(&mut s), shown(&mut s), sheet(&mut s));
            done += 1;
            if let Err(why) = verdict(a, from, &before, &now, &w, sh) {
                bad.push(format!("{} from {from:?}: {why} (mode {:?}, view {:?}, focus {:?})", a.title(), now.mode, now.view, w.focus));
            }
            if a == S::Mute && before.chats != now.chats {
                s.quick(key);
            }
            s.cx.update(|cx| crate::zoom::choose(1., cx));
        }
    }
    s.quit();
    println!("SHORTCUTS {done} checked, {} wrong", bad.len());
    assert!(bad.is_empty(), "\n{}", bad.join("\n"));
}

/// Letters that are single-key shortcuts must only write text while a field has focus,
/// and must do nothing to the chats behind an open sheet.
#[test]
#[ignore = "run scripts/stress-headless.sh"]
fn typing_never_reaches_the_chats() {
    let mut s = start(1280., 820.);
    let mut bad = vec![];
    let ways: [(&str, &[&'static str]); 14] = [
        ("search", &["cmd-f"]),
        ("search from Mail", &["cmd-3", "cmd-f"]),
        ("search from Calendar", &["cmd-7", "cmd-f"]),
        ("search from Ask", &["cmd-n", "cmd-f"]),
        ("search with the sidebar hidden", &["cmd-ctrl-s", "cmd-f"]),
        ("palette", &["cmd-k"]),
        ("chat switcher", &["cmd-l"]),
        ("assistant switcher", &["cmd-p"]),
        ("message box", &["cmd-j"]),
        ("mail reply", &["cmd-3", "cmd-j"]),
        ("ask", &["cmd-n"]),
        ("settings", &["cmd-,"]),
        ("shortcuts", &["cmd-/"]),
        ("drafts", &["cmd-5"]),
    ];
    for (name, keys) in ways {
        reset(&mut s);
        for k in keys {
            s.quick(k);
        }
        s.step();
        let before = data(&mut s);
        s.type_fast("jkre ee jk");
        s.step();
        let now = data(&mut s);
        let w = shown(&mut s);
        if before.chats != now.chats {
            bad.push(format!("{name}: typing archived or muted a chat"));
        }
        if before.selected != now.selected {
            bad.push(format!("{name}: typing moved the selection"));
        }
        let text = if name.starts_with("search") { Some(&w.search) } else if name == "message box" || name == "mail reply" { Some(&w.composer) } else { None };
        if let Some(text) = text
            && text != "jkre ee jk"
        {
            bad.push(format!("{name}: the field holds {text:?}, focus {:?}", w.focus));
        }
    }
    // The setup forms.
    reset(&mut s);
    for choice in [None, Some(crate::setup::Choice::Gmail), Some(crate::setup::Choice::Icloud), Some(crate::setup::Choice::OtherEmail), Some(crate::setup::Choice::Telegram), Some(crate::setup::Choice::Slack), Some(crate::setup::Choice::Beeper)] {
        s.ui(|a, w, cx| a.open_setup(choice, w, cx));
        s.step();
        let before = data(&mut s);
        s.type_fast("jkre ee jk");
        s.shot(&format!("setup-{}", choice.map_or("list", |c| c.key())));
        if before.chats != data(&mut s).chats {
            bad.push(format!("setup {:?}: typing archived a chat", choice.map(|c| c.key())));
        }
        s.quick("escape");
        if sheet(&mut s) == "accounts" {
            s.quick("escape");
        }
        if sheet(&mut s) == "accounts" {
            bad.push(format!("setup {:?}: Escape does not close it", choice.map(|c| c.key())));
            reset(&mut s);
        }
    }
    s.quit();
    assert!(bad.is_empty(), "\n{}", bad.join("\n"));
}

/// Escape closes each sheet, and the shortcuts work after that.
#[test]
#[ignore = "run scripts/stress-headless.sh"]
fn escape_closes_each_sheet() {
    let mut s = start(1280., 820.);
    let mut bad = vec![];
    for key in ["cmd-k", "cmd-l", "cmd-p", "cmd-f", "cmd-/", "cmd-,", "cmd-5"] {
        for from in PLACES {
            go(&mut s, from);
            s.quick(key);
            s.quick("escape");
            s.step();
            let (w, d, sh) = (shown(&mut s), data(&mut s), sheet(&mut s));
            if w.palette.is_some() || d.outbox_open || !sh.is_empty() || (key == "cmd-f" && w.search_open) {
                bad.push(format!("{key} from {from:?}: Escape left {:?} {sh} drafts={} search={}", w.palette, d.outbox_open, w.search_open));
            }
            s.quick("cmd-1");
            let d = data(&mut s);
            if d.mode != Mode::Inbox || d.view != View::Inbox {
                bad.push(format!("{key} from {from:?}: shortcuts are dead after Escape (focus {:?})", w.focus));
            }
        }
    }
    s.quit();
    assert!(bad.is_empty(), "\n{}", bad.join("\n"));
}

/// With a sheet over the page, no shortcut and no click may change or select a chat behind
/// it, and no shortcut may open a page that the sheet hides.
#[test]
#[ignore = "run scripts/stress-headless.sh"]
fn sheets_protect_the_page_behind() {
    let mut s = start(1280., 820.);
    let mut bad = vec![];
    let sheets: [&str; 9] = ["cmd-k", "cmd-5", "cmd-/", "cmd-,", "accounts", "setup", "slack", "gmail", "welcome"];
    let open = |s: &mut Stage, sheet: &'static str| {
        reset(s);
        match sheet {
            "accounts" => s.ui(|a, w, cx| a.open_accounts(w, cx)),
            "setup" => s.ui(|a, w, cx| a.open_setup(None, w, cx)),
            "slack" => s.ui(|a, w, cx| a.open_setup(Some(crate::setup::Choice::Slack), w, cx)),
            "gmail" => s.ui(|a, w, cx| a.open_setup(Some(crate::setup::Choice::Gmail), w, cx)),
            "welcome" => s.ui(|a, w, cx| a.show_onboarding(crate::onboarding::WELCOME, w, cx)),
            key => s.quick(key),
        }
        s.step();
    };
    for name in sheets {
        for a in ALL {
            let Some(key) = default_key(a) else { continue };
            open(&mut s, name);
            let before = data(&mut s);
            s.quick(key);
            s.step();
            let (now, w, sh) = (data(&mut s), shown(&mut s), sheet(&mut s));
            if before.chats != now.chats {
                bad.push(format!("{} over {name}: changed a chat", a.title()));
            }
            let covered = !sh.is_empty() || now.outbox_open;
            if covered && w.palette.is_some() {
                bad.push(format!("{} over {name}: the palette opened under the sheet", a.title()));
            }
            if !sh.is_empty() && now.outbox_open {
                bad.push(format!("{} over {name}: two sheets show", a.title()));
            }
            if sh == "accounts" && (before.mode != now.mode || before.view != now.view || before.filter != now.filter) {
                bad.push(format!("{} over {name}: the page changed behind the sheet", a.title()));
            }
            if sh == "accounts" && w.focus.iter().any(|f| f == "ConversationList" || f == "Composer") {
                bad.push(format!("{} over {name}: focus is behind the sheet ({:?})", a.title(), w.focus));
            }
            s.cx.update(|cx| crate::zoom::choose(1., cx));
            if name == "welcome" {
                s.ui(|a, w, cx| a.finish_onboarding(w, cx));
            }
        }
        // Clicks on the rows and the archive button behind it.
        for (x, y) in [(420., 88.), (420., 140.), (420., 195.), (1222., 32.), (60., 118.), (60., 243.)] {
            // This point is on a result in the palette.
            if name == "cmd-k" && y == 195. {
                continue;
            }
            open(&mut s, name);
            let before = data(&mut s);
            s.tap(x, y);
            s.step();
            let now = data(&mut s);
            if before.chats != now.chats || before.selected != now.selected || before.view != now.view || before.filter != now.filter {
                bad.push(format!("a click at {x},{y} went through {name}"));
            }
            if name == "welcome" {
                s.ui(|a, w, cx| a.finish_onboarding(w, cx));
            }
        }
    }
    s.quit();
    assert!(bad.is_empty(), "\n{}", bad.join("\n"));
}

/// Random clicks and keys, for crashes. The same seed gives the same run.
#[test]
#[ignore = "run scripts/stress-headless.sh"]
fn random_use_does_not_crash() {
    let seed: u64 = std::env::var("BIRDSONG_SEED").ok().and_then(|s| s.parse().ok()).unwrap_or(1);
    let events: usize = std::env::var("BIRDSONG_EVENTS").ok().and_then(|s| s.parse().ok()).unwrap_or(3000);
    let (width, height) = if seed.is_multiple_of(2) { (860., 520.) } else { (1280., 820.) };
    let mut s = start(width, height);
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut next = move |n: u64| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x % n
    };
    const KEYS: [&str; 38] = [
        "cmd-1", "cmd-2", "cmd-3", "cmd-4", "cmd-5", "cmd-6", "cmd-7", "cmd-k", "cmd-l", "cmd-p", "cmd-f", "cmd-/", "cmd-j", "cmd-e", "cmd-n",
        "cmd-shift-u", "cmd-shift-m", "cmd-ctrl-s", "cmd-=", "cmd--", "cmd-0", "cmd-}", "cmd-{", "alt-up", "alt-down", "escape", "enter", "tab",
        "shift-tab", "up", "down", "left", "right", "j", "k", "e", "r", "backspace",
    ];
    let mut trail: Vec<String> = vec![];
    for i in 0..events {
        let what = match next(10) {
            0..=4 => {
                let (px, py) = (next(width as u64) as f32, next(height as u64) as f32);
                s.tap(px, py);
                format!("click {px},{py}")
            }
            5..=7 => {
                let k = KEYS[next(KEYS.len() as u64) as usize];
                s.quick(k);
                k.to_string()
            }
            8 => {
                let text = ["hey there", ":smile", "@me ", "/what is new", "é 你好 👋", "a very long message that keeps going and going so it wraps"][next(6) as usize];
                s.type_fast(text);
                format!("type {text}")
            }
            _ => {
                let (px, py, dy) = (next(width as u64) as f32, next(height as u64) as f32, next(1200) as f32 - 600.);
                s.scroll(px, py, dy);
                format!("scroll {px},{py} {dy}")
            }
        };
        trail.push(what);
        if i % 40 == 0 {
            s.step();
        }
        // Pages with switches and prompts that act on this Mac, not on the test folder.
        if !sheet(&mut s).is_empty() {
            s.cx.update(crate::settings::close);
            s.cx.update(crate::shortcuts::close);
            s.ui(|a, w, cx| while a.dismiss(w, cx) {});
        }
        if s.model(|m, _| m.mode == Mode::Calendar) && !crate::calendar::demo_mode() {
            s.quick("cmd-2");
        }
        if std::env::var_os("BIRDSONG_TRAIL").is_some() {
            println!("{i}: {}", trail.last().unwrap());
        }
    }
    s.step();
    s.shot(&format!("random-{seed}"));
    s.quit();
    println!("RANDOM seed {seed}: {events} events");
}

/// Opens every conversation of a copied database, with no account connected.
#[test]
#[ignore = "run scripts/stress-headless.sh"]
fn every_conversation_opens() {
    let mut s = start(1280., 820.);
    let accounts = {
        let ui = s.ui.clone();
        s.cx.update(|cx| ui.read(cx).book.accounts().len())
    };
    assert_eq!(accounts, 0, "the copy must have no accounts, so nothing connects");
    let ids: Vec<(String, String)> = s.model(|m, _| {
        [FeedFilter::All, FeedFilter::Archived]
            .into_iter()
            .flat_map(|filter| m.store.feed(&birdsong_core::FeedQuery { filter, limit: 100_000, ..Default::default() }).unwrap())
            .map(|i| (i.conversation.id, format!("{:?}", i.conversation.kind)))
            .collect()
    });
    // What a list row must never show. Only counts are printed: the text is private.
    let rough = s.model(|m, _| {
        let all = m.store.feed(&birdsong_core::FeedQuery { limit: 100_000, ..Default::default() }).unwrap();
        all.iter()
            .filter(|i| {
                let title = crate::sources::SourceInfo::of_item(i).title;
                let line = crate::format::preview_line(&i.preview_sender, i.last_outbound, &title, &i.preview);
                let mail = i.conversation.kind == birdsong_core::AccountKind::Email;
                title.trim().is_empty() || title.starts_with('!') && title.contains(':') || line.contains("discordgo_") || line.contains("urn:")
                    || mail && ["&nbsp;", "&amp;", "</", "font-family:", "!important", "<!--"].iter().any(|x| line.contains(x))
            })
            .inspect(|i| {
                if std::env::var_os("BIRDSONG_ROUGH").is_some() {
                    println!("ROUGH {:?} | {}", i.conversation.kind, i.preview);
                }
            })
            .count()
    });
    println!("ROUGH rows: {rough}");
    let mut times = vec![];
    let shots: usize = std::env::var("BIRDSONG_SHOTS").ok().and_then(|s| s.parse().ok()).unwrap_or(0);
    for (n, (id, kind)) in ids.iter().enumerate() {
        let began = Instant::now();
        s.model(|m, cx| m.open_conversation(id, cx));
        let mut open = false;
        for _ in 0..400 {
            s.cx.run_until_parked();
            shown(&mut s);
            open = s.model(|m, _| m.thread.as_ref().is_some_and(|(c, _)| &c.id == id));
            if open {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        shown(&mut s);
        times.push((began.elapsed().as_millis(), n, kind.clone()));
        assert!(open, "conversation {n} ({kind}) did not open");
        if shots > 0 && n % (ids.len() / shots).max(1) == 0 {
            s.shot(&format!("real-{n:04}"));
        }
    }
    for v in View::ALL {
        s.model(|m, cx| m.show_view(v, cx));
        s.shot(&format!("real-view-{}", v.name().to_lowercase()));
    }
    times.sort();
    let at = |p: usize| times[(times.len() - 1) * p / 100].0;
    println!("OPENED {} conversations: median {} ms, 95% {} ms, slowest {:?}", times.len(), at(50), at(95), times.last());
    s.quit();
}

/// Waits for the assistant with the real clock: Claude takes seconds, not frames.
fn answer(s: &mut Stage, done: impl Fn(&mut Stage) -> bool) -> f32 {
    let began = Instant::now();
    while began.elapsed().as_secs() < 150 {
        s.step();
        std::thread::sleep(std::time::Duration::from_millis(100));
        if done(s) {
            break;
        }
    }
    began.elapsed().as_secs_f32()
}

fn last_turn(s: &mut Stage) -> (bool, bool, Vec<String>, String) {
    s.model(|m, cx| {
        let a = m.assistant.read(cx);
        let t = a.turns.last();
        (a.running, t.is_some_and(|t| t.failed), t.map_or(vec![], |t| t.tools.clone()), t.map_or(String::new(), |t| t.text.clone()))
    })
}

/// A question, a draft, a summary and a suggested reply, with a real Claude and sample
/// data. `BIRDSONG_CLAUDE` names the program to use.
#[test]
#[ignore = "uses a real Claude login"]
fn a_real_assistant_answers() {
    let mut s = start(1280., 820.);
    let model = s.model.clone();
    s.cx.update(|cx| crate::assistant::ask(&model, "Which chats have unread messages? One line.", cx));
    let t = answer(&mut s, |s| !last_turn(s).0);
    println!("QUESTION {t:.1}s {:?}", last_turn(&mut s));
    s.shot("assistant-question");
    if last_turn(&mut s).1 {
        s.quit();
        return;
    }
    s.cx.update(|cx| crate::assistant::ask(&model, "Draft a message to the Engineering chat: 'on my way'.", cx));
    let t = answer(&mut s, |s| !last_turn(s).0);
    println!("DRAFT {t:.1}s {:?}; {} waiting", last_turn(&mut s), s.model(|m, _| m.pending_outbox().count()));
    s.quick("cmd-5");
    s.shot("assistant-drafts");
    reset(&mut s);
    let id = s.model(|m, _| m.items.iter().find(|i| i.conversation.title.contains("Design")).unwrap().conversation.id.clone());
    s.model(|m, cx| m.open_conversation(&id, cx));
    s.step();
    s.quick("cmd-shift-s");
    let t = answer(&mut s, |s| s.model(|m, cx| !matches!(m.assistant.read(cx).summaries.get(&id), None | Some(crate::assistant::InlineSummary::Loading))));
    println!("SUMMARY {t:.1}s");
    s.shot("assistant-summary");
    s.quick("cmd-shift-r");
    s.step();
    let t = answer(&mut s, |s| !last_turn(s).0);
    println!("REPLY {t:.1}s {:?}", s.model(|m, _| m.pending_outbox().map(|o| (o.conversation_title.clone(), o.body.clone())).collect::<Vec<_>>()));
    s.shot("assistant-reply");
    s.quit();
}
