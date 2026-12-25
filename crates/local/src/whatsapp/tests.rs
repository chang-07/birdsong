use std::path::Path;
use std::sync::Arc;

use birdsong_core::{Account, AccountKind, Context, Store};
use rusqlite::{Connection, params};
use tokio::sync::mpsc::unbounded_channel;

use ::core::prelude::v1::test;

use super::send::{HandOff, percent, plan};
use super::*;

/// The parts of WhatsApp for Mac's Core Data schema that Birdsong reads.
fn fixture(dir: &Path) -> Connection {
    let db = Connection::open(dir.join("ChatStorage.sqlite")).unwrap();
    db.execute_batch(
        "CREATE TABLE ZWACHATSESSION (Z_PK INTEGER PRIMARY KEY, ZCONTACTJID TEXT, ZPARTNERNAME TEXT, ZSESSIONTYPE INTEGER,
            ZUNREADCOUNT INTEGER, ZLASTMESSAGEDATE REAL, ZREMOVED INTEGER);
         CREATE TABLE ZWAMESSAGE (Z_PK INTEGER PRIMARY KEY, ZCHATSESSION INTEGER, ZSTANZAID TEXT, ZISFROMME INTEGER,
            ZMESSAGETYPE INTEGER, ZTEXT TEXT, ZMESSAGEDATE REAL, ZFROMJID TEXT, ZPUSHNAME TEXT, ZGROUPMEMBER INTEGER, ZMEDIAITEM INTEGER);
         CREATE TABLE ZWAGROUPMEMBER (Z_PK INTEGER PRIMARY KEY, ZMEMBERJID TEXT, ZCONTACTNAME TEXT, ZFIRSTNAME TEXT);
         CREATE TABLE ZWAMEDIAITEM (Z_PK INTEGER PRIMARY KEY, ZTITLE TEXT);
         CREATE TABLE ZWAPROFILEPUSHNAME (Z_PK INTEGER PRIMARY KEY, ZJID TEXT, ZPUSHNAME TEXT);
         PRAGMA journal_mode = WAL;",
    )
    .unwrap();
    db.execute_batch(
        "INSERT INTO ZWACHATSESSION VALUES
            (1, '111@lid', '+1 555 0100', 0, 1, 800000100, 0),
            (2, '120363@g.us', 'Trail runners', 1, 0, 800000050, 0),
            (3, 'status@broadcast', NULL, 2, 0, 800000200, 0),
            (4, '15550199@s.whatsapp.net', 'Sam', 0, 0, 700000000, 0);
         INSERT INTO ZWAGROUPMEMBER VALUES (1, '222@lid', 'Priya Shah', 'Priya');
         INSERT INTO ZWAMEDIAITEM VALUES (1, 'route.gpx');
         INSERT INTO ZWAPROFILEPUSHNAME VALUES (1, '333@lid', 'Jo');
         INSERT INTO ZWAMESSAGE VALUES
            (1, 1, 'A1', 0, 0, 'free friday?', 800000000, '111@lid', NULL, NULL, NULL),
            (2, 1, 'A2', 1, 0, 'yes', 800000010, NULL, NULL, NULL, NULL),
            (3, 1, 'A3', 0, 0, 'great, 7am', 800000100, '111@lid', NULL, NULL, NULL),
            (4, 2, 'B1', 0, 6, NULL, 800000020, NULL, NULL, NULL, NULL),
            (5, 2, 'B2', 0, 8, NULL, 800000030, '120363@g.us', NULL, 1, 1),
            (6, 2, 'B3', 0, 1, 'the view', 800000040, '120363@g.us', 'Jo', NULL, NULL),
            (7, 3, 'C1', 0, 0, 'status', 800000200, NULL, NULL, NULL, NULL),
            (8, 4, 'D1', 0, 0, 'hi', 700000000, '15550199@s.whatsapp.net', NULL, NULL, NULL);",
    )
    .unwrap();
    let contacts = Connection::open(dir.join("ContactsV2.sqlite")).unwrap();
    contacts
        .execute_batch(
            "CREATE TABLE ZWAADDRESSBOOKCONTACT (Z_PK INTEGER PRIMARY KEY, ZWHATSAPPID TEXT, ZLID TEXT, ZFULLNAME TEXT, ZPHONENUMBER TEXT);
             INSERT INTO ZWAADDRESSBOOKCONTACT VALUES (1, '15550100@s.whatsapp.net', '111@lid', 'Alex Kim', '+1 555 0100');",
        )
        .unwrap();
    db
}

fn account() -> Account {
    Account { id: "whatsapp".into(), kind: AccountKind::Matrix, label: "WhatsApp".into(), self_handle: "me".into(), color_hex: "#25D366".into() }
}

