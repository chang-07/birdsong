#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing, clippy::too_many_arguments)]

//! Chats from the built-in Telegram/Slack connectors, which the app stores in
//! the shared SQLite store, seen through the CLI and the MCP server.

mod common;

use birdsong_core::{Account, AccountKind, IncomingMessage, OutboxStatus, Store};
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

fn msg(ext: &str, thread: &str, title: &str, who: (&str, &str), at: i64, body: &str, outbound: bool, read: bool) -> IncomingMessage {
    IncomingMessage {
        external_id: ext.into(),
        thread_key: thread.into(),
        thread_title: title.into(),
        participants: vec![who.1.into()],
        sender_name: who.0.into(),
        sender_handle: who.1.into(),
        sent_at: at,
        body: body.into(),
        outbound,
        read,
        ..Default::default()
    }
}

/// Store conversation ids, the same way `Store::ingest` makes them.
fn conv(account: &str, thread: &str) -> String {
    Store::identifier(&[account, thread])
}

/// Adds a Telegram account and a Slack account to the config and fills the
/// store with their chats, as their connectors in the app would.
fn with_builtin_chats(extra: &[Value]) -> Env {
    let env = Env::new();
    let path = support(env.home.path()).join("config.json");
    let mut cfg: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let accounts = cfg["accounts"].as_array_mut().unwrap();
    accounts.push(json!({"id": "tg", "kind": "telegram", "label": "Telegram", "address": "+15550199"}));
    accounts.push(json!({"id": "acme", "kind": "slack", "label": "Acme", "address": "me@acme.example"}));
    accounts.extend(extra.iter().cloned());
    std::fs::write(&path, serde_json::to_vec_pretty(&cfg).unwrap()).unwrap();

    let store = env.store();
    for (id, label) in [("tg", "Telegram"), ("acme", "Acme"), ("gone", "Gone")] {
        store
            .upsert_account(&Account { id: id.into(), kind: AccountKind::Matrix, label: label.into(), self_handle: "me".into(), color_hex: "#4DAB6D".into() })
            .unwrap();
    }
    let me = ("Me", "me");
    store
        .ingest_batch(
            "tg",
            AccountKind::Matrix,
            &[
                msg("t1", "1001", "Lena Park", ("Lena Park", "u1001"), NOW - 50 * MIN, "is the invoice paid?", false, true),
                msg("t2", "1001", "Lena Park", me, NOW - 45 * MIN, "paying it now", true, true),
                msg("t3", "1001", "Lena Park", ("Lena Park", "u1001"), NOW - 10 * MIN, "great, thanks!", false, false),
                msg("t4", "-2002", "Hiking group", ("Omar", "u7"), NOW - 3 * DAY, "trail map attached", false, true),
            ],
        )
        .unwrap();
    store
        .ingest_batch(
            "acme",
            AccountKind::Matrix,
            &[
                msg("s1", "C01", "#launch", ("Dana Wu", "U01"), NOW - 5 * MIN, "launch moved to Friday, invoice later", false, false),
                msg("s2", "C01", "#launch", ("Dana Wu", "U01"), NOW - 4 * MIN, "please confirm", false, false),
            ],
        )
        .unwrap();
    // A chat of an account that is no longer configured stays hidden.
    store.ingest_batch("gone", AccountKind::Matrix, &[msg("g1", "x", "Old chat", ("Zed", "z"), NOW - MIN, "ghost text", false, false)]).unwrap();
    env
}

#[test]
fn list_chats_includes_builtin_accounts() {
    let env = with_builtin_chats(&[]);
    let lena = format!("telegram:{}", conv("tg", "1001"));
    let launch = format!("slack:{}", conv("acme", "C01"));
    let out = ok(&env, "list_chats", json!({}));
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines[0], format!("● 2 unread · [Slack] #launch · today 14:56 · id={launch}"));
    assert_eq!(lines[1], "    Dana Wu: please confirm");
    let i = lines.iter().position(|l| l.contains("Lena Park")).unwrap();
    assert_eq!(lines[i], format!("● 1 unread · [Telegram] Lena Park · today 14:50 · id={lena}"));
    assert_eq!(lines[i + 1], "    Lena Park: great, thanks!");
    assert!(out.contains("[Telegram] Hiking group · Sat Nov 7 15:00 · id=telegram:"));
    assert!(out.contains("[WhatsApp] Sam Rivera"), "Beeper chats still listed: {out}");
    assert!(out.contains("[iMessage] Test Person"), "iMessage chats still listed: {out}");
    assert!(!out.contains("Old chat"), "unconfigured account leaked: {out}");

    assert_eq!(
        ok(&env, "list_chats", json!({"source": "telegram"})),
        format!(
            "● 1 unread · [Telegram] Lena Park · today 14:50 · id={lena}\n    Lena Park: great, thanks!\n[Telegram] Hiking group · Sat Nov 7 15:00 · id=telegram:{}\n    Omar: trail map attached",
            conv("tg", "-2002")
        )
    );
    assert_eq!(ok(&env, "list_chats", json!({"network": "slack", "unread_only": true})).lines().next(), Some(lines[0]));
    assert_eq!(ok(&env, "list_chats", json!({"source": "beeper", "network": "telegram"})), "(no chats)");
    let q = ok(&env, "list_chats", json!({"query": "lena"}));
    assert!(q.starts_with(&format!("● 1 unread · [Telegram] Lena Park · today 14:50 · id={lena}")), "{q}");
}

