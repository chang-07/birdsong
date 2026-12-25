#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing, clippy::panic)]

use ::core::prelude::v1::test;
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
    assert_eq!(tapback_target("bp:ABC-DEF"), "ABC-DEF");
    assert_eq!(tapback_target("p:1/bp:ABC-DEF"), "ABC-DEF");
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
        if store.conversation(&conv_id).ok().flatten().is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    w.fx.message(1, Msg { guid: "G-LIVE", text: Some("live message"), handle: 1, date: 700_002_000 * NS, ..Default::default() });
    let mut seen = false;
    for _ in 0..250 {
        let msgs = store.conversation(&conv_id).ok().flatten().map(|c| c.1).unwrap_or_default();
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

#[test]
fn sent_files_since_counts_only_outgoing_attachments() {
    let w = world();
    let chat = w.fx.chat("iMessage;-;+15550100002", "+15550100002", None, &[]);
    let at = 700_001_000 * NS;
    w.fx.message(chat, Msg { guid: "S-EMPTY", from_me: true, date: at - NS, ..Default::default() });
    let sent = w.fx.message(chat, Msg { guid: "S-PIC", from_me: true, date: at, ..Default::default() });
    w.fx.attach(sent, Some("~/Library/Messages/Attachments/cd/shot.png"), Some("shot.png"), Some("image/png"), 10);
    let reader = Reader::with_contacts(&w.path, names());
    let ms = apple_date_millis(at);
    assert_eq!(reader.sent_files_since("iMessage;-;+15550100002", ms - 5_000).unwrap(), 1);
    assert_eq!(reader.sent_files_since("iMessage;-;+15550100002", ms + 1_000).unwrap(), 0);
    assert_eq!(reader.sent_files_since("iMessage;+;chat000111", 0).unwrap(), 0);
}

#[test]
fn upload_linger_grows_with_size_and_caps() {
    assert_eq!(super::send::upload_linger(0), 2);
    assert_eq!(super::send::upload_linger(12_000_000), 4);
    assert_eq!(super::send::upload_linger(u64::MAX), 10);
}

fn burst(fx: &Fixture, chat: i64, prefix: &str, n: i64, start: i64) {
    for i in 0..n {
        let guid = format!("{prefix}-{i}");
        fx.message(chat, Msg { guid: &guid, text: Some("burst"), handle: 1, date: (start + i) * NS, ..Default::default() });
    }
}

fn count_in(store: &Store, chat_guid: &str, prefix: &str) -> usize {
    let conv = store.conversation_by_external("imessage-local", chat_guid).unwrap().unwrap();
    let (_, msgs) = store.conversation(&conv.id).unwrap().unwrap();
    msgs.iter().filter(|m| m.external_id.starts_with(prefix)).count()
}

fn connector(w: &World) -> IMessageConnector {
    let avatars = Arc::new(AvatarDirectory::new(w.path.with_file_name("a")));
    IMessageConnector::for_tests(account(), Reader::with_contacts(&w.path, names()), avatars)
}

#[tokio::test]
async fn live_pass_pages_through_bursts() {
    let w = world();
    let c = connector(&w);
    let (store, ctx, _rx) = harness();
    c.sync_once(&ctx, 40).await.unwrap();
    burst(&w.fx, 1, "B", 450, 700_010_000);
    assert_eq!(c.sync_once(&ctx, 20).await.unwrap(), 450);
    assert_eq!(count_in(&store, "iMessage;-;+15550100001", "B-"), 450);
}

#[tokio::test]
async fn cursor_resumes_after_restart() {
    let w = world();
    let (store, ctx, _rx) = harness();
    connector(&w).sync_once(&ctx, 40).await.unwrap();
    assert!(ctx.cursor("high_water").is_some());
    assert!(ctx.cursor("chat:iMessage;-;+15550100001").is_some());

    burst(&w.fx, 1, "OFF", 60, 700_010_000);
    let fresh = w.fx.chat("iMessage;-;+15550100003", "+15550100003", None, &[1]);
    burst(&w.fx, fresh, "NEW", 60, 700_020_000);
    assert_eq!(connector(&w).sync_once(&ctx, 40).await.unwrap(), 120);
    assert_eq!(count_in(&store, "iMessage;-;+15550100001", "OFF-"), 60);
    assert_eq!(count_in(&store, "iMessage;-;+15550100003", "NEW-"), 60);
}

#[tokio::test]
async fn brand_new_account_backfills_newest_only() {
    let w = world();
    burst(&w.fx, 1, "OLD", 60, 700_010_000);
    let (store, ctx, _rx) = harness();
    connector(&w).sync_once(&ctx, 40).await.unwrap();
    assert_eq!(count_in(&store, "iMessage;-;+15550100001", "OLD-"), 40);
    assert_eq!(connector(&w).sync_once(&ctx, 40).await.unwrap(), 0);
}

#[tokio::test]
async fn failed_store_write_holds_the_cursor() {
    let w = world();
    let c = connector(&w);
    let store_path = w.path.with_file_name("store.db");
    let store = Arc::new(Store::open(&store_path).unwrap());
    store.upsert_account(&account()).unwrap();
    let (tx, _rx) = unbounded_channel();
    let ctx = Context::new(store.clone(), &account(), tx);
    c.sync_once(&ctx, 40).await.unwrap();
    let before = ctx.cursor("chat:iMessage;-;+15550100001");

    let side = rusqlite::Connection::open(&store_path).unwrap();
    side.execute_batch("CREATE TRIGGER no_insert BEFORE INSERT ON messages BEGIN SELECT RAISE(ABORT, 'disk full'); END;")
        .unwrap();
    w.fx.message(1, Msg { guid: "G-HELD", text: Some("held back"), handle: 1, date: 700_003_000 * NS, ..Default::default() });
    assert!(c.sync_once(&ctx, 20).await.is_err());
    assert_eq!(ctx.cursor("chat:iMessage;-;+15550100001"), before);

    side.execute_batch("DROP TRIGGER no_insert;").unwrap();
    assert_eq!(c.sync_once(&ctx, 20).await.unwrap(), 1);
    assert_eq!(count_in(&store, "iMessage;-;+15550100001", "G-HELD"), 1);
}

#[tokio::test]
async fn unchanged_database_skips_the_chat_scan() {
    let w = world();
    let c = connector(&w);
    let (_store, ctx, _rx) = harness();
    c.sync_once(&ctx, 40).await.unwrap();
    w.fx.db.execute_batch("ALTER TABLE chat RENAME TO chat_hidden;").unwrap();
    assert_eq!(c.sync_once(&ctx, 20).await.unwrap(), 0);
    w.fx.db.execute("UPDATE message SET is_read = 1 WHERE guid = 'G-1'", []).unwrap();
    assert!(c.sync_once(&ctx, 20).await.is_err());
    w.fx.db.execute_batch("ALTER TABLE chat_hidden RENAME TO chat;").unwrap();
    c.sync_once(&ctx, 20).await.unwrap();
}

#[tokio::test]
async fn read_on_another_device_marks_conversation_read() {
    let w = world();
    let c = connector(&w);
    let (store, ctx, _rx) = harness();
    c.sync_once(&ctx, 40).await.unwrap();
    let unread = |guid: &str| store.conversation_by_external("imessage-local", guid).unwrap().unwrap().unread_count;
    assert!(unread("iMessage;-;+15550100001") > 0);
    assert!(unread("iMessage;+;chat000111") > 0);
    w.fx.db.execute("UPDATE message SET is_read = 1 WHERE guid IN ('G-1', 'G-3', 'G-EMPTY', 'G-CORRUPT')", []).unwrap();
    c.sync_once(&ctx, 20).await.unwrap();
    assert_eq!(unread("iMessage;-;+15550100001"), 0);
    assert!(unread("iMessage;+;chat000111") > 0);
}

#[tokio::test]
async fn reactions_on_link_previews_reach_the_target() {
    let w = world();
    w.fx.message(
        2,
        Msg { guid: "T-BP", handle: 3, date: 700_000_600 * NS, assoc: Some(("bp:G-4", 2001, None)), ..Default::default() },
    );
    let c = connector(&w);
    let (store, ctx, _rx) = harness();
    c.sync_once(&ctx, 40).await.unwrap();
    let conv = store.conversation_by_external("imessage-local", "iMessage;+;chat000111").unwrap().unwrap();
    let (_, msgs) = store.conversation(&conv.id).unwrap().unwrap();
    assert_eq!(msgs.iter().find(|m| m.external_id == "G-4").unwrap().reactions, ["👍"]);
}

#[tokio::test]
async fn receipts_outside_the_window_are_forgotten() {
    let w = world();
    let c = connector(&w);
    let (_store, ctx, _rx) = harness();
    let now = apple_date_raw(birdsong_core::now_millis());
    let sent = w.fx.message(1, Msg { guid: "G-RCPT", text: Some("sent"), date: now - 60 * NS, from_me: true, ..Default::default() });
    w.fx.db.execute("UPDATE message SET date_delivered = ?1 WHERE ROWID = ?2", [now - 50 * NS, sent]).unwrap();
    c.sync_once(&ctx, 40).await.unwrap();
    assert_eq!(c.tracked_receipts(), 1);
    w.fx.db.execute("UPDATE message SET date = ?1 WHERE ROWID = ?2", [now - 4 * 24 * 3600 * NS, sent]).unwrap();
    c.sync_once(&ctx, 20).await.unwrap();
    assert_eq!(c.tracked_receipts(), 0);
}

#[test]
fn contacts_reload_after_ttl() {
    let w = world();
    let root = w.path.with_file_name("no-contacts");
    let cached = Reader::at(&w.path, &root);
    assert!(Arc::ptr_eq(&cached.contacts(), &cached.contacts()));
    let stale = Reader::at(&w.path, &root).with_contacts_ttl(Duration::ZERO);
    assert!(!Arc::ptr_eq(&stale.contacts(), &stale.contacts()));
}

#[test]
fn prune_staged_removes_only_old_files() {
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("old-pic.jpg");
    let new = dir.path().join("new-pic.jpg");
    std::fs::write(&old, b"x").unwrap();
    std::fs::write(&new, b"y").unwrap();
    let two_days = Duration::from_secs(2 * 24 * 3600);
    let f = std::fs::File::options().write(true).open(&old).unwrap();
    f.set_modified(std::time::SystemTime::now() - two_days).unwrap();
    let day = Duration::from_secs(24 * 3600);
    assert_eq!(super::send::prune_staged(dir.path(), day, std::time::SystemTime::now()), 1);
    assert!(!old.exists());
    assert!(new.exists());
    assert_eq!(super::send::prune_staged(&dir.path().join("missing"), day, std::time::SystemTime::now()), 0);
}

#[test]
fn quiet_passes_reuse_one_connection_and_run_no_queries() {
    let w = world();
    let c = connector(&w);
    let (_store, ctx, _rx) = harness();
    let (_, _, opens, _) = counted(|| c.sync_blocking(&ctx, 40).unwrap());
    assert_eq!(opens, 1);
    for _ in 0..3 {
        let (n, q, o, _) = counted(|| c.sync_blocking(&ctx, 20).unwrap());
        assert_eq!((n, q, o), (0, 0, 0));
    }
    w.fx.message(1, Msg { guid: "G-Q", text: Some("quiet no more"), handle: 1, date: 700_009_000 * NS, ..Default::default() });
    let (n, _, o, _) = counted(|| c.sync_blocking(&ctx, 20).unwrap());
    assert_eq!((n, o), (1, 0));
}

#[test]
fn a_change_costs_the_same_few_queries_however_many_chats_there_are() {
    let w = scaled_world(300, 3000);
    let c = connector(&w);
    let (_store, ctx, _rx) = harness();
    c.sync_blocking(&ctx, 40).unwrap();
    let top = Reader::with_contacts(&w.path, names()).chats(1).unwrap().remove(0).guid;
    let chat: i64 = w.fx.db.query_row("SELECT ROWID FROM chat WHERE guid = ?1", [&top], |r| r.get(0)).unwrap();
    w.fx.message(chat, Msg { guid: "NEW-A", text: Some("new"), handle: 1, date: 800_000_000 * NS, ..Default::default() });
    let (n, q, _, _) = counted(|| c.sync_blocking(&ctx, 20).unwrap());
    assert_eq!(n, 1);
    assert!(q <= 12, "{q} queries for one new message");
    w.fx.message(chat, Msg { guid: "NEW-T", handle: 1, date: 800_000_001 * NS, assoc: Some(("p:0/NEW-A", 2000, None)), ..Default::default() });
    let (_, q, _, _) = counted(|| c.sync_blocking(&ctx, 20).unwrap());
    assert!(q <= 12, "{q} queries for one new tapback");
}

#[test]
fn tapbacks_reach_chats_that_join_the_list_later_and_ones_that_leave_it() {
    let w = world();
    let c = connector(&w).with_backfill(1);
    let (store, ctx, _rx) = harness();
    c.sync_blocking(&ctx, 40).unwrap();
    assert!(store.conversation_by_external("imessage-local", "iMessage;-;+15550100001").unwrap().is_none());
    w.fx.message(1, Msg { guid: "T-A", handle: 1, date: 700_000_270 * NS, assoc: Some(("p:0/G-1", 2000, None)), ..Default::default() });
    c.sync_blocking(&ctx, 20).unwrap();
    w.fx.message(1, Msg { guid: "G-NOW", text: Some("back on top"), handle: 1, date: 700_009_000 * NS, ..Default::default() });
    c.sync_blocking(&ctx, 40).unwrap();
    let reactions = |chat: &str, ext: &str| {
        let conv = store.conversation_by_external("imessage-local", chat).unwrap().unwrap();
        store.conversation(&conv.id).unwrap().unwrap().1.into_iter().find(|m| m.external_id == ext).map(|m| m.reactions)
    };
    assert_eq!(reactions("iMessage;-;+15550100001", "G-1").unwrap(), ["❤️"]);
    w.fx.message(2, Msg { guid: "T-B", handle: 3, date: 700_000_520 * NS, assoc: Some(("p:0/G-5", 2003, None)), ..Default::default() });
    c.sync_blocking(&ctx, 20).unwrap();
    assert_eq!(reactions("iMessage;+;chat000111", "G-5").unwrap(), ["❤️", "😂", "👍"]);
}

#[test]
fn chat_recency_falls_back_when_message_date_is_missing() {
    let order = |path: &std::path::Path| {
        Reader::with_contacts(path, names()).chats(40).unwrap().into_iter().map(|c| (c.guid, c.last_activity, c.unread)).collect::<Vec<_>>()
    };
    let w = world();
    let expected = order(&w.path);
    assert_eq!(expected[0].0, "iMessage;+;chat000111");
    w.fx.db.execute("UPDATE chat_message_join SET message_date = 0", []).unwrap();
    assert_eq!(order(&w.path), expected);
    w.fx.db
        .execute_batch(
            "DROP INDEX chat_message_join_idx_message_date_id_chat_id;
             DROP INDEX chat_message_join_idx_message_date_and_id;
             ALTER TABLE chat_message_join DROP COLUMN message_date;",
        )
        .unwrap();
    assert_eq!(order(&w.path), expected);
    let r = Reader::with_contacts(&w.path, names());
    assert_eq!(r.chat("iMessage;-;+15550100001").unwrap().unwrap().title, "Test Alpha");
}

#[test]
fn a_replaced_database_is_reopened() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat.db");
    let first = Fixture::create(&path);
    let h = first.handle("+15550100001");
    let chat = first.chat("iMessage;-;one", "one", None, &[h]);
    first.message(chat, Msg { guid: "F-1", text: Some("first file"), handle: h, date: 700_000_000 * NS, ..Default::default() });
    let avatars = Arc::new(AvatarDirectory::new(dir.path().join("a")));
    let c = IMessageConnector::for_tests(account(), Reader::with_contacts(&path, names()), avatars);
    let (store, ctx, _rx) = harness();
    assert_eq!(c.sync_blocking(&ctx, 40).unwrap(), 1);
    drop(first);
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
    assert!(c.sync_blocking(&ctx, 20).is_err());
    let second = Fixture::create(&path);
    let h = second.handle("+15550100002");
    let chat = second.chat("iMessage;-;two", "two", None, &[h]);
    second.message(chat, Msg { guid: "S-1", text: Some("second file"), handle: h, date: 700_000_100 * NS, ..Default::default() });
    c.sync_blocking(&ctx, 40).unwrap();
    assert!(store.conversation_by_external("imessage-local", "iMessage;-;two").unwrap().is_some());
}

