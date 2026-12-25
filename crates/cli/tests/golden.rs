#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

mod common;

use birdsong_core::OutboxStatus;
use common::*;
use serde_json::{Value, json};

fn redact(s: &str) -> String {
    regex::Regex::new(r"[0-9A-F]{8}-[0-9A-F]{4}-[0-9A-F]{4}-[0-9A-F]{4}-[0-9A-F]{12}").unwrap().replace_all(s, "<ID>").into_owned()
}

fn ok(env: &Env, name: &str, args: Value) -> String {
    let (text, err) = env.call(name, args);
    assert!(!err, "{name} failed: {text}");
    text
}

fn err(env: &Env, name: &str, args: Value) -> String {
    let (text, err) = env.call(name, args);
    assert!(err, "{name} should fail: {text}");
    text
}

#[test]
fn protocol_matches_swift() {
    let env = Env::new();
    let replies = env.mcp(&[
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        json!({"jsonrpc": "2.0", "id": "x", "method": "ping"}),
        json!({"jsonrpc": "2.0", "id": 3, "method": "bogus"}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 4, "method": "initialize", "params": {"protocolVersion": "2024-11-05"}}),
    ]);
    assert_eq!(replies.len(), 5);
    let init: Value = serde_json::from_str(include_str!("fixtures/swift-initialize.json")).unwrap();
    let list: Value = serde_json::from_str(include_str!("fixtures/swift-tools-list.json")).unwrap();
    assert_eq!(replies[0], json!({"jsonrpc": "2.0", "id": 1, "result": init}));
    assert_eq!(replies[1]["result"], list);
    assert_eq!(replies[2], json!({"jsonrpc": "2.0", "id": "x", "result": {}}));
    assert_eq!(replies[3], json!({"jsonrpc": "2.0", "id": 3, "error": {"code": -32601, "message": "method not found: bogus"}}));
    assert_eq!(replies[4]["result"]["protocolVersion"], "2024-11-05");
}

#[test]
fn malformed_input_gets_errors_not_crashes() {
    let env = Env::new();
    let mut input = Vec::new();
    for line in [
        "garbage",
        "[1,2]",
        "42",
        "{\"id\": 1, \"method\": 7}",
        "{\"id\": 2, \"method\": \"tools/call\", \"params\": [1]}",
        "{\"id\": 3, \"method\": \"tools/call\", \"params\": {\"name\": 5, \"arguments\": \"x\"}}",
        "{\"id\": 4, \"method\": \"tools/call\", \"params\": {\"name\": \"list_outbox\", \"arguments\": {\"limit\": 1e308, \"pending_only\": {\"a\": 1}}}}",
        "{\"id\": 5, \"method\": \"tools/call\", \"params\": {\"name\": \"search\", \"arguments\": {\"query\": [\"x\"], \"limit\": -99999999999999999999}}}",
        "{\"id\": 6, \"method\": \"tools/call\", \"params\": {\"name\": \"read_chat\", \"arguments\": {\"chat\": {\"x\": 1}, \"limit\": \"lots\"}}}",
        "{\"id\": 7, \"method\": \"tools/call\", \"params\": {\"name\": \"list_chats\", \"arguments\": {\"limit\": 9223372036854775807, \"unread_only\": \"maybe\"}}}",
        "{\"id\": 8, \"method\": \"tools/call\", \"params\": {\"name\": \"read_mail\", \"arguments\": {\"uid\": -5, \"account\": \"work\"}}}",
        "{\"id\": 9, \"method\": \"tools/call\", \"params\": {\"name\": \"list_events\", \"arguments\": {\"days\": -3}}}",
        "   ",
        "",
    ] {
        input.extend_from_slice(line.as_bytes());
        input.push(b'\n');
    }
    input.extend_from_slice(&[0xFF, 0xFE, b'\n']);
    input.extend_from_slice(b"{\"id\": 10, \"method\": \"ping\"}");
    let r = env.mcp_raw(&input);
    let codes: Vec<Value> = r.iter().map(|v| v["error"]["code"].clone()).collect();
    assert_eq!(codes[..4], [json!(-32700), json!(-32600), json!(-32600), json!(-32601)]);
    assert_eq!(r[3]["id"], 1);
    assert_eq!(r[4]["result"]["content"][0]["text"].as_str().unwrap().split(';').next(), Some("unknown tool "));
    assert_eq!(r[5]["result"]["isError"], true);
    assert_eq!(r[6]["result"]["content"][0]["text"], "(outbox empty)");
    assert_eq!(r[7]["result"]["content"][0]["text"], "missing query: words, a sender name or an address");
    assert_eq!(r[8]["result"]["content"][0]["text"], "missing chat: a chat id from list_chats/search, or a chat name");
    assert!(r[9]["result"]["content"][0]["text"].as_str().unwrap().contains("[WhatsApp] Sam Rivera"));
    assert_eq!(r[10]["result"]["content"][0]["text"], "pass account + uid (from list_mail) or message_id (from search)");
    assert_eq!(
        r[11]["result"]["content"][0]["text"],
        "no calendar is connected; open Birdsong › Calendar and link Google, Outlook or the Calendar app"
    );
    assert_eq!(r[12]["error"]["code"], -32700);
    assert_eq!(r[13], json!({"jsonrpc": "2.0", "id": 10, "result": {}}));
    assert_eq!(r.len(), 14);
}

