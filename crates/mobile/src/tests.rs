#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use ::core::prelude::v1::test;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Weak};

use birdsong_core::{Account as CoreAccount, AccountKind, Draft, IncomingMessage, MailEnvelope, Store};
use parking_lot::Mutex;

use crate::*;

const WORK: &str = "work";
const CHAT: &str = "chat";

fn conv_id(account: &str, thread: &str) -> String {
    Store::identifier(&[account, thread])
}

fn msg(id: &str, thread: &str, at: i64, body: &str, read: bool) -> IncomingMessage {
    IncomingMessage {
        external_id: id.into(),
        thread_key: thread.into(),
        thread_title: format!("Thread {thread}"),
        participants: vec!["sam@x.test".into()],
        sender_name: "Sam".into(),
        sender_handle: "sam@x.test".into(),
        sent_at: at,
        body: body.into(),
        read,
        ..Default::default()
    }
}

/// A replica in a temp folder with two accounts:
/// - `t1` (mail): 3 unread messages, newest at 9_000.
/// - `t2` (chat): 30 read messages, newest at 8_000.
/// - `t3` (mail): archived, 1 read message.
/// - `p1`..`p4` (chat): one read message each; `p2` and `p3` share a time.
struct Fixture {
    _dir: tempfile::TempDir,
    replica: Arc<BirdsongReplica>,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Birdsong");
    let replica = BirdsongReplica::open(path.to_string_lossy().into_owned()).unwrap();
    let s = replica.store();
    for (id, kind, label) in [(WORK, AccountKind::Email, "Work"), (CHAT, AccountKind::Matrix, "Chat")] {
        s.upsert_account(&CoreAccount {
            id: id.into(),
            kind,
            label: label.into(),
            self_handle: "me@x.test".into(),
            color_hex: "#2383E2".into(),
        })
        .unwrap();
    }
    let mut mail: Vec<IncomingMessage> = (0..3)
        .map(|i| {
            let mut m = msg(&format!("m{i}"), "t1", 7_000 + i * 1_000, &format!("quarterly report part {i}"), false);
            m.subject = Some("Quarterly report".into());
            m
        })
        .collect();
    mail.push(msg("a0", "t3", 100, "old archived note", true));
    s.ingest_batch(WORK, AccountKind::Email, &mail).unwrap();
    let mut chat: Vec<IncomingMessage> =
        (0..30).map(|i| msg(&format!("c{i}"), "t2", 5_000 + i * 100, &format!("chat line {i}"), true)).collect();
    chat.push(msg("p1", "p1", 4_000, "paging one", true));
    chat.push(msg("p2", "p2", 3_000, "paging two", true));
    chat.push(msg("p3", "p3", 3_000, "paging three", true));
    chat.push(msg("p4", "p4", 2_000, "paging four", true));
    s.ingest_batch(CHAT, AccountKind::Matrix, &chat).unwrap();
    s.set_archived(&conv_id(WORK, "t3"), true).unwrap();
    Fixture { _dir: dir, replica }
}

fn draft(replica: &BirdsongReplica, body: &str) -> String {
    replica
        .store()
        .enqueue_draft(&Draft {
            account_id: WORK.into(),
            conversation_id: conv_id(WORK, "t1"),
            conversation_external_id: "t1".into(),
            conversation_title: "Thread t1".into(),
            network: Some("email".into()),
            body: body.into(),
            created_by: "agent".into(),
            envelope: Some(MailEnvelope {
                to: vec!["sam@x.test".into()],
                subject: "Re: Quarterly report".into(),
                ..Default::default()
            }),
        })
        .unwrap()
        .id
}

fn all_pages(r: &BirdsongReplica, filter: ConversationFilter, account: Option<&str>, limit: u32) -> Vec<String> {
    let mut ids = vec![];
    let mut cursor = None;
    loop {
        let page = r.conversations(filter, account.map(String::from), limit, cursor).unwrap();
        assert!(page.items.len() <= limit as usize);
        ids.extend(page.items.into_iter().map(|c| c.id));
        match page.next_cursor {
            Some(c) => cursor = Some(c),
            None => return ids,
        }
    }
}

