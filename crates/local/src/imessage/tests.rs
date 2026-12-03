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
