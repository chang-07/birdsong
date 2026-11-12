#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing, clippy::panic)]

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use birdsong_core::{Account, AccountKind, Connector, Context, EngineEvent, Store};
use tokio::sync::mpsc::unbounded_channel;

use super::fixture::{Fixture, Msg, NS};
use super::*;
use crate::avatars::AvatarDirectory;
use crate::typedstream::encode_for_test;

fn names() -> ContactBook {
    let mut m = HashMap::new();
    m.insert("5550100001".to_string(), "Test Alpha".to_string());
    m.insert("beta@fixture.example".to_string(), "Test Beta".to_string());
    ContactBook::from_names(m)
}

struct World {
    _dir: tempfile::TempDir,
    path: PathBuf,
    fx: Fixture,
}

fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat.db");
    let fx = Fixture::create(&path);
    let alpha = fx.handle("+15550100001");
    let beta = fx.handle("beta@fixture.example");
    let gamma = fx.handle("+15550109999");
    let c1 = fx.chat("iMessage;-;+15550100001", "+15550100001", None, &[alpha]);
    let c2 = fx.chat("iMessage;+;chat000111", "chat000111", Some("Fixture Group"), &[beta, gamma]);
    let c3 = fx.chat("SMS;-;12345", "12345", Some(""), &[]);
    fx.message(c1, Msg { guid: "G-1", text: Some("hello from alpha"), handle: alpha, date: 700_000_000 * NS, ..Default::default() });
    fx.message(c1, Msg { guid: "G-2", text: Some("reply from me"), date: 700_000_100 * NS, from_me: true, ..Default::default() });
    fx.message(
        c1,
        Msg {
            guid: "G-3",
            attributed: Some(encode_for_test("decoded \u{FFFC}body  ")),
            handle: alpha,
            date: 700_000_200 * NS,
            ..Default::default()
        },
    );
    fx.message(c1, Msg { guid: "G-EMPTY", text: Some(" \u{FFFC} "), handle: alpha, date: 700_000_250 * NS, ..Default::default() });
    fx.message(
        c1,
        Msg { guid: "G-CORRUPT", attributed: Some(b"NSString+\x7fshort".to_vec()), handle: alpha, date: 700_000_260 * NS, ..Default::default() },
    );
    let pic = fx.message(c2, Msg { guid: "G-4", handle: beta, date: 700_000_300 * NS, read: true, ..Default::default() });
    fx.attach(pic, Some("~/Library/Messages/Attachments/ab/pic one.jpg"), Some("pic one.jpg"), Some("image/jpeg"), 1234);
    fx.message(c2, Msg { guid: "G-5", text: Some("group lunch plans"), handle: gamma, date: 700_000_400 * NS, ..Default::default() });
    fx.message(
        c2,
        Msg {
            guid: "T-1",
            text: Some("Loved a message"),
            handle: gamma,
            date: 700_000_500 * NS,
            assoc: Some(("p:0/G-5", 2000, None)),
            ..Default::default()
        },
    );
    fx.message(
        c2,
        Msg { guid: "T-2", from_me: true, date: 700_000_510 * NS, assoc: Some(("p:0/G-5", 2001, None)), ..Default::default() },
    );
    fx.message(c3, Msg { guid: "G-6", text: Some("Your code is 000000"), date: 1_000, ..Default::default() });
    World { _dir: dir, path, fx }
}

#[test]
fn apple_dates() {
    assert_eq!(apple_date_millis(0), 978_307_200_000);
    assert_eq!(apple_date_millis(700_000_000), 1_678_307_200_000);
    assert_eq!(apple_date_millis(700_000_000 * NS), 1_678_307_200_000);
    assert_eq!(apple_date_millis(700_000_000 * NS + 500_000_000), 1_678_307_200_500);
    assert_eq!(apple_date_millis(-5), 978_307_195_000);
    let _ = apple_date_millis(i64::MAX);
    let _ = apple_date_millis(i64::MIN);
}