#[derive(Default)]
struct Recorder(Mutex<Vec<StoreChange>>);

impl ChangeListener for Recorder {
    fn on_change(&self, changes: Vec<StoreChange>) {
        self.0.lock().extend(changes);
    }
}

impl Recorder {
    fn take(&self) -> Vec<StoreChange> {
        std::mem::take(&mut *self.0.lock())
    }
}

#[test]
fn open_creates_the_database_and_reopens_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nested/Birdsong");
    let r = BirdsongReplica::open(path.to_string_lossy().into_owned()).unwrap();
    r.store()
        .upsert_account(&CoreAccount {
            id: WORK.into(),
            kind: AccountKind::Email,
            label: "Work".into(),
            self_handle: "me@x.test".into(),
            color_hex: "#000000".into(),
        })
        .unwrap();
    drop(r);
    assert!(path.join("birdsong.sqlite").exists());
    let r = BirdsongReplica::open(path.to_string_lossy().into_owned()).unwrap();
    let accounts = r.accounts().unwrap();
    assert_eq!(accounts.len(), 1);
    assert_eq!(accounts[0].kind, ConversationKind::Email);
    assert!(matches!(BirdsongReplica::open("  ".into()), Err(MobileError::Invalid { .. })));
}

#[test]
fn inbox_pages_cover_every_conversation_once_in_order() {
    let f = fixture();
    let expected = vec![
        conv_id(WORK, "t1"),
        conv_id(CHAT, "t2"),
        conv_id(CHAT, "p1"),
        // p2 and p3 share a time; the id breaks the tie, highest first.
        std::cmp::max(conv_id(CHAT, "p2"), conv_id(CHAT, "p3")),
        std::cmp::min(conv_id(CHAT, "p2"), conv_id(CHAT, "p3")),
        conv_id(CHAT, "p4"),
    ];
    for limit in [1, 2, 3, 6, 50] {
        assert_eq!(all_pages(&f.replica, ConversationFilter::Inbox, None, limit), expected, "limit {limit}");
    }
    let first = f.replica.conversations(ConversationFilter::Inbox, None, 50, None).unwrap();
    assert!(first.next_cursor.is_none());
    let t1 = &first.items[0];
    assert_eq!(t1.kind, ConversationKind::Email);
    assert_eq!(t1.unread_count, 3);
    assert_eq!(t1.preview, "quarterly report part 2");
    assert_eq!(t1.account_label, "Work");
    assert_eq!(t1.participants, vec!["sam@x.test".to_string()]);
}

#[test]
fn filters_unread_archived_and_account() {
    let f = fixture();
    assert_eq!(all_pages(&f.replica, ConversationFilter::Unread, None, 10), vec![conv_id(WORK, "t1")]);
    assert_eq!(all_pages(&f.replica, ConversationFilter::Archived, None, 10), vec![conv_id(WORK, "t3")]);
    assert_eq!(all_pages(&f.replica, ConversationFilter::Inbox, Some(WORK), 10), vec![conv_id(WORK, "t1")]);
    assert_eq!(all_pages(&f.replica, ConversationFilter::Inbox, Some(CHAT), 10).len(), 5);
    let one = f.replica.conversation(conv_id(WORK, "t3")).unwrap().unwrap();
    assert!(one.archived);
    assert!(f.replica.conversation("missing".into()).unwrap().is_none());
}

#[test]
fn a_bad_cursor_is_an_error() {
    let f = fixture();
    for bad in ["", "nocolon", "x:id"] {
        let r = f.replica.conversations(ConversationFilter::Inbox, None, 5, Some(bad.into()));
        assert!(matches!(r, Err(MobileError::Invalid { .. })), "{bad}");
    }
}

