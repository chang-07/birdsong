#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use crate::*;
use ::core::prelude::v1::test;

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
    assert_eq!(s.counts().unwrap(), InboxCounts { total: 2, unread: 2, mail_total: 2, mail_unread: 2 });
}

#[test]
fn unread_feed_keeps_the_named_conversation_once_read() {
    let s = store();
    s.upsert_account(&Account { id: "b".into(), kind: AccountKind::Matrix, label: "b".into(), self_handle: "me".into(), color_hex: "#000000".into() }).unwrap();
    s.ingest("a", AccountKind::Email, &msg("m1", "t1", 1, "mail")).unwrap();
    s.ingest("b", AccountKind::Matrix, &msg("c1", "c1", 2, "chat")).unwrap();
    s.ingest("b", AccountKind::Matrix, &msg("c2", "c2", 3, "chat")).unwrap();
    let open = s.feed(&FeedQuery::default()).unwrap()[1].conversation.id.clone();
    s.mark_read(&open, true).unwrap();
    let ids = |keep: Option<String>| {
        s.feed(&FeedQuery { filter: FeedFilter::Unread, keep, ..Default::default() }).unwrap().into_iter().map(|i| i.conversation.id).collect::<Vec<_>>()
    };
    assert_eq!(ids(None).len(), 2);
    assert!(!ids(None).contains(&open));
    let kept = ids(Some(open.clone()));
    assert_eq!(kept.len(), 3);
    assert_eq!(kept[1], open, "the kept conversation stays in its place by activity");
    assert_eq!(s.counts().unwrap(), InboxCounts { total: 3, unread: 2, mail_total: 1, mail_unread: 1 });
}