#[test]
fn tapback_mapping() {
    assert_eq!(tapback_emoji(2000, "").as_deref(), Some("❤️"));
    assert_eq!(tapback_emoji(3001, "").as_deref(), Some("👍"));
    assert_eq!(tapback_emoji(2005, "").as_deref(), Some("❓"));
    assert_eq!(tapback_emoji(2006, "🦀").as_deref(), Some("🦀"));
    assert_eq!(tapback_emoji(2006, ""), None);
    assert_eq!(tapback_emoji(2007, ""), None);
    assert_eq!(tapback_target("p:0/ABC-DEF"), "ABC-DEF");
    assert_eq!(tapback_target("bp:ABC-DEF"), "bp:ABC-DEF");
    assert_eq!(tapback_target(""), "");
}

#[test]
fn reads_chats() {
    let w = world();
    let r = Reader::with_contacts(&w.path, names());
    let chats = r.chats(40).unwrap();
    let guids: Vec<_> = chats.iter().map(|c| c.guid.as_str()).collect();
    assert_eq!(guids, ["iMessage;+;chat000111", "iMessage;-;+15550100001", "SMS;-;12345"]);
    assert_eq!(chats[0].title, "Fixture Group");
    assert_eq!(chats[0].participants, ["beta@fixture.example", "+15550109999"]);
    assert_eq!(chats[0].unread, 2);
    assert_eq!(chats[1].title, "Test Alpha");
    assert_eq!(chats[1].unread, 4);
    assert_eq!(chats[1].last_activity, apple_date_millis(700_000_260 * NS));
    assert_eq!(chats[2].title, "12345");
    assert_eq!(r.chats(1).unwrap().len(), 1);
    assert_eq!(r.chat("SMS;-;12345").unwrap().unwrap().service, "iMessage");
    assert!(r.chat("missing").unwrap().is_none());
}

#[test]
fn reads_messages() {
    let w = world();
    let r = Reader::with_contacts(&w.path, names());
    let items = r.messages("iMessage;-;+15550100001", 30, 0).unwrap();
    let guids: Vec<_> = items.iter().map(|i| i.guid.as_str()).collect();
    assert_eq!(guids, ["G-1", "G-2", "G-3"]);
    assert_eq!(items[0].sender, "+15550100001");
    assert_eq!(items[0].sender_name, "Test Alpha");
    assert!(!items[0].read);
    assert_eq!(items[1].sender, "me");
    assert_eq!(items[1].sender_name, "me");
    assert!(items[1].read && items[1].from_me);
    assert_eq!(items[2].text, "decoded body");
    assert_eq!(items[2].date, 1_678_307_400_000);

    let after = r.messages("iMessage;-;+15550100001", 30, items[0].row_id).unwrap();
    assert_eq!(after.len(), 2);
    let newest = r.messages("iMessage;-;+15550100001", 4, 0).unwrap();
    assert_eq!(newest.iter().map(|i| i.guid.as_str()).collect::<Vec<_>>(), ["G-2", "G-3"]);

    let group = r.messages("iMessage;+;chat000111", 30, 0).unwrap();
    assert_eq!(group.len(), 2);
    let pic = &group[0];
    assert_eq!(pic.text, "");
    assert_eq!(pic.attachments.len(), 1);
    let a = &pic.attachments[0];
    assert_eq!(a.filename, "pic one.jpg");
    assert_eq!(a.mime_type, "image/jpeg");
    assert_eq!(a.size, 1234);
    let home = dirs::home_dir().unwrap();
    let expected = url::Url::from_file_path(home.join("Library/Messages/Attachments/ab/pic one.jpg")).unwrap();
    assert_eq!(a.url.as_deref(), Some(expected.as_str()));
    assert!(a.url.as_deref().unwrap().contains("pic%20one.jpg"));
    assert_eq!(group[1].sender_name, "+15550109999");
}

#[test]
fn reads_tapbacks() {
    let w = world();
    let r = Reader::with_contacts(&w.path, names());
    let t = r.tapbacks("iMessage;+;chat000111", 0).unwrap();
    assert_eq!(t.len(), 2);
    assert_eq!(t[0].target, "G-5");
    assert_eq!(t[0].actor, "+15550109999");
    assert_eq!(t[1].actor, "me");
    assert!(r.tapbacks("iMessage;+;chat000111", t[1].row_id).unwrap().is_empty());
}