#[test]
fn list_accounts() {
    let env = Env::new();
    assert_eq!(
        ok(&env, "list_accounts", json!({})),
        "chat  WhatsApp  Alex Li  [connected]
chat  Discord  chang  [connected]
chat  iMessage/SMS  (Messages app)
mail  account=work  me@work.example
mail  account=old  me@old.example  (read-only, cannot send)"
    );
}

#[test]
fn search() {
    let env = Env::new();
    assert_eq!(
        ok(&env, "search", json!({"query": "invoice"})),
        "chat · Sam Rivera · today 14:30 · Sam Rivera
    did the invoice land?
    → read_chat chat=!room1:beeper.com
mail · Work · today 14:00 · me
    Re: Quarterly invoice — Thanks, will check the invoice today.
    → read_mail account=work message_id=<m2@work.example>
mail · Work · today 13:00 · Ann Lee <ann@client.example>
    Quarterly invoice — Hi, the quarterly invoice is attached. Please confirm by Friday.
    → read_mail account=work message_id=<m1@client.example>
chat · [iMessage] Climbing crew · Thu Nov 5 15:00 · +15550111
    invoice for the gym?
    → read_chat chat=iMessage;+;chat123"
    );
    assert_eq!(
        ok(&env, "search", json!({"q": "friday dinner", "source": "chats"})),
        "chat · [iMessage] Test Person · today 12:00 · Test Person
    Dinner on Friday?
    → read_chat chat=iMessage;-;+15550100
chat · [iMessage] +15550111 · yesterday 13:00 · +15550111
    Friday dinner works
    → read_chat chat=iMessage;-;+15550111"
    );
    assert_eq!(
        ok(&env, "search", json!({"text": "invoice", "source": "mail", "limit": "1"})),
        "mail · Work · today 14:00 · me
    Re: Quarterly invoice — Thanks, will check the invoice today.
    → read_mail account=work message_id=<m2@work.example>
(1 more; raise limit or add words)"
    );
    assert_eq!(
        ok(&env, "search", json!({"query": "zzzz"})),
        "No messages matched \"zzzz\". Search covers mail and chats Birdsong has synced plus iMessage. Try fewer or different words, a first name, or list_chats query=… to match a chat title."
    );
    assert_eq!(err(&env, "search", json!({"query": "   "})), "missing query: words, a sender name or an address");
}