#[test]
fn messages_page_backwards_through_a_conversation() {
    let f = fixture();
    let conv = conv_id(CHAT, "t2");
    let first = f.replica.messages(conv.clone(), None, 10).unwrap();
    assert_eq!(first.messages.len(), 10);
    assert!(first.has_older);
    assert_eq!(first.messages.last().unwrap().body, "chat line 29");
    assert_eq!(first.messages[0].body, "chat line 20");
    let mut all = first.messages;
    let mut has_older = true;
    while has_older {
        let before = all[0].id.clone();
        let page = f.replica.messages(conv.clone(), Some(before), 7).unwrap();
        has_older = page.has_older;
        all.splice(0..0, page.messages);
    }
    let bodies: Vec<String> = all.iter().map(|m| m.body.clone()).collect();
    let expected: Vec<String> = (0..30).map(|i| format!("chat line {i}")).collect();
    assert_eq!(bodies, expected);
    assert!(all.iter().all(|m| m.conversation_id == conv && m.read));
}

#[test]
fn messages_reject_missing_or_foreign_ids() {
    let f = fixture();
    assert!(matches!(f.replica.messages("nope".into(), None, 5), Err(MobileError::NotFound { .. })));
    let foreign = Store::identifier(&[WORK, "m0"]);
    let r = f.replica.messages(conv_id(CHAT, "t2"), Some(foreign), 5);
    assert!(matches!(r, Err(MobileError::Invalid { .. })));
    let r = f.replica.messages(conv_id(CHAT, "t2"), Some("gone".into()), 5);
    assert!(matches!(r, Err(MobileError::NotFound { .. })));
}

#[test]
fn search_finds_messages_with_their_conversation() {
    let f = fixture();
    let hits = f.replica.search("quarterly".into(), 10).unwrap();
    assert_eq!(hits.len(), 3);
    assert!(hits.iter().all(|h| h.conversation_title == "Thread t1" && h.conversation_kind == ConversationKind::Email));
    assert_eq!(hits[0].message.subject.as_deref(), Some("Quarterly report"));
    assert!(f.replica.search("   ".into(), 10).unwrap().is_empty());
    assert_eq!(f.replica.search("paging".into(), 2).unwrap().len(), 2);
}

#[test]
fn drafts_hide_while_a_decision_is_on_its_way_and_return_if_it_fails() {
    let f = fixture();
    let r = &f.replica;
    let d1 = draft(r, "Thanks, will read it.");
    let d2 = draft(r, "Second");
    let pending = r.pending_drafts().unwrap();
    assert_eq!(pending.len(), 2);
    let item = pending.iter().find(|d| d.id == d1).unwrap();
    assert_eq!(item.to, vec!["sam@x.test".to_string()]);
    assert_eq!(item.subject.as_deref(), Some("Re: Quarterly report"));
    assert_eq!(r.counts().unwrap().drafts_pending, 2);

    let cmd = r.approve_draft(d1.clone(), Some("Thanks!".into())).unwrap();
    r.discard_draft(d2.clone()).unwrap();
    assert!(r.pending_drafts().unwrap().is_empty());
    // A second decision on the same draft is refused.
    assert!(matches!(r.discard_draft(d1.clone()), Err(MobileError::Invalid { .. })));
    assert!(matches!(r.approve_draft("missing".into(), None), Err(MobileError::NotFound { .. })));
    assert!(matches!(r.approve_draft(d1.clone(), Some(" ".into())), Err(MobileError::Invalid { .. })));

    r.mark_failed(&cmd, "draft changed on the Mac").unwrap();
    let back = r.pending_drafts().unwrap();
    assert_eq!(back.iter().map(|d| d.id.clone()).collect::<Vec<_>>(), vec![d1.clone()]);
    let failed = r.queued_commands(Some(d1.clone())).unwrap();
    assert_eq!(failed[0].status, CommandStatus::Failed);
    assert_eq!(failed[0].error.as_deref(), Some("draft changed on the Mac"));
    assert_eq!(failed[0].command, OutboxCommand::ApproveDraft { draft_id: d1.clone(), body: Some("Thanks!".into()) });

    assert!(r.retry_command(cmd.clone()).unwrap());
    assert!(!r.retry_command(cmd.clone()).unwrap());
    assert!(r.pending_drafts().unwrap().is_empty());
    r.mark_failed(&cmd, "again").unwrap();
    assert!(r.dismiss_command(cmd.clone()).unwrap());
    assert!(r.queued_commands(Some(d1.clone())).unwrap().is_empty());
    assert_eq!(r.pending_drafts().unwrap().len(), 1);

    // A draft the Mac already sent cannot be decided again.
    r.store().set_outbox_status(&d1, birdsong_core::OutboxStatus::Sent, None).unwrap();
    assert!(matches!(r.approve_draft(d1, None), Err(MobileError::Invalid { .. })));
}