#[test]
fn null_and_odd_columns_do_not_crash() {
    let w = world();
    w.fx.db
        .execute_batch(
            "INSERT INTO chat (guid, chat_identifier, service_name, display_name) VALUES ('odd', NULL, NULL, NULL);
             INSERT INTO message (guid, text, attributedBody, handle_id, date, is_from_me, is_read, associated_message_type)
               VALUES ('odd-1', NULL, X'00', 999, NULL, NULL, NULL, 0);
             INSERT INTO message (guid, text, handle_id, date, is_from_me, is_read, associated_message_type)
               VALUES ('odd-2', 'text in odd chat', 999, 'garbage', 1, 0, 0);
             INSERT INTO chat_message_join (chat_id, message_id) SELECT c.ROWID, m.ROWID FROM chat c, message m
               WHERE c.guid = 'odd' AND m.guid IN ('odd-1', 'odd-2');",
        )
        .unwrap();
    let r = Reader::with_contacts(&w.path, names());
    let chats = r.chats(40).unwrap();
    let odd = chats.iter().find(|c| c.guid == "odd").unwrap();
    assert_eq!(odd.title, "");
    let items = r.messages("odd", 30, 0).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].guid, "odd-2");
    assert!(items[0].from_me);
}

#[test]
fn search_matches_text_attributed_and_senders() {
    let w = world();
    let r = Reader::with_contacts(&w.path, names());
    let hits = r.search("LUNCH group", 20).unwrap();
    assert_eq!(hits.iter().map(|h| h.guid.as_str()).collect::<Vec<_>>(), ["G-5"]);
    assert_eq!(hits[0].chat_guid, "iMessage;+;chat000111");

    let decoded = r.search("decoded", 20).unwrap();
    assert_eq!(decoded.iter().map(|h| h.guid.as_str()).collect::<Vec<_>>(), ["G-3"]);

    let by_sender = r.search("test alpha", 20).unwrap();
    let guids: Vec<_> = by_sender.iter().map(|h| h.guid.as_str()).collect();
    assert_eq!(guids, ["G-3", "G-1"]);

    assert!(r.search("   ", 20).unwrap().is_empty());
    assert_eq!(r.search("alpha", 1).unwrap().len(), 1);
}

#[test]
fn search_key_is_first_longest_term() {
    assert_eq!(super::longest_first(&["ab".into(), "cd".into()]).as_deref(), Some("ab"));
    assert_eq!(super::longest_first(&["a".into(), "bcd".into(), "efg".into()]).as_deref(), Some("bcd"));
    assert_eq!(super::capitalize_first("élan"), "Élan");
}

#[test]
fn missing_database_is_a_clear_error() {
    let dir = tempfile::tempdir().unwrap();
    let r = Reader::with_contacts(dir.path().join("chat.db"), names());
    let e = r.chats(10).unwrap_err().to_string();
    assert!(e.contains("no Messages database"), "{e}");
    assert!(!has_access_at(&dir.path().join("chat.db")));
}