#[test]
fn feed_filters_by_account_set_before_the_limit() {
    let s = store();
    for (id, kind) in [("b", AccountKind::Matrix), ("c", AccountKind::Email)] {
        s.upsert_account(&Account { id: id.into(), kind, label: id.into(), self_handle: "me".into(), color_hex: "#000000".into() }).unwrap();
    }
    s.ingest("a", AccountKind::Email, &msg("m1", "t1", 1, "old mail")).unwrap();
    for i in 0..5 {
        s.ingest("b", AccountKind::Matrix, &msg(&format!("chat{i}"), &format!("c{i}"), 10 + i, "chat")).unwrap();
    }
    s.ingest("c", AccountKind::Email, &msg("m2", "t2", 3, "other mail")).unwrap();
    let ids = |q: FeedQuery| s.feed(&q).unwrap().into_iter().map(|i| i.conversation.account_id).collect::<Vec<_>>();
    assert_eq!(ids(FeedQuery { limit: 2, ..Default::default() }), ["b", "b"]);
    let mail = Some(vec!["a".to_string(), "c".to_string()]);
    assert_eq!(ids(FeedQuery { account_ids: mail.clone(), limit: 2, ..Default::default() }), ["c", "a"]);
    assert_eq!(ids(FeedQuery { account_ids: Some(vec![]), ..Default::default() }), Vec::<String>::new());
    assert_eq!(ids(FeedQuery { account_id: Some("a".into()), account_ids: mail, ..Default::default() }), ["a"]);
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

#[test]
fn sync_settings_parse_and_default_off() {
    let c: Configuration = serde_json::from_str(r#"{"accounts":[]}"#).unwrap();
    assert!(!c.sync.enabled);
    assert_eq!(c.sync.mode, SyncMode::OnServer);
    assert!(!serde_json::to_string(&c).unwrap().contains("sync"), "default sync settings are not written");

    let c: Configuration =
        serde_json::from_str(r#"{"accounts":[],"sync":{"enabled":true,"mode":"p2p","relayUrl":"wss://relay.example.org"}}"#).unwrap();
    assert!(c.sync.enabled);
    assert_eq!(c.sync.mode, SyncMode::PeerToPeer);
    assert_eq!(c.sync.relay_url_or("wss://default"), "wss://relay.example.org");
    let json = serde_json::to_string(&c).unwrap();
    assert!(json.contains(r#""mode":"peer-to-peer""#) && json.contains(r#""relayUrl""#));
    assert!(!c.sync.direct_only && !json.contains("directOnly"), "direct-only is off and not written by default");
    let c: Configuration = serde_json::from_str(r#"{"accounts":[],"sync":{"mode":"p2p","directOnly":true}}"#).unwrap();
    assert!(c.sync.direct_only);
    assert!(serde_json::to_string(&c).unwrap().contains(r#""directOnly":true"#));

    // An unknown mode is On-server; a bad URL falls back to the default.
    let c: Configuration = serde_json::from_str(r#"{"accounts":[],"sync":{"mode":"carrier-pigeon","relayUrl":"http://x"}}"#).unwrap();
    assert_eq!(c.sync.mode, SyncMode::OnServer);
    assert_eq!(c.sync.relay_url_or("wss://default"), "wss://default");

    // A broken sync value never stops the accounts from loading.
    let c: Configuration = serde_json::from_str(r#"{"accounts":[{"id":"x","kind":"demo","label":"L","address":"a"}],"sync":"yes"}"#).unwrap();
    assert_eq!(c.accounts.len(), 1);
    assert!(c.sync.is_default());
}

mod engine_restart {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use crate::*;

    struct Live(Arc<AtomicUsize>);

    impl Drop for Live {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    struct Pending {
        account: Account,
        live: Arc<AtomicUsize>,
        runs: Arc<AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl Connector for Pending {
        fn account(&self) -> &Account {
            &self.account
        }

        async fn run(&self, _ctx: Context) -> anyhow::Result<()> {
            self.live.fetch_add(1, Ordering::SeqCst);
            self.runs.fetch_add(1, Ordering::SeqCst);
            let _guard = Live(self.live.clone());
            std::future::pending::<()>().await;
            Ok(())
        }

        async fn send(&self, _: &Conversation, _: &str, _: Option<&MailEnvelope>) -> anyhow::Result<()> {
            Ok(())
        }

        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    async fn wait_runs(runs: &AtomicUsize, want: usize) {
        for _ in 0..200 {
            if runs.load(Ordering::SeqCst) >= want {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn re_adding_or_restarting_keeps_one_connector_running() {
        let (live, runs) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let (fl, fr) = (live.clone(), runs.clone());
        let store = Arc::new(Store::in_memory().unwrap());
        let (engine, _events) = Engine::new(
            store,
            tokio::runtime::Handle::current(),
            Box::new(move |c: &AccountConfig| -> anyhow::Result<Arc<dyn Connector>> {
                Ok(Arc::new(Pending { account: c.account(), live: fl.clone(), runs: fr.clone() }))
            }),
        );
        let config: AccountConfig =
            serde_json::from_value(serde_json::json!({"id": "d", "kind": "demo", "label": "Demo", "address": "demo"})).unwrap();
        engine.add_and_start(&config).unwrap();
        wait_runs(&runs, 1).await;
        assert_eq!(live.load(Ordering::SeqCst), 1);
        engine.add_and_start(&config).unwrap();
        wait_runs(&runs, 2).await;
        assert_eq!(live.load(Ordering::SeqCst), 1);
        engine.restart("d");
        wait_runs(&runs, 3).await;
        assert_eq!((runs.load(Ordering::SeqCst), live.load(Ordering::SeqCst)), (3, 1));
        engine.stop_all();
        wait_runs(&runs, 3).await;
        assert_eq!(live.load(Ordering::SeqCst), 0);
    }
}

#[test]
fn receipts_update_once_and_read_back() {
    let s = store();
    s.ingest("a", AccountKind::Email, &msg("m1", "t1", 1, "hi")).unwrap();
    let conv = s.conversation_by_external("a", "t1").unwrap().unwrap();
    let receipts = vec![("m1".to_string(), 5, 0), ("missing".to_string(), 1, 1)];
    assert_eq!(s.set_receipts("a", &receipts).unwrap(), vec![conv.id.clone()]);
    assert!(s.set_receipts("a", &receipts).unwrap().is_empty());
    let (_, msgs) = s.conversation(&conv.id).unwrap().unwrap();
    assert_eq!(msgs[0].receipt, Receipt::Delivered(5));
    s.set_receipts("a", &[("m1".to_string(), 5, 9)]).unwrap();
    let m = s.message(&msgs[0].id).unwrap().unwrap();
    assert_eq!(m.receipt, Receipt::Read(9));
    assert_eq!(Receipt::from_times(0, 0), Receipt::None);
}

#[test]
fn stale_auto_drafts_are_deleted() {
    let s = store();
    let now = now_millis();
    s.ingest("a", AccountKind::Email, &msg("m1", "t1", now - 60_000, "free friday?")).unwrap();
    s.ingest("a", AccountKind::Email, &msg("m2", "t2", now - 60_000, "lunch?")).unwrap();
    let c1 = s.conversation_by_external("a", "t1").unwrap().unwrap();
    let c2 = s.conversation_by_external("a", "t2").unwrap().unwrap();
    let draft = |c: &Conversation, by: &str| {
        s.enqueue_draft(&Draft { account_id: "a".into(), conversation_id: c.id.clone(), body: "ya".into(), created_by: by.into(), ..Default::default() })
            .unwrap()
    };
    let stale = draft(&c1, "auto-draft");
    let fresh = draft(&c2, "auto-draft");
    let manual = draft(&c1, "agent");
    assert_eq!(s.delete_stale_auto_drafts(None).unwrap(), 0);
    s.ingest("a", AccountKind::Email, &msg("m3", "t1", now_millis() + 1_000, "nvm")).unwrap();
    // A draft open in the editor stays, even when it is stale.
    assert_eq!(s.delete_stale_auto_drafts(Some(&stale.id)).unwrap(), 0);
    assert_eq!(s.delete_stale_auto_drafts(None).unwrap(), 1);
    assert!(s.outbox_item(&stale.id).unwrap().is_none());
    assert_eq!(s.outbox_item(&fresh.id).unwrap().unwrap().status, OutboxStatus::Pending);
    assert_eq!(s.outbox_item(&manual.id).unwrap().unwrap().status, OutboxStatus::Pending);
    s.reject_draft(&fresh.id, "user").unwrap();
    assert_eq!(s.delete_stale_auto_drafts(None).unwrap(), 1);
    assert!(s.outbox_item(&fresh.id).unwrap().is_none());
}

#[test]
fn a_draft_can_only_be_claimed_once() {
    let s = store();
    let item = s.enqueue_draft(&Draft { account_id: "a".into(), body: "hi".into(), ..Default::default() }).unwrap();
    assert!(s.claim_pending(&item.id).unwrap());
    assert!(!s.claim_pending(&item.id).unwrap());
    assert!(s.reject_draft(&item.id, "user").is_err());
    assert!(s.edit_draft(&item.id, "changed", "user").is_err());
    assert_eq!(s.fail_interrupted_sends().unwrap(), 1);
    assert_eq!(s.outbox_item(&item.id).unwrap().unwrap().status, OutboxStatus::Failed);
}

#[test]
fn a_failed_draft_goes_back_to_pending_only_on_retry() {
    let s = store();
    let item = s.enqueue_draft(&Draft { account_id: "a".into(), body: "hi".into(), ..Default::default() }).unwrap();
    // Only a failed draft can be retried or discarded this way.
    assert!(!s.retry_failed_draft(&item.id, "user").unwrap());
    assert!(!s.discard_failed_draft(&item.id, "user").unwrap());
    assert!(s.claim_pending(&item.id).unwrap());
    s.set_outbox_status(&item.id, OutboxStatus::Failed, Some("boom")).unwrap();
    let failed = s.outbox_item(&item.id).unwrap().unwrap();
    assert_eq!((failed.status, failed.error.as_deref()), (OutboxStatus::Failed, Some("boom")));
    assert!(s.retry_failed_draft(&item.id, "user").unwrap());
    let back = s.outbox_item(&item.id).unwrap().unwrap();
    assert_eq!((back.status, back.error, back.approved_at, back.body.as_str()), (OutboxStatus::Pending, None, None, "hi"));
    assert!(!s.retry_failed_draft(&item.id, "user").unwrap());
    // Retry does not send: the draft must be claimed again.
    assert!(s.claim_pending(&item.id).unwrap());
    s.set_outbox_status(&item.id, OutboxStatus::Failed, Some("boom")).unwrap();
    assert!(s.discard_failed_draft(&item.id, "user").unwrap());
    assert_eq!(s.outbox_item(&item.id).unwrap().unwrap().status, OutboxStatus::Rejected);
}

#[test]
fn edited_auto_drafts_survive_new_inbound_but_not_a_reply() {
    let s = store();
    let now = now_millis();
    s.ingest("a", AccountKind::Email, &msg("m1", "t1", now - 60_000, "free friday?")).unwrap();
    let c = s.conversation_by_external("a", "t1").unwrap().unwrap();
    let d = s
        .enqueue_draft(&Draft { account_id: "a".into(), conversation_id: c.id.clone(), body: "ya".into(), created_by: "auto-draft".into(), ..Default::default() })
        .unwrap();
    s.edit_draft(&d.id, "ya friday works", "user").unwrap();
    s.ingest("a", AccountKind::Email, &msg("m2", "t1", now_millis() + 1_000, "also bring snacks")).unwrap();
    assert_eq!(s.delete_stale_auto_drafts(None).unwrap(), 0);
    let mut mine = msg("m3", "t1", now_millis() + 2_000, "sent it myself");
    mine.outbound = true;
    s.ingest("a", AccountKind::Email, &mine).unwrap();
    assert_eq!(s.delete_stale_auto_drafts(None).unwrap(), 1);
}

#[test]
fn mark_unread_flags_only_the_latest_inbound_message() {
    let s = store();
    s.ingest("a", AccountKind::Email, &msg("m1", "t1", 1, "one")).unwrap();
    s.ingest("a", AccountKind::Email, &msg("m2", "t1", 2, "two")).unwrap();
    let mut mine = msg("m3", "t1", 3, "mine");
    mine.outbound = true;
    s.ingest("a", AccountKind::Email, &mine).unwrap();
    let c = s.conversation_by_external("a", "t1").unwrap().unwrap();
    s.mark_read(&c.id, true).unwrap();
    s.mark_read(&c.id, false).unwrap();
    let (_, msgs) = s.conversation(&c.id).unwrap().unwrap();
    let unread: Vec<&str> = msgs.iter().filter(|m| !m.read).map(|m| m.body.as_str()).collect();
    assert_eq!(unread, vec!["two"]);
}

#[test]
fn punctuation_only_terms_are_ignored_in_search() {
    assert_eq!(crate::store::match_query("q3 - budget"), "\"q3\" AND \"budget\"*");
    assert_eq!(crate::store::match_query("--"), "");
    assert_eq!(crate::store::match_query("a"), "\"a\"");
    assert_eq!(crate::store::match_query("lunch j"), "\"lunch\" AND \"j\"");
    assert_eq!(crate::store::match_query("jo"), "\"jo\"*");
}

#[test]
fn replying_marks_earlier_messages_read() {
    let s = store();
    s.ingest("a", AccountKind::Matrix, &msg("m1", "t1", 1, "one")).unwrap();
    s.ingest("a", AccountKind::Matrix, &msg("m2", "t1", 2, "two")).unwrap();
    let mut mine = msg("m3", "t1", 3, "mine");
    mine.outbound = true;
    s.ingest("a", AccountKind::Matrix, &mine).unwrap();
    s.ingest("a", AccountKind::Matrix, &msg("m4", "t1", 4, "after")).unwrap();
    let c = s.conversation_by_external("a", "t1").unwrap().unwrap();
    let (_, msgs) = s.conversation(&c.id).unwrap().unwrap();
    let unread: Vec<&str> = msgs.iter().filter(|m| !m.read).map(|m| m.body.as_str()).collect();
    assert_eq!(unread, vec!["after"]);
}

mod titles {
    use super::*;

    fn titled(id: &str, title: &str) -> IncomingMessage {
        IncomingMessage { thread_title: title.into(), ..msg(id, "room", 10, "hi") }
    }

    fn title(s: &Store) -> String {
        s.conversation_by_external("a", "room").unwrap().unwrap().title
    }

    #[test]
    fn a_new_real_title_replaces_the_old_one_on_reingest() {
        let s = store();
        s.ingest("a", AccountKind::Matrix, &titled("1", "Old name")).unwrap();
        s.ingest("a", AccountKind::Matrix, &titled("2", "New name")).unwrap();
        assert_eq!(title(&s), "New name");
        // Re-delivering an already stored message still refreshes the title.
        s.ingest("a", AccountKind::Matrix, &titled("2", "Newest")).unwrap();
        assert_eq!(title(&s), "Newest");
    }

    #[test]
    fn placeholders_never_replace_a_real_title() {
        let s = store();
        s.ingest("a", AccountKind::Matrix, &titled("1", "Design crit")).unwrap();
        for weak in ["", "   ", "room", "!abc:server.test", "discordgo_123", "Sam and Alex", "(no subject)"] {
            s.ingest("a", AccountKind::Matrix, &titled("2", weak)).unwrap();
            assert_eq!(title(&s), "Design crit", "{weak:?}");
        }
    }

    #[test]
    fn a_placeholder_title_is_upgraded() {
        let s = store();
        s.ingest("a", AccountKind::Matrix, &titled("1", "!abc:server.test")).unwrap();
        s.ingest("a", AccountKind::Matrix, &titled("2", "Design crit")).unwrap();
        assert_eq!(title(&s), "Design crit");
    }
}

#[test]
fn outbox_reads_do_not_need_the_writer_lock() {
    let s = store();
    let _held = s.writer.lock();
    assert!(s.outbox(None).unwrap().is_empty());
    assert_eq!(s.pending_outbox_count().unwrap(), 0);
    assert!(s.outbox_item("nope").unwrap().is_none());
}

#[test]
fn conversation_window_keeps_its_start_and_pages_back() {
    let s = store();
    // Two messages share a timestamp, so order falls back to arrival.
    for (i, at) in [(1, 10), (2, 30), (3, 20), (4, 30), (5, 40), (6, 50), (7, 60)] {
        s.ingest("a", AccountKind::Email, &msg(&format!("m{i}"), "t1", at, &format!("b{i}"))).unwrap();
    }
    let id = Store::identifier(&["a", "t1"]);
    let (_, full) = s.conversation(&id).unwrap().unwrap();
    let page = s.conversation_window(&id, None, 3).unwrap().unwrap();
    assert_eq!(page.messages, full[4..].to_vec());
    assert_eq!(page.total, 7);
    assert!(page.has_older());

    // New arrivals extend the window instead of sliding its start forward.
    s.ingest("a", AccountKind::Email, &msg("m8", "t1", 70, "b8")).unwrap();
    let from = page.messages[0].id.clone();
    let grown = s.conversation_window(&id, Some(&from), 3).unwrap().unwrap();
    assert_eq!(grown.messages.first().map(|m| m.id.as_str()), Some(from.as_str()));
    assert_eq!(grown.messages.len(), 4);
    assert_eq!(grown.total, 8);

    // Paging back walks the rest of the conversation without gaps or repeats,
    // including across the tie at 30.
    let mut loaded = grown.messages.clone();
    while let Some(first) = loaded.first().map(|m| m.id.clone()) {
        let older = s.messages_before(&id, &first, 2).unwrap();
        if older.is_empty() {
            break;
        }
        loaded.splice(0..0, older);
    }
    let (_, everything) = s.conversation(&id).unwrap().unwrap();
    assert_eq!(loaded, everything);

    // A window start that no longer exists falls back to the newest page.
    assert_eq!(s.conversation_window(&id, Some("gone"), 2).unwrap().unwrap().messages.len(), 2);
    assert!(s.messages_before(&id, "gone", 5).unwrap().is_empty());
    assert!(s.conversation_window("missing", None, 1).unwrap().is_none());
}

#[test]
fn conversation_tail_returns_newest_in_order() {
    let s = store();
    for (i, at) in [(1, 10), (2, 30), (3, 20), (4, 30), (5, 40)] {
        s.ingest("a", AccountKind::Email, &msg(&format!("m{i}"), "t1", at, &format!("b{i}"))).unwrap();
    }
    let id = Store::identifier(&["a", "t1"]);
    let (_, full) = s.conversation(&id).unwrap().unwrap();
    let (conv, tail) = s.conversation_tail(&id, 3).unwrap().unwrap();
    assert_eq!(conv.id, id);
    assert_eq!(tail, full[full.len() - 3..].to_vec());
    let (_, last) = s.conversation_tail(&id, 1).unwrap().unwrap();
    assert_eq!(last.last().map(|m| m.body.as_str()), Some("b5"));
    assert!(s.conversation_tail("missing", 1).unwrap().is_none());
}

#[test]
fn concurrent_reads_on_a_file_store() {
    let dir = tempfile::tempdir().unwrap();
    let s = std::sync::Arc::new(Store::open(dir.path().join("db.sqlite")).unwrap());
    s.upsert_account(&Account {
        id: "a".into(),
        kind: AccountKind::Email,
        label: "A".into(),
        self_handle: "me@x.test".into(),
        color_hex: "#2383E2".into(),
    })
    .unwrap();
    for i in 0..50 {
        s.ingest("a", AccountKind::Email, &msg(&format!("m{i}"), &format!("t{}", i % 5), i, "hello")).unwrap();
    }
    let threads: Vec<_> = (0..6)
        .map(|n| {
            let s = s.clone();
            std::thread::spawn(move || {
                for i in 0..200 {
                    assert_eq!(s.feed(&FeedQuery::default()).unwrap().len(), 5);
                    if n == 0 {
                        s.ingest("a", AccountKind::Email, &msg(&format!("x{i}"), "t0", 1_000 + i, "more")).unwrap();
                    }
                }
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
    assert_eq!(s.conversation(&Store::identifier(&["a", "t0"])).unwrap().unwrap().1.len(), 210);
}

fn html_msg(id: &str, thread: &str, at: i64, body: &str, html: &str) -> IncomingMessage {
    IncomingMessage { html: Some(html.into()), ..msg(id, thread, at, body) }
}

#[test]
fn thread_loads_carry_html_only_on_the_newest_message() {
    let s = store();
    s.ingest("a", AccountKind::Email, &html_msg("m1", "t1", 1, "first", "<p>first</p>")).unwrap();
    s.ingest("a", AccountKind::Email, &html_msg("m2", "t1", 2, "second", "<p>second</p>")).unwrap();
    let conv = s.conversation_by_external("a", "t1").unwrap().unwrap();
    let (_, msgs) = s.conversation(&conv.id).unwrap().unwrap();
    assert_eq!(msgs.iter().map(|m| m.html.as_deref()).collect::<Vec<_>>(), [None, Some("<p>second</p>")]);
    let (_, tail) = s.conversation_tail(&conv.id, 1).unwrap().unwrap();
    assert_eq!(tail[0].html.as_deref(), Some("<p>second</p>"));
    assert_eq!(s.message(&msgs[0].id).unwrap().unwrap().html, None);
    assert_eq!(s.message_html(&msgs[0].id).unwrap().as_deref(), Some("<p>first</p>"));
    assert!(s.search("second", 10).unwrap().iter().all(|h| h.message.html.is_none()));

    // The HTML backfill fills in HTML once, for a message stored without it.
    s.ingest("a", AccountKind::Email, &msg("m3", "t1", 3, "plain only")).unwrap();
    s.ingest("a", AccountKind::Email, &html_msg("m3", "t1", 3, "from html", "<p>late</p>")).unwrap();
    s.ingest("a", AccountKind::Email, &html_msg("m3", "t1", 3, "again", "<p>ignored</p>")).unwrap();
    let (_, msgs) = s.conversation(&conv.id).unwrap().unwrap();
    assert_eq!((msgs[2].body.as_str(), msgs[2].html.as_deref()), ("from html", Some("<p>late</p>")));
    assert_eq!(s.search("html", 10).unwrap().len(), 1);

    s.remove_message("a", "m2").unwrap();
    s.delete_messages("a").unwrap();
    let left: i64 = s.read(|c| Ok(c.query_row("SELECT COUNT(*) FROM message_html", [], |r| r.get(0))?)).unwrap();
    assert_eq!(left, 0);
}

#[test]
fn html_moves_out_of_messages_in_an_old_database() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("old.sqlite");
    {
        // The layout before message_html: HTML in a column added to messages.
        let c = rusqlite::Connection::open(&path).unwrap();
        let schema = include_str!("schema.sql");
        let old = schema.get(..schema.find("CREATE TABLE IF NOT EXISTS message_html").unwrap()).unwrap().to_string()
            + schema.get(schema.find("-- Search index").unwrap()..).unwrap();
        c.execute_batch(&old).unwrap();
        c.execute_batch(
            "ALTER TABLE messages ADD COLUMN html TEXT;
             ALTER TABLE messages ADD COLUMN reactions TEXT;
             ALTER TABLE messages ADD COLUMN delivered_at INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE messages ADD COLUMN read_at INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE outbox ADD COLUMN envelope TEXT;
             ALTER TABLE outbox ADD COLUMN edited_at INTEGER;
             INSERT INTO accounts VALUES ('a', 'email', 'Work', 'me@x.test', '#000');
             INSERT INTO conversations (id, account_id, kind, external_id, title) VALUES ('c1', 'a', 'email', 't1', 'T');
             INSERT INTO messages (id, conversation_id, account_id, external_id, sender_name, sender_handle, sent_at, body, html)
               VALUES ('x1', 'c1', 'a', 'm1', 'Sam', 'sam@x.test', 1, 'quarterly numbers', '<b>quarterly</b>'),
                      ('x2', 'c1', 'a', 'm2', 'Sam', 'sam@x.test', 2, 'lunch plans', NULL),
                      ('x3', 'c1', 'a', 'm3', 'Sam', 'sam@x.test', 3, 'invoice attached', '<i>invoice</i>');
             DELETE FROM messages WHERE id = 'x2';
             PRAGMA user_version = 1;",
        )
        .unwrap();
    }
    let s = Store::open(&path).unwrap();
    let (inline, version): (i64, i64) = s
        .read(|c| {
            Ok((
                c.query_row("SELECT COUNT(*) FROM messages WHERE html IS NOT NULL", [], |r| r.get(0))?,
                c.query_row("PRAGMA user_version", [], |r| r.get(0))?,
            ))
        })
        .unwrap();
    assert_eq!((inline, version), (0, 2));
    assert_eq!(s.message_html("x1").unwrap().as_deref(), Some("<b>quarterly</b>"));
    let (_, msgs) = s.conversation("c1").unwrap().unwrap();
    assert_eq!(msgs.iter().map(|m| m.html.as_deref()).collect::<Vec<_>>(), [None, Some("<i>invoice</i>")]);
    // Search still points at the right rows after the compaction.
    let hit = s.search("invoice", 5).unwrap();
    assert_eq!(hit.len(), 1);
    assert_eq!(hit[0].message.id, "x3");
    assert_eq!(s.search("quarterly", 5).unwrap()[0].message.id, "x1");
    assert!(s.search("lunch", 5).unwrap().is_empty());
    drop(s);
    // An older build sharing the database writes HTML inline again; the next open moves it.
    {
        let c = rusqlite::Connection::open(&path).unwrap();
        c.execute_batch(
            "INSERT INTO messages (id, conversation_id, account_id, external_id, sender_name, sender_handle, sent_at, body, html)
               VALUES ('x4', 'c1', 'a', 'm4', 'Sam', 'sam@x.test', 4, 'newer', '<u>newer</u>');",
        )
        .unwrap();
    }
    let s = Store::open(&path).unwrap();
    assert_eq!(s.message_html("x3").unwrap().as_deref(), Some("<i>invoice</i>"));
    let (_, msgs) = s.conversation("c1").unwrap().unwrap();
    assert_eq!(msgs.last().unwrap().html.as_deref(), Some("<u>newer</u>"));
    let long = "<p>long</p>".repeat(200);
    s.ingest("a", AccountKind::Email, &html_msg("m5", "t9", 5, "long", &long)).unwrap();
    let id = Store::identifier(&["a", "m5"]);
    let stored: String =
        s.read(|c| Ok(c.query_row("SELECT typeof(html) FROM message_html WHERE message_id = ?1", [&id], |r| r.get(0))?)).unwrap();
    assert_eq!(stored, "blob");
    assert_eq!(s.message_html(&id).unwrap().as_deref(), Some(long.as_str()));
}

fn acct() -> Account {
    Account { id: "a".into(), kind: AccountKind::Email, label: "A".into(), self_handle: "me@x.test".into(), color_hex: "#000000".into() }
}

fn data_version(c: &rusqlite::Connection) -> i64 {
    c.query_row("PRAGMA data_version", [], |r| r.get(0)).unwrap()
}

#[test]
fn rewriting_a_cursor_with_its_value_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("s.sqlite");
    let s = Store::open(&path).unwrap();
    s.upsert_account(&acct()).unwrap();
    let watcher = rusqlite::Connection::open(&path).unwrap();
    s.set_sync_state("a", "since", "s1").unwrap();
    let before = data_version(&watcher);
    s.set_sync_state("a", "since", "s1").unwrap();
    assert_eq!(data_version(&watcher), before, "an unchanged cursor must not commit a write");
    s.set_sync_state("a", "since", "s2").unwrap();
    assert_ne!(data_version(&watcher), before);
    assert_eq!(s.sync_state("a", "since").unwrap().as_deref(), Some("s2"));
}

#[test]
fn single_connection_store_reads_and_writes() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open_single(dir.path().join("s.sqlite")).unwrap();
    s.upsert_account(&acct()).unwrap();
    s.ingest("a", AccountKind::Email, &msg("m1", "t1", 1_000, "hello")).unwrap();
    assert_eq!(s.feed(&FeedQuery { limit: 10, ..Default::default() }).unwrap().len(), 1);
    assert_eq!(s.search("hello", 10).unwrap().len(), 1);
    assert_eq!(s.accounts().unwrap().len(), 1);
}

#[test]
fn maintenance_truncates_the_wal() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("s.sqlite");
    let s = Store::open(&path).unwrap();
    s.upsert_account(&acct()).unwrap();
    let batch: Vec<IncomingMessage> = (0..300).map(|i| msg(&format!("m{i}"), "t", i, &"word ".repeat(200))).collect();
    s.ingest_batch("a", AccountKind::Email, &batch).unwrap();
    let wal = path.with_extension("sqlite-wal");
    assert!(std::fs::metadata(&wal).unwrap().len() > 0);
    assert!(s.maintain().unwrap());
    assert_eq!(std::fs::metadata(&wal).unwrap().len(), 0);
    assert_eq!(s.feed(&FeedQuery { limit: 10, ..Default::default() }).unwrap().len(), 1);
}

#[test]
fn release_memory_leaves_the_store_usable() {
    let s = Store::in_memory().unwrap();
    s.upsert_account(&acct()).unwrap();
    s.release_memory();
    assert!(s.maintain().is_ok());
}

#[test]
fn upkeep_compacts_a_mostly_empty_file_and_search_still_works() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("free.sqlite");
    let s = Store::open(&path).unwrap();
    s.write(|c| {
        c.execute_batch(
            "INSERT INTO accounts VALUES ('a', 'email', 'Work', 'me@x.test', '#000');
             INSERT INTO conversations (id, account_id, kind, external_id, title) VALUES ('c1', 'a', 'email', 't1', 'T');
             CREATE TABLE filler (b BLOB);
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 400)
               INSERT INTO filler SELECT zeroblob(65536) FROM n;
             INSERT INTO messages (id, conversation_id, account_id, external_id, sender_name, sender_handle, sent_at, body)
               VALUES ('x1', 'c1', 'a', 'm1', 'Sam', 'sam@x.test', 1, 'quarterly numbers');
             DROP TABLE filler;",
        )?;
        Ok(())
    })
    .unwrap();
    let free = |s: &Store| s.read(|c| Ok(c.query_row("PRAGMA freelist_count", [], |r| r.get::<_, i64>(0))?)).unwrap();
    assert!(free(&s) > 1000);
    assert!(s.maintain().unwrap());
    assert!(free(&s) < 50, "{}", free(&s));
    assert!(s.maintain().unwrap());
    assert_eq!(s.search("quarterly", 10).unwrap().len(), 1);
}

fn second_account(s: &Store) {
    s.upsert_account(&Account { id: "b".into(), kind: AccountKind::Email, label: "B".into(), self_handle: "b@x.test".into(), color_hex: "#000000".into() })
        .unwrap();
}

#[test]
fn purging_an_account_deletes_in_chunks_and_spares_other_accounts() {
    let s = store();
    second_account(&s);
    let batch: Vec<IncomingMessage> = (0..5).map(|i| msg(&format!("m{i}"), &format!("t{i}"), 1_000 + i, "x")).collect();
    s.ingest_batch("a", AccountKind::Email, &batch).unwrap();
    s.ingest("b", AccountKind::Email, &msg("keep", "tb", 1_000, "kept")).unwrap();

    // 5 messages in chunks of 2 take 3 transactions; 5 conversations take 3 more.
    assert_eq!(s.delete_rows_chunked("a", 2).unwrap(), 6);
    let count = |sql: &str| -> i64 { s.read(|c| Ok(c.query_row(sql, [], |r| r.get(0))?)).unwrap() };
    assert_eq!(count("SELECT COUNT(*) FROM messages WHERE account_id = 'a'"), 0);
    assert_eq!(count("SELECT COUNT(*) FROM conversations WHERE account_id = 'a'"), 0);
    assert_eq!(count("SELECT COUNT(*) FROM messages WHERE account_id = 'b'"), 1);
    assert_eq!(s.search("kept", 10).unwrap().len(), 1);

    s.ingest("a", AccountKind::Email, &msg("m9", "t9", 1_000, "x")).unwrap();
    s.delete_account("a").unwrap();
    assert_eq!(count("SELECT COUNT(*) FROM messages WHERE account_id = 'a'"), 0);
    assert_eq!(count("SELECT COUNT(*) FROM accounts WHERE id = 'a'"), 0);
}

#[test]
fn cli_and_mcp_connections_wait_ten_seconds_for_a_lock() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("s.sqlite");
    let busy = |s: &Store| -> i64 { s.read(|c| Ok(c.query_row("PRAGMA busy_timeout", [], |r| r.get(0))?)).unwrap() };
    assert_eq!(busy(&Store::open_single(&path).unwrap()), 10_000);
    assert_eq!(busy(&Store::open(&path).unwrap()), 2_000);
}

#[test]
fn read_state_from_another_device_marks_every_older_message_in_one_go() {
    let s = store();
    let batch: Vec<IncomingMessage> = (0..450).map(|i| msg(&format!("m{i}"), "t1", 1_000 + i, "x")).collect();
    s.ingest_batch("a", AccountKind::Email, &batch).unwrap();
    let conv = s.conversation_by_external("a", "t1").unwrap().unwrap();
    assert_eq!(conv.unread_count, 450);

    assert_eq!(s.mark_read_until("a", "t1", 1_000 + 439).unwrap().as_deref(), Some(conv.id.as_str()));
    assert_eq!(s.conversation_meta(&conv.id).unwrap().unwrap().unread_count, 10, "all 440 older messages, not the newest 300");
    assert_eq!(s.mark_read_until("a", "t1", 1_000 + 439).unwrap(), None, "nothing changed the second time");
    assert_eq!(s.mark_read_until("a", "missing", i64::MAX).unwrap(), None);
}

#[test]
fn a_column_another_process_already_added_counts_as_migrated() {
    let c = rusqlite::Connection::open_in_memory().unwrap();
    c.execute_batch("CREATE TABLE t (a TEXT, b TEXT);").unwrap();
    crate::store::add_column(&c, "t", "b", "TEXT").unwrap();
    crate::store::add_column(&c, "t", "c", "TEXT").unwrap();
    assert!(crate::store::add_column(&c, "missing", "c", "TEXT").is_err(), "other errors still fail");
}

#[test]
fn removing_and_adding_an_account_again_starts_without_old_cursors() {
    let s = store();
    s.set_sync_state("a", "since", "s9").unwrap();
    s.remember_undecrypted("a", "$e", "!r", "{}").unwrap();
    s.remember_relation("a", "$rel", "$target", "!r", "{}").unwrap();
    s.delete_account("a").unwrap();
    assert_eq!(s.sync_state("a", "since").unwrap(), None);
    assert_eq!(s.pending_decryption_count("a").unwrap(), 0);
    assert!(s.ready_relations("a", 10).unwrap().is_empty());

    // A connector that was still running wrote a cursor after the purge.
    s.set_sync_state("a", "since", "late").unwrap();
    assert!(s.forget_stale_state("a").unwrap());
    assert_eq!(s.sync_state("a", "since").unwrap(), None);

    // An account with stored messages keeps its cursors.
    s.upsert_account(&acct()).unwrap();
    s.ingest("a", AccountKind::Email, &msg("m1", "t1", 1_000, "x")).unwrap();
    s.set_sync_state("a", "since", "s1").unwrap();
    assert!(!s.forget_stale_state("a").unwrap());
    assert_eq!(s.sync_state("a", "since").unwrap().as_deref(), Some("s1"));
}

#[test]
fn relations_wait_for_their_target() {
    let s = store();
    s.remember_relation("a", "$edit", "$target", "!r", r#"{"x":1}"#).unwrap();
    assert!(s.ready_relations("a", 10).unwrap().is_empty());
    s.ingest("a", AccountKind::Email, &msg("$target", "!r", 1_000, "x")).unwrap();
    assert_eq!(s.ready_relations("a", 10).unwrap(), [("$edit".to_string(), "!r".to_string(), r#"{"x":1}"#.to_string())]);
    s.clear_relation("a", "$edit").unwrap();
    assert!(s.ready_relations("a", 10).unwrap().is_empty());
}

#[test]
fn a_message_dated_in_the_future_is_clamped_to_a_day_ahead() {
    let s = store();
    let now = now_millis();
    let far = now + 365 * 24 * 3600 * 1000;
    s.ingest("a", AccountKind::Email, &msg("future", "t1", far, "from a wrong clock")).unwrap();
    s.ingest("a", AccountKind::Email, &msg("soon", "t2", now + 1_000, "fine")).unwrap();
    let conv = s.conversation_by_external("a", "t1").unwrap().unwrap();
    let (_, msgs) = s.conversation(&conv.id).unwrap().unwrap();
    let day = 24 * 3600 * 1000;
    assert!(msgs[0].sent_at <= now_millis() + day && msgs[0].sent_at >= now + day - 1, "{}", msgs[0].sent_at);
    assert!(conv.last_activity <= now_millis() + day);
    let soon = s.conversation_by_external("a", "t2").unwrap().unwrap();
    assert_eq!(soon.last_activity, now + 1_000, "a date less than a day ahead is kept");
}

#[test]
fn a_damaged_database_gives_a_clear_error_and_is_kept() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("birdsong.sqlite");
    std::fs::write(&path, vec![0x5Au8; 8192]).unwrap();
    let err = Store::open(&path).err().expect("a damaged file must not open");
    assert!(matches!(err, StoreError::Damaged(..)), "{err:?}");
    let text = err.to_string();
    assert!(text.starts_with("The Birdsong database is damaged: "), "{text}");
    assert!(text.contains("birdsong.sqlite"), "{text}");
    assert_eq!(std::fs::read(&path).unwrap(), vec![0x5Au8; 8192], "nothing is deleted or rewritten");
}

mod change_log {
    use super::*;
    use ::core::prelude::v1::test;

    fn kinds(s: &Store, after: i64) -> Vec<(ChangeKind, bool)> {
        s.changes_since(after, 100).unwrap().into_iter().map(|c| (c.kind, c.deleted)).collect()
    }

    #[test]
    fn off_by_default_and_logs_nothing() {
        let s = store();
        assert!(s.change_log_state().unwrap().is_none());
        s.ingest("a", AccountKind::Email, &msg("m1", "t1", 1_000, "hi")).unwrap();
        assert!(s.changes_since(0, 100).unwrap().is_empty());
    }

    #[test]
    fn records_inserts_updates_and_deletes() {
        let s = store();
        let st = s.enable_change_log().unwrap();
        assert_eq!(st.latest, 0);
        let conv = s.ingest("a", AccountKind::Email, &msg("m1", "t1", 1_000, "hi")).unwrap().unwrap();
        let mid = Store::identifier(&["a", "m1"]);
        let changes = s.changes_since(st.floor, 100).unwrap();
        assert!(changes.iter().any(|c| c.kind == ChangeKind::Message && c.entity_id == mid && !c.deleted));
        assert!(changes.iter().any(|c| c.kind == ChangeKind::Conversation));
        // One row per entity: a second change replaces the row with a higher seq.
        let before = s.change_log_state().unwrap().unwrap().latest;
        s.mark_read(&conv, true).unwrap();
        let after = s.changes_since(before, 100).unwrap();
        assert!(after.iter().any(|c| c.kind == ChangeKind::Message && c.entity_id == mid));
        let all = s.changes_since(0, 100).unwrap();
        assert_eq!(all.iter().filter(|c| c.entity_id == mid).count(), 1);
        // Deletes leave a tombstone.
        s.remove_message("a", "m1").unwrap();
        let tomb = s.changes_since(0, 100).unwrap();
        assert!(tomb.iter().any(|c| c.entity_id == mid && c.deleted));
    }

    #[test]
    fn outbox_and_accounts_are_logged() {
        let s = store();
        let st = s.enable_change_log().unwrap();
        let item = s
            .enqueue_draft(&Draft { account_id: "a".into(), conversation_id: "c".into(), body: "x".into(), ..Default::default() })
            .unwrap();
        assert!(kinds(&s, st.latest).contains(&(ChangeKind::Outbox, false)));
        s.reject_draft(&item.id, "me").unwrap();
        let c = s.changes_since(0, 100).unwrap();
        assert_eq!(c.iter().filter(|c| c.entity_id == item.id).count(), 1);
        s.upsert_account(&Account {
            id: "b".into(),
            kind: AccountKind::Matrix,
            label: "M".into(),
            self_handle: "@me:x".into(),
            color_hex: "#000".into(),
        })
        .unwrap();
        assert!(kinds(&s, 0).contains(&(ChangeKind::Account, false)));
    }

    #[test]
    fn account_delete_cascades_into_tombstones() {
        let s = store();
        s.enable_change_log().unwrap();
        s.ingest("a", AccountKind::Email, &msg("m1", "t1", 1_000, "hi")).unwrap();
        let mid = Store::identifier(&["a", "m1"]);
        s.delete_account("a").unwrap();
        let c = s.changes_since(0, 100).unwrap();
        assert!(c.iter().any(|c| c.entity_id == mid && c.deleted));
        assert!(c.iter().any(|c| c.kind == ChangeKind::Account && c.deleted));
    }

    #[test]
    fn compaction_raises_floor_and_epoch_changes_on_restart() {
        let s = store();
        let st = s.enable_change_log().unwrap();
        s.ingest("a", AccountKind::Email, &msg("m1", "t1", 1_000, "hi")).unwrap();
        s.ingest("a", AccountKind::Email, &msg("m2", "t1", 2_000, "yo")).unwrap();
        let latest = s.change_log_state().unwrap().unwrap().latest;
        assert!(s.compact_change_log(latest).unwrap() > 0);
        let now = s.change_log_state().unwrap().unwrap();
        assert_eq!(now.floor, latest);
        assert_eq!(now.epoch, st.epoch);
        assert!(s.changes_since(0, 100).unwrap().is_empty());
        // Enabling again keeps the epoch; a restart after disable does not.
        assert_eq!(s.enable_change_log().unwrap().epoch, st.epoch);
        s.disable_change_log().unwrap();
        assert!(s.change_log_state().unwrap().is_none());
        let again = s.enable_change_log().unwrap();
        assert_ne!(again.epoch, st.epoch);
        assert!(again.floor >= latest);
    }

    #[test]
    fn window_queries() {
        let s = store();
        for i in 0..5 {
            s.ingest("a", AccountKind::Email, &msg(&format!("m{i}"), "t1", 1_000 * (i + 1), "x")).unwrap();
        }
        s.ingest("a", AccountKind::Email, &msg("old", "t2", 10, "x")).unwrap();
        let ids = s.recent_conversation_ids(500, 10).unwrap();
        assert_eq!(ids.len(), 1);
        let msgs = s.messages_since(&ids[0], 2_000, 3).unwrap();
        assert_eq!(msgs.iter().map(|m| m.sent_at).collect::<Vec<_>>(), vec![3_000, 4_000, 5_000]);
        let convs = s.conversations_by_ids(&[ids[0].clone(), "nope".into()]).unwrap();
        assert_eq!(convs.len(), 1);
        assert_eq!(convs[0].unread_count, 5);
    }
}