fn harness() -> (Arc<Store>, Context) {
    let store = Arc::new(Store::in_memory().unwrap());
    store.upsert_account(&account()).unwrap();
    let (tx, _rx) = unbounded_channel();
    (store.clone(), Context::new(store, &account(), tx))
}

fn load(dir: &Path) -> (Connection, People) {
    let db = open(&dir.join("ChatStorage.sqlite")).unwrap();
    let contacts = open(&dir.join("ContactsV2.sqlite")).unwrap();
    let ppl = people(Some(&contacts), &db);
    (db, ppl)
}

#[test]
fn chats_skip_status_and_name_contacts() {
    let dir = tempfile::tempdir().unwrap();
    fixture(dir.path());
    let (db, ppl) = load(dir.path());
    let list = chats(&db, &ppl, 10).unwrap();
    let titles: Vec<&str> = list.iter().map(|c| c.title.as_str()).collect();
    assert_eq!(titles, ["Alex Kim", "Trail runners", "Sam"], "status is left out; a bare number gives way to the address book");
    assert_eq!(list[0].kind, ChatKind::Direct);
    assert_eq!(list[1].kind, ChatKind::Group);
    assert_eq!(list[0].unread, 1);
}

#[test]
fn people_map_lids_to_phone_numbers() {
    let dir = tempfile::tempdir().unwrap();
    fixture(dir.path());
    let (_, ppl) = load(dir.path());
    assert_eq!(ppl.phone("111@lid").as_deref(), Some("15550100"));
    assert_eq!(ppl.phone("15550199@s.whatsapp.net").as_deref(), Some("15550199"));
    assert_eq!(ppl.phone("999@lid"), None);
    assert_eq!(ppl.name("333@lid").as_deref(), Some("Jo"));
    assert_eq!(ppl.name("15550199@s.whatsapp.net").as_deref(), Some("+15550199"));
}

#[test]
fn rows_become_messages_with_senders_and_labels() {
    let dir = tempfile::tempdir().unwrap();
    fixture(dir.path());
    let (db, ppl) = load(dir.path());
    let list = chats(&db, &ppl, 10).unwrap();
    let group = &list[1];
    let rows = messages(&db, group.pk, 0, 50).unwrap();
    let out = super::connector::incoming(&rows, group, &ppl);
    assert_eq!(out.len(), 2, "the group event row is skipped");
    assert_eq!((out[0].sender_name.as_str(), out[0].body.as_str()), ("Priya Shah", "[Document] route.gpx"));
    assert_eq!((out[1].sender_name.as_str(), out[1].body.as_str()), ("Jo", "[Photo] the view"));
    assert_eq!(out[0].thread_key, "120363@g.us");
    assert_eq!(out[0].sent_at, apple_millis(800000030.0));
}

#[test]
fn unread_count_marks_the_newest_incoming() {
    let dir = tempfile::tempdir().unwrap();
    fixture(dir.path());
    let (db, ppl) = load(dir.path());
    let chat = chats(&db, &ppl, 10).unwrap().remove(0);
    let out = super::connector::incoming(&messages(&db, chat.pk, 0, 50).unwrap(), &chat, &ppl);
    let flags: Vec<(&str, bool, bool)> = out.iter().map(|m| (m.external_id.as_str(), m.outbound, m.read)).collect();
    assert_eq!(flags, [("A1", false, true), ("A2", true, true), ("A3", false, false)]);
    assert_eq!(out[1].sender_name, "me");
    assert_eq!(out[0].sender_name, "Alex Kim");
}

#[test]
fn send_plans_a_url_or_the_clipboard() {
    assert_eq!(plan(Some("15550100"), "7am, ok?"), HandOff::Url("whatsapp://send?phone=15550100&text=7am%2C%20ok%3F".into()));
    assert_eq!(plan(None, "hi"), HandOff::Clipboard("hi".into()));
    assert_eq!(percent("a b\nc&d"), "a%20b%0Ac%26d");
    assert_eq!(percent("café"), "caf%C3%A9");
}

#[test]
fn access_needs_a_real_database() {
    let dir = tempfile::tempdir().unwrap();
    assert!(!has_access_in(dir.path()));
    assert!(access_error(dir.path()).is_some_and(|e| e.contains("not set up")));
    fixture(dir.path());
    assert!(has_access_in(dir.path()));
    assert!(access_error(dir.path()).is_none());
}