#[test]
fn unreadable_database_mentions_full_disk_access() {
    use std::os::unix::fs::PermissionsExt;
    let w = world();
    std::fs::set_permissions(&w.path, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::File::open(&w.path).is_ok() {
        return;
    }
    let r = Reader::with_contacts(&w.path, names());
    let e = r.chats(10).unwrap_err().to_string();
    assert!(e.contains("Full Disk Access"), "{e}");
    assert!(r.search("x", 5).is_err());
    std::fs::set_permissions(&w.path, std::fs::Permissions::from_mode(0o644)).unwrap();
}

fn account() -> Account {
    Account {
        id: "imessage-local".into(),
        kind: AccountKind::Matrix,
        label: "iMessage".into(),
        self_handle: "me@icloud.example".into(),
        color_hex: "#4DAB6D".into(),
    }
}

fn harness() -> (Arc<Store>, Context, tokio::sync::mpsc::UnboundedReceiver<EngineEvent>) {
    let store = Arc::new(Store::in_memory().unwrap());
    store.upsert_account(&account()).unwrap();
    let (tx, rx) = unbounded_channel();
    let ctx = Context::new(store.clone(), &account(), tx);
    (store, ctx, rx)
}

#[tokio::test]
async fn connector_sync_pins_ids_and_keys() {
    let w = world();
    let avatars = Arc::new(AvatarDirectory::new(w.path.with_file_name("avatars")));
    let mut photos = names();
    let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0];
    jpeg.extend(std::iter::repeat_n(3u8, 100));
    photos.photos.insert("5550100001".into(), jpeg);
    let c = IMessageConnector::for_tests(account(), Reader::with_contacts(&w.path, photos), avatars.clone());
    let (store, ctx, _rx) = harness();
    assert_eq!(c.sync_once(&ctx, 40).await.unwrap(), 6);

    let conv = store.conversation_by_external("imessage-local", "iMessage;-;+15550100001").unwrap().unwrap();
    assert_eq!(conv.id, Store::identifier(&["imessage-local", "iMessage;-;+15550100001"]));
    assert_eq!(conv.title, "iMessage · Test Alpha");
    assert!(conv.participants.contains(&"me@icloud.example".to_string()));
    assert!(conv.participants.contains(&"+15550100001".to_string()));
    let (_, msgs) = store.conversation(&conv.id).unwrap().unwrap();
    let ext: Vec<_> = msgs.iter().map(|m| m.external_id.as_str()).collect();
    assert_eq!(ext, ["G-1", "G-2", "G-3"]);
    let mine = msgs.iter().find(|m| m.external_id == "G-2").unwrap();
    assert_eq!(mine.sender_handle, "me@icloud.example");
    assert_eq!(mine.sender_name, "me");
    assert!(mine.outbound);

    let group = store.conversation_by_external("imessage-local", "iMessage;+;chat000111").unwrap().unwrap();
    assert_eq!(group.title, "iMessage · Fixture Group");
    let (_, gm) = store.conversation(&group.id).unwrap().unwrap();
    let lunch = gm.iter().find(|m| m.external_id == "G-5").unwrap();
    assert_eq!(lunch.reactions, ["❤️", "👍"]);
    assert_eq!(gm.iter().find(|m| m.external_id == "G-4").unwrap().attachments.len(), 1);

    assert!(avatars.image("+15550100001").is_some());
    assert!(avatars.image("iMessage;-;+15550100001").is_some());

    assert_eq!(c.sync_once(&ctx, 20).await.unwrap(), 0);
    w.fx.message(1, Msg { guid: "G-7", text: Some("another one"), handle: 1, date: 700_001_000 * NS, ..Default::default() });
    w.fx.message(
        2,
        Msg { guid: "T-3", handle: 3, date: 700_001_100 * NS, assoc: Some(("p:0/G-5", 3000, None)), ..Default::default() },
    );
    assert_eq!(c.sync_once(&ctx, 20).await.unwrap(), 1);
    let (_, gm) = store.conversation(&group.id).unwrap().unwrap();
    assert_eq!(gm.iter().find(|m| m.external_id == "G-5").unwrap().reactions, ["👍"]);
}

#[tokio::test]
async fn run_fails_cleanly_without_access() {
    let dir = tempfile::tempdir().unwrap();
    let avatars = Arc::new(AvatarDirectory::new(dir.path().join("a")));
    let c = IMessageConnector::for_tests(account(), Reader::with_contacts(dir.path().join("chat.db"), names()), avatars);
    let (_store, ctx, _rx) = harness();
    let err = c.run(ctx).await.unwrap_err();
    assert!(err.to_string().contains("Messages database"));
}

#[tokio::test]
async fn send_is_refused_in_tests() {
    let w = world();
    let avatars = Arc::new(AvatarDirectory::new(w.path.with_file_name("a")));
    let c = IMessageConnector::for_tests(account(), Reader::with_contacts(&w.path, names()), avatars);
    let (store, ctx, _rx) = harness();
    c.sync_once(&ctx, 40).await.unwrap();
    let conv = store.conversation_by_external("imessage-local", "SMS;-;12345").unwrap().unwrap();
    assert!(c.send(&conv, "never sent", None).await.is_err());
}

