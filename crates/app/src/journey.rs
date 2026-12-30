//! Uses the app as a new user does, over several starts: onboarding, Full Disk Access
//! turning on, macOS restarting the app, the first chats, daily use, and a broken
//! config file. Each part is one start in its own process, with real clicks and keys on
//! a window that draws to memory. `scripts/journey-headless.sh` runs them in order.

use ::core::prelude::v1::test;
use std::path::PathBuf;
use std::process::Command;
use std::time::Instant;

use birdsong_core::{AccountConfig, ConfigKind, Space, paths};

use crate::headless::Stage;
use crate::model::Mode;
use crate::theme::Theme;

const MESSAGES: &str = include_str!("../../local/src/imessage/fixture.rs");

/// Starts the app in the throwaway home folder the script made, and says how long the
/// first frame took.
fn start() -> Stage {
    let home = PathBuf::from(std::env::var("HOME").unwrap());
    assert!(home.join(".birdsong-journey").exists(), "run scripts/journey-headless.sh: HOME must be a throwaway folder");
    assert!(paths::support_dir().starts_with(&home));
    let out = std::env::var("BIRDSONG_JOURNEY_DIR").unwrap().into();
    let began = Instant::now();
    let mut s = Stage::launch(out, 1280., 820.);
    s.cx.update_window(s.window, |_, w, cx| w.draw(cx).clear(cx)).unwrap();
    println!("STARTUP first frame after {} ms", began.elapsed().as_millis());
    s.settle();
    s.theme(Theme::dark());
    s
}

fn step(s: &mut Stage) -> Option<usize> {
    let ui = s.ui.clone();
    s.cx.update(|cx| ui.read(cx).onboarding.as_ref().map(|o| o.step))
}

fn kinds(s: &mut Stage) -> Vec<ConfigKind> {
    let ui = s.ui.clone();
    s.cx.update(|cx| ui.read(cx).book.accounts().iter().map(|a| a.kind).collect())
}

/// Messages data as it looks once Full Disk Access is on: one contact, three messages.
fn messages_become_readable() {
    let dir = PathBuf::from(std::env::var("HOME").unwrap()).join("Library/Messages");
    std::fs::create_dir_all(&dir).unwrap();
    let start = MESSAGES.find("CREATE TABLE handle").unwrap();
    let schema = MESSAGES.get(start..).and_then(|s| s.split('"').next()).unwrap();
    let now = (chrono::Utc::now().timestamp() - 978_307_200) * 1_000_000_000;
    let rows = format!(
        "INSERT INTO handle (id, service) VALUES ('+14165550123', 'iMessage');
         INSERT INTO chat (guid, chat_identifier, service_name) VALUES ('iMessage;-;+14165550123', '+14165550123', 'iMessage');
         INSERT INTO chat_handle_join VALUES (1, 1);
         INSERT INTO message (guid, text, handle_id, date, is_from_me, is_read) VALUES
           ('m1', 'are you coming tonight?', 1, {}, 0, 1), ('m2', 'yes, 8ish', 1, {}, 1, 1), ('m3', 'bring the speaker please', 1, {}, 0, 0);
         INSERT INTO chat_message_join SELECT 1, ROWID, date FROM message;",
        now - 600_000_000_000,
        now - 500_000_000_000,
        now - 60_000_000_000
    );
    let done = Command::new("/usr/bin/sqlite3").arg(dir.join("chat.db")).arg(format!("{schema}\n{rows}")).status().unwrap();
    assert!(done.success());
}

#[test]
#[ignore = "run scripts/journey-headless.sh"]
fn part_1_first_start() {
    let mut s = start();
    assert_eq!(step(&mut s), Some(crate::onboarding::WELCOME));
    s.shot("1-welcome");
    s.click(640., 503.);
    assert_eq!(step(&mut s), Some(crate::onboarding::ACCESS), "Get started");
    s.shot("1-access-off");
    s.click(400., 752.);
    assert_eq!(step(&mut s), Some(crate::onboarding::CONNECT), "Skip");
    s.shot("1-connect-empty");
    s.click(352., 752.);
    assert_eq!(step(&mut s), Some(crate::onboarding::ACCESS), "Back");
    assert!(kinds(&mut s).is_empty());

    // The user turns the switch on in System Settings.
    messages_become_readable();
    for _ in 0..20 {
        s.settle();
        if !kinds(&mut s).is_empty() {
            break;
        }
    }
    assert_eq!(kinds(&mut s), [ConfigKind::Imessage], "Messages connects without a click");
    s.shot("1-access-on");
    // macOS quits the app here ("Quit & Reopen"), before onboarding is finished.
    s.quit();
}

