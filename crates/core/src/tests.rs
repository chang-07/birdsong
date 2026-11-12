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