#[test]
fn sends_queue_in_order_and_leave_once_delivered() {
    let f = fixture();
    let r = &f.replica;
    let conv = conv_id(CHAT, "t2");
    assert!(matches!(r.send_message(conv.clone(), "  ".into()), Err(MobileError::Invalid { .. })));
    assert!(matches!(r.send_message("nope".into(), "hi".into()), Err(MobileError::NotFound { .. })));
    let a = r.send_message(conv.clone(), "first".into()).unwrap();
    let b = r.send_message(conv.clone(), "second".into()).unwrap();
    let other = r.send_message(conv_id(WORK, "t1"), "mail reply".into()).unwrap();

    let mine = r.queued_commands(Some(conv.clone())).unwrap();
    assert_eq!(mine.iter().map(|c| c.id.clone()).collect::<Vec<_>>(), vec![a.clone(), b.clone()]);
    assert!(mine.iter().all(|c| c.status == CommandStatus::Queued));
    let out = r.pending_commands(10).unwrap();
    assert_eq!(out.iter().map(|c| c.id.clone()).collect::<Vec<_>>(), vec![a.clone(), b.clone(), other.clone()]);
    assert!(out.windows(2).all(|w| w[0].seq < w[1].seq));
    assert_eq!(r.pending_commands(1).unwrap().len(), 1);

    r.mark_delivered(&[a.clone(), "unknown-is-skipped".into()]).unwrap();
    r.mark_delivered(std::slice::from_ref(&a)).unwrap();
    assert_eq!(r.queued_commands(Some(conv.clone())).unwrap().len(), 1);
    assert_eq!(r.pending_commands(10).unwrap().len(), 2);
    // Delivered rows stay until pruned.
    assert_eq!(r.prune_delivered(0).unwrap(), 0);
    assert_eq!(r.prune_delivered(i64::MAX).unwrap(), 1);
}

#[test]
fn read_archive_and_mute_show_at_once_and_survive_a_stale_snapshot() {
    let f = fixture();
    let r = &f.replica;
    let t1 = conv_id(WORK, "t1");
    let read = r.mark_read(t1.clone(), true).unwrap();
    let archive = r.set_archived(t1.clone(), true).unwrap();
    r.set_muted(t1.clone(), true).unwrap();
    let now = r.conversation(t1.clone()).unwrap().unwrap();
    assert_eq!((now.unread_count, now.archived, now.muted), (0, true, true));
    assert!(all_pages(r, ConversationFilter::Unread, None, 10).is_empty());

    // The Mac's snapshot from before it saw the commands says otherwise.
    r.apply_remote(|s| {
        s.set_archived(&t1, false)?;
        s.set_muted(&t1, false)?;
        s.ingest(WORK, AccountKind::Email, &msg("m9", "t1", 20_000, "new mail", false))?;
        Ok(vec![StoreChange::Conversations { ids: vec![t1.clone()] }])
    })
    .unwrap();
    let now = r.conversation(t1.clone()).unwrap().unwrap();
    assert_eq!((now.unread_count, now.archived, now.muted), (0, true, true));

    // Once the Mac has them, its state wins.
    let all: Vec<String> = r.pending_commands(10).unwrap().into_iter().map(|c| c.id).collect();
    assert!(all.contains(&read) && all.contains(&archive));
    r.mark_delivered(&all).unwrap();
    r.apply_remote(|s| {
        s.set_archived(&t1, false)?;
        Ok(vec![])
    })
    .unwrap();
    assert!(!r.conversation(t1.clone()).unwrap().unwrap().archived);
    assert!(matches!(r.set_muted("nope".into(), true), Err(MobileError::NotFound { .. })));
}