#[tokio::test]
async fn connector_syncs_new_rows_and_reads_from_the_phone() {
    let dir = tempfile::tempdir().unwrap();
    let writer = fixture(dir.path());
    let (store, ctx) = harness();
    let c = WhatsAppConnector::for_tests(account(), dir.path().to_path_buf());

    assert_eq!(c.sync_once(&ctx).await.unwrap(), 6);
    let conv = store.conversation_by_external("whatsapp", "111@lid").unwrap().unwrap();
    assert_eq!(conv.title, "Alex Kim");
    assert_eq!(conv.unread_count, 1);
    assert!(store.conversation_by_external("whatsapp", "status@broadcast").unwrap().is_none());

    assert_eq!(c.sync_once(&ctx).await.unwrap(), 0, "nothing changed");

    writer
        .execute(
            "INSERT INTO ZWAMESSAGE VALUES (9, 1, 'A4', 0, 0, 'see you', 800000300, '111@lid', NULL, NULL, NULL)",
            [],
        )
        .unwrap();
    writer.execute("UPDATE ZWACHATSESSION SET ZUNREADCOUNT = 2 WHERE Z_PK = 1", []).unwrap();
    assert_eq!(c.sync_once(&ctx).await.unwrap(), 1);
    let conv = store.conversation_by_external("whatsapp", "111@lid").unwrap().unwrap();
    assert_eq!(conv.unread_count, 2);

    writer.execute("UPDATE ZWACHATSESSION SET ZUNREADCOUNT = 0 WHERE Z_PK = 1", params![]).unwrap();
    c.sync_once(&ctx).await.unwrap();
    let conv = store.conversation_by_external("whatsapp", "111@lid").unwrap().unwrap();
    assert_eq!(conv.unread_count, 0, "read on the phone means read here");
}

#[tokio::test]
async fn a_long_gap_is_read_in_full() {
    let dir = tempfile::tempdir().unwrap();
    let writer = fixture(dir.path());
    let (store, ctx) = harness();
    let c = WhatsAppConnector::for_tests(account(), dir.path().to_path_buf());
    c.sync_once(&ctx).await.unwrap();

    let tx = writer.unchecked_transaction().unwrap();
    for i in 0..1_234_i64 {
        tx.execute(
            "INSERT INTO ZWAMESSAGE VALUES (?1, 1, ?2, 0, 0, 'gap', ?3, '111@lid', NULL, NULL, NULL)",
            params![100 + i, format!("G{i}"), 800_001_000 + i],
        )
        .unwrap();
    }
    tx.execute("UPDATE ZWACHATSESSION SET ZUNREADCOUNT = 3 WHERE Z_PK = 1", []).unwrap();
    tx.commit().unwrap();

    assert_eq!(c.sync_once(&ctx).await.unwrap(), 1_234, "every message of the gap arrives, not only the newest 500");
    let conv = store.conversation_by_external("whatsapp", "111@lid").unwrap().unwrap();
    let (_, tail) = store.conversation_tail(&conv.id, 2_000).unwrap().unwrap();
    let unread: Vec<&str> = tail.iter().filter(|m| m.external_id.starts_with('G') && !m.read).map(|m| m.external_id.as_str()).collect();
    assert_eq!(unread.len(), 3, "only the newest gap messages count as unread");
}

#[tokio::test]
async fn an_lid_chat_named_with_a_phone_number_sends_to_that_number() {
    let dir = tempfile::tempdir().unwrap();
    let writer = fixture(dir.path());
    writer
        .execute_batch(
            "INSERT INTO ZWACHATSESSION VALUES (5, '444@lid', '+44 20 7946 0958', 0, 0, 800000400, 0),
                                               (6, '555@lid', 'Robin', 0, 0, 800000500, 0);
             INSERT INTO ZWAMESSAGE VALUES (20, 5, 'E1', 0, 0, 'hello', 800000400, '444@lid', NULL, NULL, NULL),
                                           (21, 6, 'F1', 0, 0, 'hey', 800000500, '555@lid', NULL, NULL, NULL);",
        )
        .unwrap();
    let (_store, ctx) = harness();
    let c = WhatsAppConnector::for_tests(account(), dir.path().to_path_buf());
    c.sync_once(&ctx).await.unwrap();
    assert_eq!(c.phone_for_tests("444@lid").as_deref(), Some("442079460958"));
    assert_eq!(c.phone_for_tests("555@lid"), None, "a real name is not a number");
    assert_eq!(c.phone_for_tests("111@lid").as_deref(), Some("15550100"), "the address book still comes first");

    assert_eq!(partner_phone("+1 (555) 010-2030").as_deref(), Some("15550102030"));
    assert_eq!(partner_phone("+Robin"), None);
    assert_eq!(partner_phone("555 0100"), None, "only a + number counts");
}