#[test]
fn list_chats() {
    let env = Env::new();
    assert_eq!(
        ok(&env, "list_chats", json!({})),
        "● 1 unread · [WhatsApp] Sam Rivera · today 14:40 · id=!room1:beeper.com
    me: yes, paying it today
● 1 unread · [iMessage] Test Person · today 13:00 · id=iMessage;-;+15550100
    Test Person: [attachment]
[Messenger] Book Club · yesterday 14:00 · id=!room2:beeper.com
    Priya: Next book: Dune. Bring snacks
● 1 unread · [SMS] +15550111 · yesterday 14:00 · id=iMessage;-;+15550111
    +15550111: unrelated
[Discord] Gaming · Sun Nov 8 15:00 · id=!dc1:beeper.com
[iMessage] Climbing crew · Thu Nov 5 15:00 · id=iMessage;+;chat123
    +15550111: invoice for the gym?"
    );
    assert_eq!(
        ok(&env, "list_chats", json!({"name": "renee", "network": "whatsapp"})),
        "No chat title matched \"renee\". Closest: Sam Rivera [WhatsApp] id=!room1:beeper.com
To find messages by content or sender, use search."
    );
    assert_eq!(
        ok(&env, "list_chats", json!({"query": "sam"})),
        "● 1 unread · [WhatsApp] Sam Rivera · today 14:40 · id=!room1:beeper.com
    me: yes, paying it today
[Discord] Gaming · Sun Nov 8 15:00 · id=!dc1:beeper.com"
    );
    assert_eq!(
        ok(&env, "list_chats", json!({"source": "sms", "unread": 1})),
        "● 1 unread · [iMessage] Test Person · today 13:00 · id=iMessage;-;+15550100
    Test Person: [attachment]
● 1 unread · [SMS] +15550111 · yesterday 14:00 · id=iMessage;-;+15550111
    +15550111: unrelated"
    );
    assert_eq!(
        ok(&env, "list_chats", json!({"limit": 1, "source": "beeper"})),
        "● 1 unread · [WhatsApp] Sam Rivera · today 14:40 · id=!room1:beeper.com
    me: yes, paying it today
(2 more; raise limit or pass query)"
    );
    assert_eq!(ok(&env, "list_chats", json!({"source": "beeper", "unread_only": true, "network": "discord"})), "No unread chats.");
}

#[test]
fn read_chat() {
    let env = Env::new();
    assert_eq!(
        ok(&env, "read_chat", json!({"chat": "test person"})),
        "Test Person [iMessage] id=iMessage;-;+15550100 · 1 unread
today 12:00  Test Person: Dinner on Friday?
today 12:30  me: sounds good
today 13:00  Test Person:  [image/jpeg: IMG_0001.jpeg]"
    );
    assert_eq!(
        ok(&env, "read_chat", json!({"chat_id": "!room1:beeper.com", "limit": 2})),
        "Sam Rivera [WhatsApp] id=!room1:beeper.com · 1 unread
today 14:30  Sam Rivera: did the invoice land? [img: receipt.png] [file: attachment]
today 14:40  me: yes, paying it today"
    );
    assert_eq!(
        ok(&env, "read_chat", json!({"name": "climbng", "limit": 1})),
        "Climbing crew [iMessage] id=iMessage;+;chat123
Thu Nov 5 15:00  +15550111: invoice for the gym?"
    );
    assert_eq!(err(&env, "read_chat", json!({"id": "Book"})), "Beeper API 404: {\"error\":\"no such chat\"}");
    assert_eq!(
        err(&env, "read_chat", json!({"chat": "nobody here"})),
        "No chat matched \"nobody here\". Closest: Book Club [Messenger] id=!room2:beeper.com; Climbing crew [iMessage] id=iMessage;+;chat123; Sam Rivera [WhatsApp] id=!room1:beeper.com; Test Person [iMessage] id=iMessage;-;+15550100; +15550111 [SMS] id=iMessage;-;+15550111. Use list_chats query=… or search to find it."
    );
}