#[tokio::test]
async fn live_updates_arrive_via_watcher_or_poll() {
    let w = world();
    let avatars = Arc::new(AvatarDirectory::new(w.path.with_file_name("a")));
    let c = Arc::new(IMessageConnector::for_tests(account(), Reader::with_contacts(&w.path, names()), avatars));
    let (store, ctx, _rx) = harness();
    let runner = c.clone();
    let task = tokio::spawn(async move { runner.run(ctx).await });
    let conv_id = Store::identifier(&["imessage-local", "iMessage;-;+15550100001"]);
    for _ in 0..100 {
        if store.conversation(&conv_id).unwrap().is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    w.fx.message(1, Msg { guid: "G-LIVE", text: Some("live message"), handle: 1, date: 700_002_000 * NS, ..Default::default() });
    let mut seen = false;
    for _ in 0..250 {
        let (_, msgs) = store.conversation(&conv_id).unwrap().unwrap();
        if msgs.iter().any(|m| m.external_id == "G-LIVE") {
            seen = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    task.abort();
    assert!(seen);
}

#[test]
#[ignore]
fn smoke_real_chat_db_counts_only() {
    let path = default_path();
    if !has_access_at(&path) {
        eprintln!("skipped: no access to chat.db");
        return;
    }
    let r = Reader::with_contacts(&path, ContactBook::default());
    let t = std::time::Instant::now();
    let chats = r.chats(60).unwrap();
    let chats_ms = t.elapsed().as_millis();
    let t = std::time::Instant::now();
    let mut msgs = 0;
    let mut with_files = 0;
    for c in &chats {
        let items = r.messages(&c.guid, 40, 0).unwrap();
        with_files += items.iter().filter(|i| !i.attachments.is_empty()).count();
        msgs += items.len();
    }
    let msgs_ms = t.elapsed().as_millis();
    let t = std::time::Instant::now();
    let hits = r.search("the", 20).unwrap().len();
    let search_ms = t.elapsed().as_millis();
    eprintln!(
        "chats={} ({chats_ms} ms) messages={msgs} with_attachments={with_files} ({msgs_ms} ms) search_hits={hits} ({search_ms} ms)",
        chats.len()
    );
}

#[tokio::test]
async fn receipts_and_reply_quotes_reach_the_store() {
    let w = world();
    let avatars = Arc::new(AvatarDirectory::new(w.path.with_file_name("avatars")));
    let c = IMessageConnector::for_tests(account(), Reader::with_contacts(&w.path, names()), avatars);
    let (store, ctx, _rx) = harness();
    let now = apple_date_raw(birdsong_core::now_millis());
    let sent = w.fx.message(1, Msg { guid: "G-OUT", text: Some("on my way"), date: now - 60 * NS, from_me: true, ..Default::default() });
    let reply = w.fx.message(1, Msg { guid: "G-RE", text: Some("sounds good"), handle: 1, date: now - 30 * NS, ..Default::default() });
    w.fx.db.execute("UPDATE message SET thread_originator_guid = 'G-1' WHERE ROWID = ?1", [reply]).unwrap();
    w.fx.db.execute("UPDATE message SET date_delivered = ?1 WHERE ROWID = ?2", [now - 50 * NS, sent]).unwrap();
    c.sync_once(&ctx, 40).await.unwrap();

    let conv = store.conversation_by_external("imessage-local", "iMessage;-;+15550100001").unwrap().unwrap();
    let find = |ext: &str| store.conversation(&conv.id).unwrap().unwrap().1.into_iter().find(|m| m.external_id == ext).unwrap();
    assert!(matches!(find("G-OUT").receipt, birdsong_core::Receipt::Delivered(_)));
    assert_eq!(find("G-1").receipt, birdsong_core::Receipt::None);
    let quoted = find("G-RE").body;
    assert_eq!(birdsong_core::text::split_reply(&quoted), (Some("Test Alpha: hello from alpha"), "sounds good"));

    w.fx.db.execute("UPDATE message SET date_read = ?1 WHERE ROWID = ?2", [now - 10 * NS, sent]).unwrap();
    c.sync_once(&ctx, 20).await.unwrap();
    let read_at = apple_date_millis(now - 10 * NS);
    assert_eq!(find("G-OUT").receipt, birdsong_core::Receipt::Read(read_at));
}