fn scaled_world(chats: i64, messages: i64) -> World {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat.db");
    let fx = Fixture::create(&path);
    fx.db.execute_batch("BEGIN").unwrap();
    let handles: Vec<i64> = (0..chats).map(|i| fx.handle(&format!("+1555{i:07}"))).collect();
    let ids: Vec<i64> = (0..chats)
        .map(|i| {
            let mut members = vec![handles[i as usize]];
            if i % 10 == 0 {
                members.push(handles[((i + 1) % chats) as usize]);
                members.push(handles[((i + 2) % chats) as usize]);
            }
            fx.chat(&format!("iMessage;-;chat{i}"), &format!("chat{i}"), None, &members)
        })
        .collect();
    let mut last_guid: HashMap<i64, String> = HashMap::new();
    for n in 0..messages {
        let c = ((n * 7919) % chats + (n % 13) * (n % 3)) % chats;
        let chat = ids[c as usize];
        let guid = format!("M-{n}");
        let tapback = n % 50 == 49 && c % 4 == 0;
        let assoc = last_guid.get(&chat).filter(|_| tapback).map(|t| format!("p:0/{t}"));
        fx.message(
            chat,
            Msg {
                guid: &guid,
                text: Some("scaled message body"),
                handle: handles[c as usize],
                date: (700_000_000 + n) * NS,
                from_me: n % 3 == 0,
                read: n < messages - 500,
                assoc: assoc.as_deref().map(|a| (a, 2000, None)),
                ..Default::default()
            },
        );
        if !tapback {
            last_guid.insert(chat, guid);
        }
    }
    fx.db.execute_batch("COMMIT").unwrap();
    World { _dir: dir, path, fx }
}