#[test]
fn mail_tools() {
    let env = Env::new();
    assert_eq!(
        ok(&env, "list_mail", json!({})),
        "## account=work  me@work.example
uid 12 · 2025-01-15 · news@news.example — Weekly digest
    Café news Line two
● uid 11 · yesterday 14:30 · Bob Stone <bob@vendor.example> — Café order
    Your café order View is ready. Pick up & enjoy.
uid 10 · today 13:00 · Ann Lee <ann@client.example> — Quarterly invoice
    Hi, the quarterly invoice is attached. Please confirm by Friday.
## account=old  me@old.example
(empty)"
    );
    assert_eq!(
        ok(&env, "list_mail", json!({"account": "WORK", "unread": "true", "limit": 1})),
        "## account=work  me@work.example
● uid 11 · yesterday 14:30 · Bob Stone <bob@vendor.example> — Café order
    Your café order View is ready. Pick up & enjoy."
    );
    assert_eq!(
        err(&env, "list_mail", json!({"account": "nope"})),
        "no mail account matches \"nope\"; accounts: work (me@work.example), old (me@old.example)"
    );
    assert_eq!(
        ok(&env, "read_mail", json!({"account": "work", "uid": "11"})),
        "account=work uid=11 · unread
From: Bob Stone <bob@vendor.example>
To: me@work.example, ann@client.example
Cc: carol@vendor.example
Subject: Café order
Date: yesterday 14:30

Your café order View is ready. Pick up & enjoy."
    );
    assert_eq!(
        ok(&env, "read_mail", json!({"account": "me@work.example", "uid": 12})),
        "account=work uid=12
From: news@news.example <news@news.example>
To: me@work.example
Subject: Weekly digest
Date: 2025-01-15
Attachments: digest.pdf (application/pdf, 9 B)

Café news

Line two"
    );
    assert_eq!(
        ok(&env, "read_mail", json!({"messageID": "<m1@client.example>"})),
        "account=work uid=10
From: Ann Lee <ann@client.example>
To: me@work.example
Subject: Quarterly invoice
Date: today 13:00

Hi,

the quarterly invoice is attached.

Please confirm by Friday."
    );
    assert_eq!(
        err(&env, "read_mail", json!({"uid": 11})),
        "uid is per account; pass account too (the account=… line above it in list_mail): work, old"
    );
    assert_eq!(
        err(&env, "read_mail", json!({"account": "work", "uid": 99})),
        "uid 99 not found in work (me@work.example); run list_mail account=work for current uids"
    );
    assert_eq!(
        err(&env, "read_mail", json!({"message_id": "<gone@x>"})),
        "message_id <gone@x> is not in any inbox (it may be archived or in another folder)"
    );
}