#[test]
#[ignore = "run scripts/journey-headless.sh"]
fn part_2_reopened_by_macos() {
    let mut s = start();
    assert_eq!(step(&mut s), Some(crate::onboarding::CONNECT), "goes on from Connect");
    assert_eq!(kinds(&mut s), [ConfigKind::Imessage]);
    s.shot("2-connect-resumed");
    s.click(860., 752.);
    assert_eq!(step(&mut s), Some(crate::onboarding::FINISH), "Continue");
    s.shot("2-finish");
    s.click(860., 752.);
    assert_eq!(step(&mut s), None, "Open Birdsong");
    s.key("cmd-1");
    s.shot("2-inbox-first");
    s.key("cmd-2");
    let titles = s.model(|m, _| m.items.iter().map(|i| i.preview.clone()).collect::<Vec<_>>());
    assert!(titles.iter().any(|p| p.contains("bring the speaker")), "{titles:?}");
    s.select_first();
    s.shot("2-first-chat");
    s.quit();
}

fn demo(id: &str, label: &str, address: &str, presents_as: &str) -> AccountConfig {
    serde_json::from_value(serde_json::json!({"id": id, "kind": "demo", "label": label, "address": address, "presentsAs": presents_as})).unwrap()
}

#[test]
#[ignore = "run scripts/journey-headless.sh"]
fn part_3_daily_use() {
    let mut s = start();
    assert_eq!(step(&mut s), None, "onboarding shows once");
    // Two more accounts, as after a sign-in.
    s.ui(|a, _, cx| {
        a.add_account(demo("demo-mail", "Work Mail", "you@demo.example", "email"), cx);
        a.add_account(demo("demo-chat", "Team Chat", "@you:demo.omnibox", "matrix"), cx);
        a.set_space("demo-chat", Space::Work, cx);
    });
    s.key("cmd-1");
    s.shot("3-inbox");
    s.click(191., 52.);
    assert_eq!(s.model(|m, _| m.space), Some(Space::Work), "Work");
    s.key("cmd-2");
    assert!(s.model(|m, _| m.items.iter().all(|i| i.conversation.account_id != "imessage-local") && !m.items.is_empty()));
    s.shot("3-work-chats");

    // Read a chat and answer it.
    s.click(420., 88.);
    let id = s.model(|m, _| m.selected.clone()).unwrap();
    s.click(800., 728.);
    s.write("Looks good, shipping it today");
    s.shot("3-typing");
    s.key("enter");
    let sent = s.model(|m, _| m.store.conversation_tail(&id, 5).unwrap().unwrap().1);
    assert!(sent.iter().any(|m| m.outbound && m.body == "Looks good, shipping it today"), "{sent:?}");
    s.shot("3-sent");

    // Archive it, find it in Archive, put it back.
    s.key("cmd-e");
    assert!(s.model(|m, _| !m.items.iter().any(|i| i.conversation.id == id)), "archived chats leave the list");
    s.key("cmd-6");
    assert!(s.model(|m, _| m.items.iter().any(|i| i.conversation.id == id)), "and show in Archive");
    s.shot("3-archive");

    s.click(47., 52.);
    assert_eq!(s.model(|m, _| m.space), None, "All");
    s.key("cmd-3");
    s.select_first();
    s.shot("3-mail");
    s.key("cmd-f");
    s.write("speaker");
    s.settle();
    let (search, hits) = s.model(|m, _| (m.search.clone(), m.hits.len()));
    assert_eq!(search, "speaker", "typing goes into the search field");
    assert!(hits > 0);
    s.shot("3-search");
    s.key("escape");
    s.key("escape");
    s.key("cmd-k");
    s.write("engine");
    s.shot("3-palette");
    s.key("enter");
    let open = s.model(|m, _| m.selected_conversation().map(|c| c.title.clone()));
    assert_eq!(open.as_deref(), Some("Engineering"), "the palette opens the chat");
    s.key("cmd-7");
    assert!(s.model(|m, _| m.mode == Mode::Calendar));
    s.shot("3-calendar");
    s.key("cmd-n");
    assert!(s.model(|m, _| m.mode == Mode::Assistant));
    s.shot("3-ask");
    s.key("cmd-5");
    s.shot("3-drafts");
    s.key("escape");
    s.key("cmd-,");
    s.shot("3-settings");
    s.key("escape");
    s.quit();
}

#[test]
#[ignore = "run scripts/journey-headless.sh"]
fn part_4_next_day() {
    let mut s = start();
    assert_eq!(step(&mut s), None);
    assert_eq!(kinds(&mut s), [ConfigKind::Imessage, ConfigKind::Demo, ConfigKind::Demo]);
    s.key("cmd-6");
    let kept = s.model(|m, _| m.items.iter().any(|i| i.preview.contains("shipping it today")));
    assert!(kept, "the sent message and the archive survive a restart");
    s.shot("4-archive-after-restart");
    s.theme(Theme::light());
    s.key("cmd-2");
    s.select_first();
    s.shot("4-chats-light");
    s.quit();
}

#[test]
#[ignore = "run scripts/journey-headless.sh"]
fn part_5_broken_config() {
    std::fs::write(paths::config(), "{\"accounts\": [").unwrap();
    let mut s = start();
    assert!(s.model(|m, _| m.error.is_some()), "the user is told");
    s.shot("5-broken-config");
    assert_eq!(std::fs::read_to_string(paths::config()).unwrap(), "{\"accounts\": [", "the file is left as it was");
    s.quit();
}