fn counted<T>(f: impl FnOnce() -> T) -> (T, usize, usize, Duration) {
    let (q, o) = (QUERIES.with(|n| n.get()), OPENS.with(|n| n.get()));
    let t = std::time::Instant::now();
    let out = f();
    (out, QUERIES.with(|n| n.get()) - q, OPENS.with(|n| n.get()) - o, t.elapsed())
}

#[test]
#[ignore]
fn bench_scaled_chat_db_passes() {
    let w = scaled_world(2000, 50_000);
    let c = connector(&w);
    let (_store, ctx, _rx) = harness();
    let report = |label: &str, runs: Vec<(anyhow::Result<usize>, usize, usize, Duration)>| {
        let mut ms: Vec<f64> = runs.iter().map(|r| r.3.as_secs_f64() * 1000.0).collect();
        ms.sort_by(f64::total_cmp);
        let (_, q, o, _) = &runs[0];
        eprintln!("{label:<22} median {:>8.2} ms  queries/pass={q:<5} opens/pass={o}", ms[ms.len() / 2]);
    };
    let pass = || counted(|| c.sync_blocking(&ctx, 20));
    report("first pass", vec![counted(|| c.sync_blocking(&ctx, 40))]);
    report("idle pass", (0..7).map(|_| pass()).collect());
    let mut runs = Vec::new();
    for i in 0..7 {
        let guid = format!("NEW-{i}");
        w.fx.message(5, Msg { guid: &guid, text: Some("new one"), handle: 6, date: (800_000_000 + i) * NS, ..Default::default() });
        runs.push(pass());
    }
    report("one new message", runs);
    let mut runs = Vec::new();
    for i in 0..7 {
        let (guid, kind) = (format!("NEW-T{i}"), 2000 + i % 2);
        w.fx.message(5, Msg { guid: &guid, handle: 6, date: (800_000_100 + i) * NS, assoc: Some(("p:0/NEW-1", kind, None)), ..Default::default() });
        runs.push(pass());
    }
    report("one new tapback", runs);
    let mut runs = Vec::new();
    for i in 0..7 {
        w.fx.db.execute("UPDATE message SET date_read = ?1 WHERE guid = 'M-49998'", [i + 1]).unwrap();
        runs.push(pass());
    }
    report("receipt-only change", runs);
    let r = Reader::with_contacts(&w.path, names());
    report("Reader::chats(60)", (0..7).map(|_| counted(|| r.chats(60).map(|c| c.len()))).collect());
}