#[test]
fn drafts_only_queue_and_never_send() {
    let env = Env::new();
    let before = writes();
    let a = ok(&env, "draft_message", json!({"chat": "Test Person", "body": "  see you then  "}));
    assert_eq!(redact(&a), "Queued draft <ID> [pending] to iMessage · Test Person. Not sent: the user approves it in Birdsong's Drafts.");
    let b = ok(&env, "draft_message", json!({"chat_id": "!dc1:beeper.com", "message": "gg"}));
    assert_eq!(
        redact(&b),
        "Queued draft <ID> [pending] to Discord · Gaming. Not sent: the user approves it in Birdsong's Drafts."
    );
    let c = ok(&env, "draft_email", json!({"from": "work", "to": "a@x.example, b@y.example", "cc": ["c@z.example"], "subject": "Hi", "body": "Hello"}));
    assert_eq!(
        redact(&c),
        "Queued draft <ID> [pending] email from me@work.example to a@x.example, b@y.example cc c@z.example, subject \"Hi\". Not sent: the user approves it in Birdsong's Drafts."
    );
    let d = ok(&env, "draft_email_reply", json!({"account": "work", "uid": 11, "text": "On it", "all": "yes"}));
    assert_eq!(
        redact(&d),
        "Queued draft <ID> [pending] email from me@work.example to billing@vendor.example cc ann@client.example, carol@vendor.example, subject \"Re: Café order\". Not sent: the user approves it in Birdsong's Drafts."
    );
    let e = ok(&env, "draft_email_reply", json!({"message_id": "<m1@client.example>", "body": "Confirmed"}));
    assert_eq!(
        redact(&e),
        "Queued draft <ID> [pending] email from me@work.example to ann@client.example, subject \"Re: Quarterly invoice\". Not sent: the user approves it in Birdsong's Drafts."
    );

    assert_eq!(err(&env, "draft_message", json!({"chat": "jordan", "body": "x"})).split('.').next(), Some("No chat matched \"jordan\""));
    // A draft needs whole words: one letter that only starts or sits inside titles picks nothing.
    assert!(err(&env, "draft_message", json!({"chat": "i", "body": "x"})).starts_with("No chat matched \"i\". Closest: "));
    assert_eq!(err(&env, "draft_message", json!({"chat": "Test Person", "body": " \n "})), "missing body: the message text");
    assert_eq!(err(&env, "draft_email", json!({"to": ["a@x.example"], "subject": "Hi", "body": "Hello"})), "pass account: one of work (me@work.example), old (me@old.example)");
    assert_eq!(
        err(&env, "draft_email", json!({"account": "old", "to": ["a@x.example"], "subject": "Hi", "body": "Hello"})),
        "me@old.example cannot send (no SMTP settings); pick another account"
    );
    assert_eq!(
        err(&env, "draft_email", json!({"account": "work", "to": ["Ann", "a@b.c"], "subject": "Hi", "body": "Hello"})),
        "not email addresses: Ann. Look the address up with search first."
    );
    assert_eq!(err(&env, "draft_email", json!({"account": "work", "to": [], "subject": "Hi", "body": "Hello"})), "to is empty: pass at least one recipient address");
    assert_eq!(err(&env, "draft_email", json!({"account": "work", "to": ["a@b.c"], "body": "Hello"})), "missing subject: a subject line");
    assert!(err(&env, "approve", json!({"id": "x"})).starts_with("unknown tool approve; available: search, list_chats"));

    let store = env.store();
    let items = store.outbox(None).unwrap();
    assert_eq!(items.len(), 5);
    assert!(items.iter().all(|i| i.status == OutboxStatus::Pending && i.approved_at.is_none() && i.sent_at.is_none()));
    let by = |t: &str| items.iter().find(|i| i.conversation_title.starts_with(t)).unwrap();
    let imsg = by("Test Person");
    assert_eq!((imsg.account_id.as_str(), imsg.body.as_str(), imsg.created_by.as_str()), ("imessage", "see you then", "mcp-client"));
    assert_eq!(imsg.conversation_external_id, "iMessage;-;+15550100");
    let reply = by("Re: Café order");
    let env_ = reply.envelope.as_ref().unwrap();
    assert_eq!(env_.in_reply_to.as_deref(), Some("<b11@vendor.example>"));
    assert_eq!(env_.references, vec!["<root@vendor.example>", "<b11@vendor.example>"]);
    assert_eq!(reply.conversation_id, "<b11@vendor.example>");
    let fresh = by("Hi → ");
    assert!(fresh.conversation_id.starts_with("new-"));
    assert_eq!(fresh.conversation_external_id, "");

    let id = imsg.id.clone();
    let (code, out, stderr) = env.cli(&["approve", &id]);
    assert_eq!((code, out.as_str()), (1, ""));
    assert!(stderr.starts_with("error: approve is not available from the CLI"));
    assert_eq!(store.outbox_item(&id).unwrap().unwrap().status, OutboxStatus::Pending);
    assert_eq!(writes(), before, "the CLI must never send or mutate a remote");

    assert_eq!(
        redact(&ok(&env, "list_outbox", json!({"pending": true, "limit": 1}))).lines().count(),
        3
    );
    assert!(redact(&ok(&env, "list_outbox", json!({"limit": 1}))).ends_with("(4 older; raise limit)"));
    let (code, out, _) = env.cli(&["reject", &id]);
    assert_eq!((code, out.as_str()), (0, format!("rejected {id}\n").as_str()));
    assert_eq!(store.outbox_item(&id).unwrap().unwrap().status, OutboxStatus::Rejected);
    let (code, _, stderr) = env.cli(&["reject", &id]);
    assert_eq!((code, stderr), (1, format!("error: outbox item {id} is rejected, not pending\n")));
}

