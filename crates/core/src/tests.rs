#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use crate::*;

fn store() -> Store {
    let s = Store::in_memory().unwrap();
    s.upsert_account(&Account {
        id: "a".into(),
        kind: AccountKind::Email,
        label: "Work".into(),
        self_handle: "me@x.test".into(),
        color_hex: "#2383E2".into(),
    })
    .unwrap();
    s
}

fn msg(id: &str, thread: &str, at: i64, body: &str) -> IncomingMessage {
    IncomingMessage {
        external_id: id.into(),
        thread_key: thread.into(),
        thread_title: "Thread".into(),
        participants: vec!["sam@x.test".into()],
        sender_name: "Sam".into(),
        sender_handle: "sam@x.test".into(),
        sent_at: at,
        body: body.into(),
        ..Default::default()
    }
}

#[test]
fn identifier_matches_swift() {
    assert_eq!(Store::identifier(&["a", "b"]).len(), 24);
    assert_eq!(Store::identifier(&["a", "b"]), "7dbde93504122a707f849f2c");
}

#[test]
fn ingest_is_idempotent_and_feeds() {
    let s = store();
    assert!(s.ingest("a", AccountKind::Email, &msg("m1", "t1", 1, "hello invoice")).unwrap().is_some());
    assert!(s.ingest("a", AccountKind::Email, &msg("m1", "t1", 1, "hello invoice")).unwrap().is_none());
    s.ingest("a", AccountKind::Email, &msg("m2", "t2", 5, "later")).unwrap();
    let feed = s.feed(&FeedQuery::default()).unwrap();
    assert_eq!(feed.len(), 2);
    assert_eq!(feed[0].preview, "later");
    assert_eq!(feed[0].conversation.unread_count, 1);
    assert_eq!(s.counts().unwrap(), InboxCounts { total: 2, unread: 2 });
}

#[test]
fn search_prefix_and_hostile_input() {
    let s = store();
    s.ingest("a", AccountKind::Email, &msg("m1", "t1", 1, "your invoice is ready")).unwrap();
    assert_eq!(s.search("inv", 10).unwrap().len(), 1);
    assert!(s.search("\" NEAR * OR", 10).is_ok());
    assert!(s.search("", 10).unwrap().is_empty());
}

#[test]
fn archive_and_unarchive_on_inbound() {
    let s = store();
    let id = s.ingest("a", AccountKind::Email, &msg("m1", "t1", 1, "x")).unwrap().unwrap();
    s.set_archived(&id, true).unwrap();
    assert!(s.feed(&FeedQuery::default()).unwrap().is_empty());
    s.ingest("a", AccountKind::Email, &msg("m2", "t1", 2, "y")).unwrap();
    assert_eq!(s.feed(&FeedQuery::default()).unwrap().len(), 1);
}

#[test]
fn outbox_gate() {
    let s = store();
    let item = s
        .enqueue_draft(&Draft { account_id: "a".into(), body: "hi".into(), network: Some("Discord".into()), ..Default::default() })
        .unwrap();
    assert_eq!(item.status, OutboxStatus::Pending);
    assert_eq!(s.pending_outbox_count().unwrap(), 1);
    s.reject_draft(&item.id, "user").unwrap();
    assert!(s.reject_draft(&item.id, "user").is_err());
}

#[test]
fn text_helpers() {
    assert_eq!(text::emojify("hi :fire: :nope:"), "hi 🔥 :nope:");
    assert_eq!(text::plain("a<br>b &amp; <b>c</b>"), "a\nb & c");
    let r = text::with_reply("ok", "Sam", "original");
    assert_eq!(text::split_reply(&r), (Some("Sam: original"), "ok"));
}

#[test]
fn config_round_trips_swift_keys() {
    let json = r#"{"accounts":[{"id":"x","kind":"imap","label":"L","address":"a@b","oauthClientID":"cid",
        "imap":{"host":"h","port":99999,"user":"u"}}]}"#;
    let c: Configuration = serde_json::from_str(json).unwrap();
    assert_eq!(c.accounts[0].oauth_client_id.as_deref(), Some("cid"));
    assert_eq!(c.accounts[0].imap.as_ref().unwrap().port_or(993), 993);
    assert!(serde_json::to_string(&c).unwrap().contains("oauthClientID"));
}