#[test]
fn edits_and_unsends_reach_stored_messages() {
    let w = world();
    w.fx.db
        .execute_batch(
            "ALTER TABLE message ADD COLUMN date_edited INTEGER DEFAULT 0;
             ALTER TABLE message ADD COLUMN date_retracted INTEGER DEFAULT 0;",
        )
        .unwrap();
    let c = connector(&w);
    let (store, ctx, _rx) = harness();
    c.sync_blocking(&ctx, 40).unwrap();
    let body = |chat: &str, ext: &str| {
        let conv = store.conversation_by_external("imessage-local", chat).unwrap().unwrap();
        store.conversation(&conv.id).unwrap().unwrap().1.into_iter().find(|m| m.external_id == ext).map(|m| m.body)
    };
    assert_eq!(body("iMessage;-;+15550100001", "G-1").as_deref(), Some("hello from alpha"));

    // An edit rewrites the row in place; the newest ROWID and unread count stay the same.
    w.fx.db.execute("UPDATE message SET text = 'hello from alpha, edited', date_edited = ?1 WHERE guid = 'G-1'", [700_001_000 * NS]).unwrap();
    // An unsend clears the text and sets date_retracted.
    w.fx.db.execute("UPDATE message SET text = NULL, date_retracted = ?1 WHERE guid = 'G-5'", [700_001_000 * NS]).unwrap();
    c.sync_blocking(&ctx, 20).unwrap();
    assert_eq!(body("iMessage;-;+15550100001", "G-1").as_deref(), Some("hello from alpha, edited"));
    assert_eq!(body("iMessage;+;chat000111", "G-5"), None, "an unsent message is removed");

    // A second edit applies too; a pass with no new change applies nothing.
    w.fx.db.execute("UPDATE message SET text = 'final', date_edited = ?1 WHERE guid = 'G-1'", [700_002_000 * NS]).unwrap();
    c.sync_blocking(&ctx, 20).unwrap();
    assert_eq!(body("iMessage;-;+15550100001", "G-1").as_deref(), Some("final"));
}

#[test]
fn a_chat_db_without_edit_columns_is_read_as_before() {
    let w = world();
    let c = connector(&w);
    let (store, ctx, _rx) = harness();
    assert!(c.sync_blocking(&ctx, 40).unwrap() > 0);
    assert!(store.conversation_by_external("imessage-local", "iMessage;-;+15550100001").unwrap().is_some());
}