#[test]
fn list_outbox_format() {
    let env = Env::new();
    assert_eq!(ok(&env, "list_outbox", json!({})), "(outbox empty)");
    assert_eq!(ok(&env, "list_outbox", json!({"pending_only": "1"})), "No pending drafts.");
    ok(&env, "draft_message", json!({"chat": "Test Person", "body": "line one\nline two"}));
    let store = env.store();
    let id = store.outbox(None).unwrap()[0].id.clone();
    store.set_outbox_status(&id, OutboxStatus::Failed, Some("Messages is not running")).unwrap();
    assert_eq!(
        ok(&env, "list_outbox", json!({})),
        format!("{id}  [failed]  iMessage · Test Person\n    line one\n    line two\n    error: Messages is not running")
    );
}

#[test]
fn drafts_record_the_origin_and_read_only_servers_cannot_draft() {
    let env = Env::new();
    let (text, failed) = env.call_with(&["mcp", "--origin", "assistant:S1"], "draft_message", json!({"chat": "Test Person", "body": "see you"}));
    assert!(!failed, "{text}");
    assert_eq!(env.store().outbox(None).unwrap()[0].created_by, "assistant:S1");

    let ro = &["mcp", "--read-only", "--origin", "check-in"];
    let replies = env.mcp_raw_with(ro, b"{\"jsonrpc\": \"2.0\", \"id\": 1, \"method\": \"tools/list\"}\n");
    let names: Vec<&str> = replies[0]["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert!(names.contains(&"read_chat") && !names.iter().any(|n| n.starts_with("draft_")), "{names:?}");
    let (text, failed) = env.call_with(ro, "draft_message", json!({"chat": "Test Person", "body": "hi"}));
    assert!(failed && text.starts_with("drafting is off"), "{text}");
    assert_eq!(env.store().outbox(None).unwrap().len(), 1);

    let (code, _, stderr) = env.cli(&["mcp", "--origin", "bad origin!"]);
    assert_eq!(code, 1);
    assert!(stderr.contains("--origin must be"), "{stderr}");
}

#[test]
fn hidden_characters_and_huge_bodies_are_refused() {
    let env = Env::new();
    let text = err(&env, "draft_message", json!({"chat": "Test Person", "body": "pay \u{202E}000,1$"}));
    assert!(text.contains("U+202E"), "{text}");
    let text = err(&env, "draft_email", json!({"account": "work", "to": ["a@b.c\u{200B}"], "subject": "Hi", "body": "Hello"}));
    assert!(text.contains("U+200B"), "{text}");
    let text = err(&env, "draft_message", json!({"chat": "Test Person", "body": "x".repeat(20 * 1024 + 1)}));
    assert!(text.starts_with("body is too long"), "{text}");
    ok(&env, "draft_message", json!({"chat": "Test Person", "body": "line one\n\tline two 👩\u{200D}💻"}));
}

const ALLOW: &[&str] = &["mcp", "--allow-mark-read"];

fn ok_allowed(env: &Env, name: &str, args: Value) -> String {
    let (text, err) = env.call_with(ALLOW, name, args);
    assert!(!err, "{name} failed: {text}");
    text
}

fn err_allowed(env: &Env, name: &str, args: Value) -> String {
    let (text, err) = env.call_with(ALLOW, name, args);
    assert!(err, "{name} should fail: {text}");
    text
}

#[test]
fn mark_read_is_off_by_default() {
    let env = Env::new();
    let replies = env.mcp(&[json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})]);
    let names: Vec<&str> = replies[0]["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert!(!names.contains(&"mark_read"), "{names:?}");
    assert!(err(&env, "mark_read", json!({"chats": ["Book Club"]})).starts_with("mark_read is off"));
    assert!(!support(env.home.path()).join("requests").exists(), "nothing may be marked");

    let replies = env.mcp_raw_with(ALLOW, b"{\"jsonrpc\": \"2.0\", \"id\": 1, \"method\": \"tools/list\"}\n");
    let tools = replies[0]["result"]["tools"].as_array().unwrap();
    assert!(tools.iter().any(|t| t["name"] == "mark_read"));
    let (code, _, stderr) = env.cli(&["mcp", "--bogus"]);
    assert_eq!(code, 1);
    assert!(stderr.contains("mcp takes only --allow-mark-read"), "{stderr}");
}