#[test]
fn read_chat_from_store() {
    let env = with_builtin_chats(&[]);
    let lena = format!("telegram:{}", conv("tg", "1001"));
    let expected = format!(
        "Lena Park [Telegram] id={lena} · 1 unread
today 14:10  Lena Park: is the invoice paid?
today 14:15  me: paying it now
today 14:50  Lena Park: great, thanks!"
    );
    assert_eq!(ok(&env, "read_chat", json!({"chat": lena})), expected);
    assert_eq!(ok(&env, "read_chat", json!({"chat": "Lena Park"})), expected);
    assert_eq!(
        ok(&env, "read_chat", json!({"chat": lena, "limit": 1})),
        format!("Lena Park [Telegram] id={lena} · 1 unread\ntoday 14:50  Lena Park: great, thanks!")
    );
    let (code, out, _) = env.cli(&["read", "#launch", "--limit", "1"]);
    assert_eq!((code, out), (0, format!("#launch [Slack] id=slack:{} · 2 unread\ntoday 14:56  Dana Wu: please confirm\n", conv("acme", "C01"))));

    assert_eq!(err(&env, "read_chat", json!({"chat": "telegram:deadbeef"})), "no Telegram chat telegram:deadbeef; use list_chats to find it");
    // The id's platform must match the account's.
    let wrong = format!("slack:{}", conv("tg", "1001"));
    assert_eq!(err(&env, "read_chat", json!({"chat": wrong})), format!("chat {wrong} is not from a Slack account set up in Birdsong"));
    let ghost = format!("telegram:{}", conv("gone", "x"));
    assert!(err(&env, "read_chat", json!({"chat": ghost})).ends_with("is not from a Telegram account set up in Birdsong"));
}

#[test]
fn search_finds_builtin_messages() {
    let env = with_builtin_chats(&[]);
    let out = ok(&env, "search", json!({"query": "invoice"}));
    assert!(
        out.starts_with(&format!(
            "chat · [Slack] #launch · today 14:55 · Dana Wu\n    launch moved to Friday, invoice later\n    → read_chat chat=slack:{}\n",
            conv("acme", "C01")
        )),
        "{out}"
    );
    assert!(out.contains(&format!("chat · [Telegram] Lena Park · today 14:10 · Lena Park\n    is the invoice paid?\n    → read_chat chat=telegram:{}", conv("tg", "1001"))));
    // Hits from older sources keep their exact format.
    assert!(out.contains("chat · Sam Rivera · today 14:30 · Sam Rivera\n    did the invoice land?\n    → read_chat chat=!room1:beeper.com"));
    assert!(out.contains("mail · Work · today 13:00 · Ann Lee <ann@client.example>"));
    assert!(out.contains("chat · [iMessage] Climbing crew"));

    assert_eq!(
        ok(&env, "search", json!({"query": "invoice", "source": "telegram"})),
        format!("chat · [Telegram] Lena Park · today 14:10 · Lena Park\n    is the invoice paid?\n    → read_chat chat=telegram:{}", conv("tg", "1001"))
    );
    let (code, out, _) = env.cli(&["search", "confirm", "--source", "slack"]);
    assert_eq!(code, 0);
    assert_eq!(out, format!("chat · [Slack] #launch · today 14:56 · Dana Wu\n    please confirm\n    → read_chat chat=slack:{}\n", conv("acme", "C01")));
}