#[test]
fn listeners_hear_changes_until_cancelled_or_released() {
    let f = fixture();
    let r = &f.replica;
    let rec = Arc::new(Recorder::default());
    let sub = r.subscribe(rec.clone());
    let conv = conv_id(CHAT, "t2");
    r.send_message(conv.clone(), "hi".into()).unwrap();
    assert_eq!(rec.take(), vec![StoreChange::Commands, StoreChange::Messages { conversation_id: conv.clone() }]);
    r.set_archived(conv.clone(), true).unwrap();
    assert_eq!(rec.take(), vec![StoreChange::Commands, StoreChange::Conversations { ids: vec![conv.clone()] }]);
    r.apply_remote(|_| Ok(vec![StoreChange::All])).unwrap();
    let got = rec.take();
    assert_eq!(got[0], StoreChange::All);
    // A refused call tells nobody anything.
    let _ = r.send_message(conv.clone(), "".into());
    assert!(rec.take().is_empty());

    sub.cancel();
    r.set_muted(conv.clone(), true).unwrap();
    assert!(rec.take().is_empty());

    let rec2 = Arc::new(Recorder::default());
    let sub2 = r.subscribe(rec2.clone());
    drop(sub2);
    r.set_muted(conv, false).unwrap();
    assert!(rec2.take().is_empty());
}

#[derive(Default)]
struct FakeSync {
    pokes: AtomicUsize,
    replica: Mutex<Option<Weak<BirdsongReplica>>>,
}

impl SyncEngine for FakeSync {
    fn attached(&self, replica: Weak<BirdsongReplica>) {
        *self.replica.lock() = Some(replica);
    }

    fn commands_queued(&self) {
        self.pokes.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn an_attached_sync_engine_is_told_about_new_commands() {
    let f = fixture();
    let engine = Arc::new(FakeSync::default());
    f.replica.attach_sync(engine.clone());
    let conv = conv_id(CHAT, "t2");
    let id = f.replica.send_message(conv, "hello".into()).unwrap();
    assert_eq!(engine.pokes.load(Ordering::SeqCst), 1);
    // The engine drains through its weak handle.
    let replica = engine.replica.lock().clone().unwrap().upgrade().unwrap();
    let batch = replica.pending_commands(10).unwrap();
    assert_eq!(batch[0].id, id);
    replica.mark_failed(&id, "offline").unwrap();
    assert!(f.replica.retry_command(id).unwrap());
    assert_eq!(engine.pokes.load(Ordering::SeqCst), 2);
}

#[test]
fn command_payloads_have_a_stable_json_shape() {
    // The sync layer may carry these to the Mac as they are stored.
    let c = OutboxCommand::SendMessage { conversation_id: "c1".into(), body: "hi".into() };
    assert_eq!(serde_json::to_string(&c).unwrap(), r#"{"type":"send_message","conversation_id":"c1","body":"hi"}"#);
    let c = OutboxCommand::ApproveDraft { draft_id: "d".into(), body: None };
    assert_eq!(serde_json::to_string(&c).unwrap(), r#"{"type":"approve_draft","draft_id":"d","body":null}"#);
    let back: OutboxCommand = serde_json::from_str(r#"{"type":"mute","conversation_id":"c","muted":true}"#).unwrap();
    assert_eq!(back, OutboxCommand::Mute { conversation_id: "c".into(), muted: true });
}

#[test]
fn counts_match_the_fixture() {
    let f = fixture();
    let c = f.replica.counts().unwrap();
    assert_eq!((c.total, c.unread, c.mail_total, c.mail_unread, c.drafts_pending), (6, 1, 1, 1, 0));
}