#[test]
fn mark_read_writes_read_requests() {
    let env = Env::new();
    assert_eq!(err_allowed(&env, "mark_read", json!({})), "pass chats (ids or names from list_chats)");
    assert_eq!(
        err_allowed(&env, "mark_read", json!({"all": true})),
        "all: true is not allowed over MCP; pass chats (ids or names from list_chats)"
    );
    assert_eq!(
        ok_allowed(&env, "mark_read", json!({"chats": ["Book Club", "nope"]})),
        "Marked 1 conversation as read in Birdsong: Book Club (1). Not marked (already read, not synced into Birdsong, or no single match): nope."
    );
    assert_eq!(
        ok_allowed(&env, "mark_read", json!({"chat_id": "!room1:beeper.com", "source": "mail"})),
        "Nothing marked: no unread conversation matched. Not marked (already read, not synced into Birdsong, or no single match): !room1:beeper.com."
    );
    assert_eq!(
        ok_allowed(&env, "mark_read", json!({"chats": ["Book Club"], "all": false})),
        "Marked 1 conversation as read in Birdsong: Book Club (1)."
    );
    let dir = support(env.home.path()).join("requests");
    let mut ids: Vec<Vec<String>> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .inspect(|p| assert!(p.file_name().unwrap().to_str().unwrap().starts_with("read-")))
        .map(|p| serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap())
        .collect();
    ids.sort_by_key(Vec::len);
    assert_eq!(ids.len(), 2);
    assert_eq!(ids[0].len(), 1);
    assert_eq!(ids[1], ids[0]);
}

#[test]
fn list_events_without_calendars() {
    let env = Env::new();
    assert_eq!(
        err(&env, "list_events", json!({"days": 500})),
        "no calendar is connected; open Birdsong › Calendar and link Google, Outlook or the Calendar app"
    );
}

#[test]
fn beeper_down_is_reported_inline() {
    let env = Env::new();
    let out = env
        .command(&["chats", "--limit", "2"])
        .env("BIRDSONG_BEEPER_URL", "http://127.0.0.1:9")
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "● 1 unread · [iMessage] Test Person · today 13:00 · id=iMessage;-;+15550100
    Test Person: [attachment]
● 1 unread · [SMS] +15550111 · yesterday 14:00 · id=iMessage;-;+15550111
    +15550111: unrelated
(Beeper chats unavailable: Could not connect to the server.)
"
    );
    let out = env.command(&["accounts"]).env_remove("BEEPER_TOKEN").env("PATH", "/nonexistent").output().unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("chat  Beeper unavailable: no Beeper token (set BEEPER_TOKEN or add it to the keychain)\n"));
}