#[test]
fn drafts_queue_with_the_ids_approve_needs() {
    let env = with_builtin_chats(&[]);
    let before = writes();
    let lena_conv = conv("tg", "1001");
    let a = ok(&env, "draft_message", json!({"chat": format!("telegram:{lena_conv}"), "body": "you're welcome"}));
    assert_eq!(redact(&a), "Queued draft <ID> [pending] to Telegram · Lena Park. Not sent: the user approves it in Birdsong's Drafts.");
    let (code, out, _) = env.cli(&["draft", "#launch", "confirmed"]);
    assert_eq!((code, redact(&out).as_str()), (0, "Queued draft <ID> [pending] to Slack · #launch. Not sent: the user approves it in Birdsong's Drafts.\n"));
    assert!(err(&env, "draft_message", json!({"chat": "telegram:deadbeef", "body": "x"})).starts_with("no Telegram chat"));

    let store = env.store();
    let items = store.outbox(None).unwrap();
    assert_eq!(items.len(), 2);
    let tg = items.iter().find(|i| i.account_id == "tg").unwrap();
    assert_eq!(tg.conversation_id, lena_conv);
    assert_eq!(tg.conversation_external_id, "1001");
    assert_eq!(tg.conversation_title, "Lena Park");
    assert_eq!(tg.network.as_deref(), Some("Telegram"));
    assert_eq!((tg.body.as_str(), tg.created_by.as_str(), tg.status), ("you're welcome", "mcp-client", OutboxStatus::Pending));
    assert!(tg.envelope.is_none());
    // The app's approve path looks the conversation up by these ids.
    let found = store.conversation_meta(&tg.conversation_id).unwrap().unwrap();
    assert_eq!((found.account_id.as_str(), found.external_id.as_str()), ("tg", "1001"));
    let slack = items.iter().find(|i| i.account_id == "acme").unwrap();
    assert_eq!((slack.conversation_id.as_str(), slack.conversation_external_id.as_str()), (conv("acme", "C01").as_str(), "C01"));
    assert_eq!((slack.network.as_deref(), slack.created_by.as_str()), (Some("Slack"), "cli"));
    assert_eq!(writes(), before, "drafting must not reach any remote");
}

#[test]
fn accounts_and_mark_read() {
    let env = with_builtin_chats(&[json!({"id": "home", "kind": "slack", "label": "Home", "address": "me@home.example"})]);
    let accounts = ok(&env, "list_accounts", json!({}));
    assert!(accounts.contains("chat  iMessage/SMS  (Messages app)\nchat  Telegram  Telegram  (Birdsong)\nchat  Slack  Acme  (Birdsong)\nchat  Slack  Home  (Birdsong)\nmail  account=work"), "{accounts}");
    // With two Slack workspaces, the network names the workspace.
    assert!(ok(&env, "list_chats", json!({"network": "slack"})).starts_with("● 2 unread · [Slack · Acme] #launch"));

    let lena = format!("telegram:{}", conv("tg", "1001"));
    let (text, failed) = env.call_with(&["mcp", "--allow-mark-read"], "mark_read", json!({"chats": [lena]}));
    assert!(!failed, "{text}");
    assert_eq!(text, "Marked 1 conversation as read in Birdsong: Lena Park (1).");
}

#[test]
fn store_stays_writable_for_the_app_while_the_cli_reads() {
    let env = with_builtin_chats(&[]);
    // An MCP session that has read from the store stays open; the app must still write.
    let app = env.store();
    let replies = env.mcp(&[
        json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "list_chats", "arguments": {"source": "slack"}}}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "read_chat", "arguments": {"chat": "#launch"}}}),
    ]);
    assert_eq!(replies.len(), 2);
    app.ingest_batch("acme", AccountKind::Matrix, &[msg("s3", "C01", "#launch", ("Dana Wu", "U01"), NOW, "done", false, false)]).unwrap();
    assert!(ok(&env, "read_chat", json!({"chat": "#launch"})).ends_with("today 15:00  Dana Wu: done"));
}

/// The app names a chat by its network's own id, and Matrix rooms come from the store too.
#[test]
fn chats_resolve_by_network_id_and_matrix_rooms_are_included() {
    let env = with_builtin_chats(&[json!({"id": "mx", "kind": "matrix", "label": "Matrix", "address": "@me:example.org"})]);
    let store = env.store();
    store
        .upsert_account(&Account { id: "mx".into(), kind: AccountKind::Matrix, label: "Matrix".into(), self_handle: "@me:example.org".into(), color_hex: "#4DAB6D".into() })
        .unwrap();
    let room = "!book:example.org";
    store.ingest_batch("mx", AccountKind::Matrix, &[msg("m1", room, "Book club", ("Ines", "@ines:example.org"), NOW - 2 * MIN, "chapter four tonight", false, false)]).unwrap();
    let id = format!("matrix:{}", conv("mx", room));
    assert!(ok(&env, "list_chats", json!({})).contains(&format!("[Matrix] Book club · today 14:58 · id={id}")));
    assert!(ok(&env, "read_chat", json!({"chat": room})).contains("Ines: chapter four tonight"));
    assert!(ok(&env, "read_chat", json!({"chat": "1001"})).contains("Lena Park: great, thanks!"));
    assert!(ok(&env, "draft_message", json!({"chat": room, "body": "see you there"})).contains("[pending] to Matrix · Book club"));
}