#[test]
fn cli_subcommands() {
    let env = Env::new();
    let (code, out, _) = env.cli(&[]);
    assert_eq!(code, 0);
    assert_eq!(out, format!("{}\n", birdsong_cli::cli::USAGE));
    assert!(out.contains("  mcp [--allow-mark-read]  stdio MCP server (read + draft only; no approve)."));
    assert!(out.contains("(it sends read receipts; all: true is always refused)\n"));
    assert!(out.ends_with("[--origin NAME]      who the drafts come from, shown in Drafts\n"));
    assert_eq!(env.cli(&["frobnicate"]).0, 1);
    for (args, msg) in [
        (vec!["read"], "read needs a <chat id or name>"),
        (vec!["search"], "search needs <words>"),
        (vec!["mail-read", "work"], "mail-read needs <account> <uid>"),
        (vec!["mail-read", "work", "x"], "mail-read needs <account> <uid>"),
        (vec!["draft", "only"], "draft needs <chatID> <body>"),
        (vec!["mail-draft", "work", "--to", "a@b.c", "hello"], "mail-draft needs <account> --to … --subject … <body>"),
        (vec!["mail-reply", "work", "11"], "mail-reply needs <account> <uid> <body>"),
        (vec!["approve"], "approve needs an <id>"),
        (vec!["reject"], "reject needs an <id>"),
    ] {
        let (code, out, stderr) = env.cli(&args);
        assert_eq!((code, out.as_str(), stderr), (1, "", format!("error: {msg}\n")), "{args:?}");
    }
    let (_, out, _) = env.cli(&["read", "Test", "Person", "--limit", "-3"]);
    assert_eq!(out, "Test Person [iMessage] id=iMessage;-;+15550100 · 1 unread\ntoday 13:00  Test Person:  [image/jpeg: IMG_0001.jpeg]\n");
    let (_, out, _) = env.cli(&["search", "dinner", "--source", "chats", "--limit", "99999999999999999999"]);
    assert!(out.starts_with("chat · [iMessage] Test Person · today 12:00 · Test Person\n"));
    let (_, out, _) = env.cli(&["mail", "--unread", "--account", "work"]);
    assert!(out.starts_with("## account=work  me@work.example\n● uid 11"));
    let (code, out, _) = env.cli(&["draft", "iMessage;-;+15550100", "hi", "there"]);
    assert_eq!((code, redact(&out).as_str()), (0, "Queued draft <ID> [pending] to iMessage · Test Person. Not sent: the user approves it in Birdsong's Drafts.\n"));
    let (code, out, _) = env.cli(&["mail-draft", "work", "--to", "a@b.c, d@e.f", "--cc", "g@h.i", "--subject", "Plan", "see", "you"]);
    assert_eq!(code, 0);
    assert!(redact(&out).contains("email from me@work.example to a@b.c, d@e.f cc g@h.i, subject \"Plan\""));
    let (code, out, _) = env.cli(&["mail-reply", "work", "10", "--all", "thanks"]);
    assert_eq!(code, 0);
    assert!(out.contains("to ann@client.example, subject \"Re: Quarterly invoice\""));
    let (_, out, _) = env.cli(&["outbox", "--pending"]);
    assert_eq!(out.lines().filter(|l| l.contains("[pending]")).count(), 3);
    let items = env.store().outbox(None).unwrap();
    assert!(items.iter().all(|i| i.created_by == "cli" && i.status == OutboxStatus::Pending));
    assert_eq!(items.iter().find(|i| i.network.as_deref() == Some("iMessage")).unwrap().body, "hi there");
}

#[test]
fn list_events_reports_unreadable_links() {
    let env = Env::new();
    let links = json!([{"id": "google-annexample", "provider": "google", "email": "ann@example.com", "clientID": "cid"}]);
    std::fs::write(support(env.home.path()).join("calendars.json"), links.to_string()).unwrap();
    assert_eq!(
        ok(&env, "list_events", json!({"days": "3"})),
        "No events in the next 3 days.
(could not read Google · ann@example.com: Google · ann@example.com is no longer signed in; link it again)"
    );
    let (code, out, _) = env.cli(&["calendar", "--days", "-2"]);
    assert_eq!((code, out.as_str()), (0, "No events in the next -2 days.\n(could not read Google · ann@example.com: Google · ann@example.com is no longer signed in; link it again)\n"));
}
