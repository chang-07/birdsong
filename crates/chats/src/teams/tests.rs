#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use ::core::prelude::v1::test;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use birdsong_core::{Account, AccountKind, Connector, Context, EngineEvent, Store};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use super::graph::{GraphClient, GraphError, StaticToken, TokenSource, retry_after};
use super::map::{self, Chat, ChatMessage, Mapped, Me};
use super::*;

const ME: &str = "user-me";

// ---------- fake Graph ----------

#[derive(Debug, Clone)]
struct Req {
    method: String,
    /// Path and query, percent-decoded.
    target: String,
    auth: String,
    body: Value,
}

struct Reply {
    status: u16,
    headers: Vec<(&'static str, String)>,
    body: String,
}

fn ok(body: Value) -> Reply {
    Reply { status: 200, headers: vec![], body: body.to_string() }
}

type Handler = Arc<dyn Fn(&Req, &str) -> Reply + Send + Sync>;

struct Fake {
    base: String,
    requests: Arc<parking_lot::Mutex<Vec<Req>>>,
}

impl Fake {
    fn requests(&self) -> Vec<Req> {
        self.requests.lock().clone()
    }
}

async fn fake(handler: impl Fn(&Req, &str) -> Reply + Send + Sync + 'static) -> Fake {
    let handler: Handler = Arc::new(handler);
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let base = format!("http://127.0.0.1:{}/v1.0/", listener.local_addr().unwrap().port());
    let requests = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let (log, b) = (requests.clone(), base.clone());
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else { return };
            let (handler, log, base) = (handler.clone(), log.clone(), b.clone());
            tokio::spawn(async move {
                let mut got = Vec::new();
                let mut buf = vec![0u8; 8192];
                let (head, body) = loop {
                    let n = s.read(&mut buf).await.unwrap_or(0);
                    got.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&got).into_owned();
                    if let Some(i) = text.find("\r\n\r\n") {
                        let len: usize = text
                            .lines()
                            .find_map(|l| l.to_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse().unwrap()))
                            .unwrap_or(0);
                        if got.len() >= i + 4 + len || n == 0 {
                            break (text[..i].to_string(), got[i + 4..].to_vec());
                        }
                    }
                    if n == 0 {
                        return;
                    }
                };
                let mut line = head.lines().next().unwrap_or_default().split(' ');
                let method = line.next().unwrap_or_default().to_string();
                let raw = line.next().unwrap_or_default();
                let target = url::form_urlencoded::parse(raw.as_bytes())
                    .map(|(k, v)| if v.is_empty() { k.into_owned() } else { format!("{k}={v}") })
                    .collect::<Vec<_>>()
                    .join("&");
                let auth = head
                    .lines()
                    .find_map(|l| l.strip_prefix("authorization: ").or_else(|| l.strip_prefix("Authorization: ")))
                    .unwrap_or_default()
                    .to_string();
                let req = Req { method, target, auth, body: serde_json::from_slice(&body).unwrap_or(Value::Null) };
                log.lock().push(req.clone());
                let reply = handler(&req, &base);
                let mut out = format!("HTTP/1.1 {} X\r\nContent-Type: application/json\r\nConnection: close\r\n", reply.status);
                for (k, v) in &reply.headers {
                    out.push_str(&format!("{k}: {v}\r\n"));
                }
                out.push_str(&format!("Content-Length: {}\r\n\r\n{}", reply.body.len(), reply.body));
                let _ = s.write_all(out.as_bytes()).await;
                let _ = s.shutdown().await;
            });
        }
    });
    Fake { base, requests }
}

fn graph(base: &str) -> GraphClient {
    GraphClient::with_base(Arc::new(StaticToken("tok".into())), base).unwrap()
}

fn account() -> Account {
    Account { id: "teams-1".into(), kind: AccountKind::Matrix, label: "Teams".into(), self_handle: "me@contoso.test".into(), color_hex: "#5B5FC7".into() }
}

fn context() -> (Context, Arc<Store>, UnboundedReceiver<EngineEvent>) {
    let store = Arc::new(Store::in_memory().unwrap());
    let acct = account();
    store.upsert_account(&acct).unwrap();
    let (tx, rx) = unbounded_channel();
    (Context::new(store.clone(), &acct, tx), store, rx)
}

fn stored(store: &Store, chat: &str) -> Vec<birdsong_core::Message> {
    let Some(conv) = store.conversation_by_external("teams-1", chat).unwrap() else { return vec![] };
    store.conversation(&conv.id).unwrap().unwrap().1
}

// ---------- canned Graph JSON ----------

fn me_json() -> Value {
    json!({"id": ME, "displayName": "Me Myself", "mail": "Me@Contoso.test", "userPrincipalName": "me@contoso.test"})
}

fn chat_json(id: &str, preview_at: &str) -> Value {
    json!({
        "id": id,
        "topic": null,
        "chatType": "oneOnOne",
        "tenantId": "tenant-1",
        "lastUpdatedDateTime": "2026-12-01T09:00:00Z",
        "members": [
            {"@odata.type": "#microsoft.graph.aadUserConversationMember", "userId": ME, "displayName": "Me Myself", "email": "me@contoso.test"},
            {"@odata.type": "#microsoft.graph.aadUserConversationMember", "userId": "user-ada", "displayName": "Ada Lovelace", "email": "ada@contoso.test"}
        ],
        "lastMessagePreview": {"id": preview_at, "createdDateTime": preview_at},
        "viewpoint": {"isHidden": false, "lastMessageReadDateTime": "2026-12-01T10:00:30Z"}
    })
}

fn message_json(id: &str, from: &str, name: &str, created: &str, html: &str) -> Value {
    json!({
        "id": id,
        "chatId": "19:ada_me@unq.gbl.spaces",
        "messageType": "message",
        "createdDateTime": created,
        "lastModifiedDateTime": created,
        "lastEditedDateTime": null,
        "deletedDateTime": null,
        "from": {"application": null, "device": null, "user": {"id": from, "displayName": name, "userIdentityType": "aadUser"}},
        "body": {"contentType": "html", "content": html},
        "attachments": [],
        "mentions": [],
        "reactions": []
    })
}

fn chat() -> Chat {
    serde_json::from_value(chat_json("19:ada_me@unq.gbl.spaces", "2026-12-01T10:01:00Z")).unwrap()
}

fn mapped(v: Value) -> Mapped {
    let m: ChatMessage = serde_json::from_value(v).unwrap();
    map::map_message(&m, &chat(), ME, "Me Myself")
}

fn message(m: Mapped) -> (birdsong_core::IncomingMessage, bool, Vec<String>) {
    match m {
        Mapped::Message { message, edited, reactions } => (*message, edited, reactions),
        other => panic!("expected a message, got {other:?}"),
    }
}

// ---------- mapping ----------

#[test]
fn inbound_html_message_maps_to_plain_text() {
    let (m, edited, reactions) = message(mapped(message_json(
        "1700000000001",
        "user-ada",
        "Ada Lovelace",
        "2026-12-01T10:00:00.123Z",
        "<p>Hi <at id=\"0\">Me Myself</at>, lunch? <emoji id=\"1f355_pizza\" alt=\"🍕\" title=\"Pizza\"></emoji></p><p>Tom&amp;Jerry</p>",
    )));
    assert_eq!(m.external_id, "19:ada_me@unq.gbl.spaces/1700000000001");
    assert_eq!(m.thread_key, "19:ada_me@unq.gbl.spaces");
    assert_eq!(m.thread_title, "Ada Lovelace");
    assert_eq!(m.body, "Hi Me Myself, lunch? 🍕\n\nTom&Jerry");
    assert_eq!(m.sender_name, "Ada Lovelace");
    assert_eq!(m.sender_handle, "user-ada");
    assert_eq!(m.sent_at, 1_796_119_200_123);
    assert!(!m.outbound);
    // Read up to 10:00:30 per the chat's viewpoint.
    assert!(m.read);
    assert_eq!(m.participants, vec!["Me Myself", "Ada Lovelace"]);
    assert!(!edited);
    assert!(reactions.is_empty());
}

#[test]
fn own_messages_are_outbound_and_read() {
    let (m, _, _) = message(mapped(message_json("2", ME, "Me Myself", "2026-12-01T11:00:00Z", "<p>On my way</p>")));
    assert!(m.outbound);
    assert!(m.read);
    assert_eq!(m.sender_name, "Me Myself");
    let mut nameless = message_json("3", "user-ada", "Ada Lovelace", "2026-12-01T11:00:00Z", "later");
    nameless["from"]["user"]["displayName"] = Value::Null;
    let (late, _, _) = message(mapped(nameless));
    assert!(!late.read, "newer than lastMessageReadDateTime");
    assert_eq!(late.sender_name, "Ada Lovelace", "name taken from the chat members");
}

#[test]
fn text_bodies_edits_reactions_and_quotes() {
    let mut v = message_json("4", "user-ada", "Ada Lovelace", "2026-12-01T10:00:00Z", "  plain <b>not html</b> ");
    v["body"]["contentType"] = json!("text");
    v["lastEditedDateTime"] = json!("2026-12-01T10:05:00Z");
    v["reactions"] = json!([{"reactionType": "like"}, {"reactionType": "💯"}, {"reactionType": "wave"}]);
    v["attachments"] = json!([
        {"id": "1699999999999", "contentType": "messageReference", "content": "{\"messageId\":\"1699999999999\",\"messagePreview\":\"Are we still on?\",\"messageSender\":{\"user\":{\"id\":\"user-me\",\"displayName\":\"Me Myself\"}}}"},
        {"id": "f1", "contentType": "reference", "contentUrl": "https://contoso.sharepoint.com/f/report.pdf", "name": "report.pdf"}
    ]);
    let (m, edited, reactions) = message(mapped(v));
    assert_eq!(m.body, birdsong_core::text::with_reply("plain <b>not html</b>", "Me Myself", "Are we still on?"));
    assert!(edited);
    assert_eq!(reactions, vec!["👍", "💯", ":wave:"]);
    assert_eq!(m.attachments.len(), 1);
    assert_eq!(m.attachments[0].filename, "report.pdf");
    assert_eq!(m.attachments[0].url.as_deref(), Some("https://contoso.sharepoint.com/f/report.pdf"));
}

#[test]
fn system_deleted_and_empty_messages() {
    let mut system = message_json("5", "user-ada", "Ada", "2026-12-01T10:00:00Z", "<systemEventMessage/>");
    system["messageType"] = json!("systemEventMessage");
    system["from"] = Value::Null;
    assert!(matches!(mapped(system), Mapped::Skip));

    let mut deleted = message_json("6", "user-ada", "Ada", "2026-12-01T10:00:00Z", "");
    deleted["deletedDateTime"] = json!("2026-12-01T10:02:00Z");
    assert!(matches!(mapped(deleted), Mapped::Deleted(id) if id == "19:ada_me@unq.gbl.spaces/6"));

    assert!(matches!(mapped(message_json("7", "user-ada", "Ada", "2026-12-01T10:00:00Z", "<p> </p>")), Mapped::Skip));

    let mut card = message_json("8", "user-ada", "Ada", "2026-12-01T10:00:00Z", "<attachment id=\"c1\"></attachment>");
    card["attachments"] = json!([{"id": "c1", "contentType": "application/vnd.microsoft.card.adaptive", "content": "{}"}]);
    card["attachments"][0]["name"] = Value::Null;
    let (m, _, _) = message(mapped(card));
    assert_eq!(m.body, "[card]");

    // Graph sometimes sends null collections and a bot sender.
    let mut bot = message_json("9", "", "", "2026-12-01T10:00:00Z", "Build passed");
    bot["attachments"] = Value::Null;
    bot["reactions"] = Value::Null;
    bot["from"] = json!({"user": null, "application": {"id": "app-1", "displayName": "CI Bot"}});
    let (m, _, _) = message(mapped(bot));
    assert_eq!(m.sender_name, "CI Bot");
    assert!(!m.outbound);
}

#[test]
fn chat_titles() {
    let mut c = chat();
    assert_eq!(c.title(ME), "Ada Lovelace");
    c.topic = Some("  Launch plan ".into());
    assert_eq!(c.title(ME), "Launch plan");
    c.topic = Some(String::new());
    c.chat_type = Some("group".into());
    c.members = ["A", "B", "C", "D", "E", "F"]
        .iter()
        .map(|n| map::Member { user_id: Some(n.to_lowercase()), display_name: Some((*n).into()), email: None })
        .collect();
    assert_eq!(c.title(ME), "A, B, C, and 3 others");
    c.members.clear();
    assert_eq!(c.title(ME), "Teams group chat");
    c.chat_type = Some("meeting".into());
    assert_eq!(c.title(ME), "Teams meeting");
}

#[test]
fn html_helpers() {
    assert_eq!(map::html_to_text("<div>one</div><div>two<img src=\"x\" alt=\"pic\"></div>"), "one\ntwo[image]");
    assert_eq!(map::text_to_html("a < b & \"c\"\nnext"), "a &lt; b &amp; &quot;c&quot;<br>next");
    assert_eq!(segment("19:abc@thread.v2"), "19:abc@thread.v2");
    assert_eq!(segment("a/b?c#d e"), "a%2Fb%3Fc%23d%20e");
    let me: Me = serde_json::from_value(json!({"id": "x", "mail": null, "userPrincipalName": "Who@Contoso.test"})).unwrap();
    assert_eq!(me.address(), "who@contoso.test");
}

// ---------- Graph client ----------

#[tokio::test]
async fn pages_follow_next_links_up_to_the_limit() {
    let server = fake(|req, base| {
        if req.target.contains("skiptoken=2") {
            ok(json!({"value": [{"id": "c"}]}))
        } else {
            ok(json!({"value": [{"id": "a"}, {"id": "b"}], "@odata.nextLink": format!("{base}me/chats?$skiptoken=2")}))
        }
    })
    .await;
    let g = graph(&server.base);
    let (all, more): (Vec<Chat>, bool) = g.pages("me/chats", &[("$top", "2")], 5).await.unwrap();
    assert_eq!(all.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["a", "b", "c"]);
    assert!(!more);
    let (first, more): (Vec<Chat>, bool) = g.pages("me/chats", &[], 1).await.unwrap();
    assert_eq!(first.len(), 2);
    assert!(more);
    let reqs = server.requests();
    assert!(reqs[0].target.starts_with("/v1.0/me/chats?$top=2"), "{}", reqs[0].target);
    assert_eq!(reqs[0].auth, "Bearer tok");
}

#[tokio::test]
async fn next_links_to_other_hosts_are_refused() {
    let server = fake(|_, _| ok(json!({"value": [], "@odata.nextLink": "https://evil.example/steal"}))).await;
    let err = graph(&server.base).pages::<Chat>("me/chats", &[], 3).await.unwrap_err();
    assert!(format!("{err}").contains("another host"), "{err}");
    assert_eq!(server.requests().len(), 1);
}

#[tokio::test]
async fn throttled_requests_wait_and_retry() {
    let calls = Arc::new(AtomicUsize::new(0));
    let c = calls.clone();
    let server = fake(move |_, _| {
        if c.fetch_add(1, Ordering::SeqCst) < 2 {
            Reply { status: 429, headers: vec![("Retry-After", "0".into())], body: r#"{"error":{"code":"TooManyRequests"}}"#.into() }
        } else {
            ok(me_json())
        }
    })
    .await;
    let me: Me = graph(&server.base).get("me", &[]).await.unwrap();
    assert_eq!(me.id, ME);
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    assert_eq!(retry_after(Some(" 7 ")), Some(std::time::Duration::from_secs(7)));
    assert_eq!(retry_after(Some("Wed, 21 Oct 2015 07:28:00 GMT")), None);
}

struct Counting(AtomicUsize, AtomicUsize);

#[async_trait]
impl TokenSource for Counting {
    async fn token(&self) -> anyhow::Result<String> {
        Ok(format!("t{}", self.0.fetch_add(1, Ordering::SeqCst)))
    }
    fn invalidate(&self) {
        self.1.fetch_add(1, Ordering::SeqCst);
    }
}

#[tokio::test]
async fn unauthorized_drops_the_token_once_then_reports() {
    let server = fake(|req, _| {
        if req.auth == "Bearer t1" && req.target.contains("/me?") {
            ok(me_json())
        } else {
            Reply { status: 401, headers: vec![], body: r#"{"error":{"code":"InvalidAuthenticationToken","message":"Access token has expired."}}"#.into() }
        }
    })
    .await;
    let tokens = Arc::new(Counting(AtomicUsize::new(0), AtomicUsize::new(0)));
    let g = GraphClient::with_base(tokens.clone(), &server.base).unwrap();
    let me: Me = g.get("me", &[("$select", "id")]).await.unwrap();
    assert_eq!(me.id, ME);
    assert_eq!(tokens.1.load(Ordering::SeqCst), 1);

    let err = g.get::<Value>("me/chats", &[]).await.unwrap_err();
    let graph_err = err.downcast_ref::<GraphError>().unwrap();
    assert!(graph_err.is_auth());
    assert!(needs_user(&err));
    assert!(err.to_string().contains("reconnect Teams"), "{err}");
}

#[test]
fn graph_errors_read_well() {
    let forbidden = GraphError::from_body(403, br#"{"error":{"code":"Forbidden","message":"Missing scope permissions on the request."}}"#);
    assert!(forbidden.needs_user());
    assert!(forbidden.to_string().contains("Chat.ReadWrite"));
    assert!(forbidden.to_string().contains("Missing scope permissions"));
    let personal = GraphError::from_body(400, br#"{"error":{"code":"BadRequest","message":"Requested API is not supported in MSA context."}}"#);
    assert!(personal.is_personal_account());
    assert!(personal.to_string().contains("work or school"));
    let other = GraphError::from_body(500, b"not json");
    assert!(!other.needs_user());
    assert_eq!(other.to_string(), "Microsoft Graph returned 500: ");
}

// ---------- sign-in helpers ----------

#[test]
fn sign_in_errors_are_explained() {
    assert!(auth::explain_sign_in("AADSTS65001: The user or administrator has not consented").contains("admin"));
    assert!(auth::explain_sign_in("AADSTS50020: User account from identity provider live.com does not exist").contains("work or school"));
    assert!(auth::explain_sign_in("AADSTS700016: Application not found").contains("client) ID"));
    assert_eq!(auth::explain_sign_in("timed out waiting for the browser redirect"), "timed out waiting for the browser redirect");
}

#[test]
fn teams_provider_and_account_config() {
    let p = auth::provider();
    assert!(p.authorization_endpoint.contains("/organizations/"));
    assert!(p.scope.contains("https://graph.microsoft.com/Chat.ReadWrite"));
    assert!(p.scope.contains("offline_access"));
    assert!(p.sends_scope_on_refresh);
    let me: Me = serde_json::from_value(me_json()).unwrap();
    let c = auth::account_config(&me, "client-1");
    assert_eq!(c.kind, birdsong_core::ConfigKind::Teams);
    assert_eq!(c.address, "me@contoso.test");
    assert_eq!(c.id, "teams-me-contoso-test");
    assert_eq!(c.auth, Some(birdsong_core::AuthMethod::Oauth));
    assert_eq!(c.oauth_client_id.as_deref(), Some("client-1"));
    assert_eq!(c.account_kind(), AccountKind::Matrix);
    assert!(connector(&c).is_ok());
    let mut bare = c.clone();
    bare.oauth_client_id = None;
    assert!(connector(&bare).is_err());
}

#[tokio::test]
async fn verify_rejects_accounts_without_chat_access() {
    let server = fake(|req, _| {
        if req.target.starts_with("/v1.0/me?") {
            ok(me_json())
        } else {
            Reply { status: 403, headers: vec![], body: r#"{"error":{"code":"Forbidden","message":"Missing scope permissions on the request."}}"#.into() }
        }
    })
    .await;
    let err = auth::verify(&graph(&server.base)).await.unwrap_err();
    assert!(err.to_string().contains("Chat.ReadWrite"), "{err}");

    let server = fake(|req, _| if req.target.starts_with("/v1.0/me?") { ok(me_json()) } else { ok(json!({"value": []})) }).await;
    assert_eq!(auth::verify(&graph(&server.base)).await.unwrap().id, ME);
}

// ---------- connector ----------

const CHAT: &str = "19:ada_me@unq.gbl.spaces";

#[tokio::test]
async fn sync_backfills_then_polls_changes_since_the_cursor() {
    let round = Arc::new(AtomicUsize::new(0));
    let r = round.clone();
    let server = fake(move |req, _| {
        let round = r.load(Ordering::SeqCst);
        if req.target.starts_with("/v1.0/me?") {
            return ok(me_json());
        }
        if req.target.starts_with("/v1.0/me/chats") {
            let at = if round == 0 { "2026-12-01T10:01:00Z" } else { "2026-12-01T12:00:00Z" };
            return ok(json!({"value": [chat_json(CHAT, at)]}));
        }
        if req.method == "GET" && req.target.starts_with(&format!("/v1.0/chats/{CHAT}/messages")) {
            if round == 0 {
                return ok(json!({"value": [
                    message_json("2", ME, "Me Myself", "2026-12-01T10:01:00Z", "<p>Sure</p>"),
                    message_json("1", "user-ada", "Ada Lovelace", "2026-12-01T10:00:00Z", "<p>Lunch?</p>"),
                ]}));
            }
            let mut edited = message_json("1", "user-ada", "Ada Lovelace", "2026-12-01T10:00:00Z", "<p>Lunch at 1?</p>");
            edited["lastModifiedDateTime"] = json!("2026-12-01T11:30:00Z");
            edited["lastEditedDateTime"] = json!("2026-12-01T11:30:00Z");
            edited["reactions"] = json!([{"reactionType": "heart"}]);
            let mut gone = message_json("2", ME, "Me Myself", "2026-12-01T10:01:00Z", "");
            gone["lastModifiedDateTime"] = json!("2026-12-01T11:00:00Z");
            gone["deletedDateTime"] = json!("2026-12-01T11:00:00Z");
            return ok(json!({"value": [
                message_json("3", "user-ada", "Ada Lovelace", "2026-12-01T12:00:00Z", "<p>See you</p>"),
                edited,
                gone,
            ]}));
        }
        Reply { status: 404, headers: vec![], body: "{}".into() }
    })
    .await;
    let (ctx, store, _rx) = context();
    let teams = TeamsConnector::with_interval(account(), graph(&server.base), std::time::Duration::ZERO);

    teams.sync(&ctx).await.unwrap();
    let msgs = stored(&store, CHAT);
    assert_eq!(msgs.iter().map(|m| m.body.as_str()).collect::<Vec<_>>(), ["Lunch?", "Sure"]);
    assert!(msgs[1].outbound);
    assert_eq!(ctx.cursor(&cursor_key(CHAT)).as_deref(), Some("2026-12-01T10:01:00Z"));
    let conv = store.conversation_by_external("teams-1", CHAT).unwrap().unwrap();
    assert_eq!(conv.title, "Ada Lovelace");

    // Nothing changed: no message request.
    let before = server.requests().len();
    teams.sync(&ctx).await.unwrap();
    let reqs = server.requests();
    assert!(reqs[before..].iter().all(|r| !r.target.contains("/messages")));

    round.store(1, Ordering::SeqCst);
    teams.sync(&ctx).await.unwrap();
    let poll = server.requests().into_iter().rev().find(|r| r.target.contains("/messages")).unwrap();
    assert!(poll.target.contains("$filter=lastModifiedDateTime gt 2026-12-01T10:01:00Z"), "{}", poll.target);
    assert!(poll.target.contains("$orderby=lastModifiedDateTime desc"));
    let msgs = stored(&store, CHAT);
    let bodies: Vec<&str> = msgs.iter().map(|m| m.body.as_str()).collect();
    assert_eq!(bodies, ["Lunch at 1?", "See you"]);
    assert_eq!(msgs[0].reactions, vec!["❤️".to_string()]);
    assert_eq!(ctx.cursor(&cursor_key(CHAT)).as_deref(), Some("2026-12-01T12:00:00Z"));
}

#[tokio::test]
async fn run_reports_missing_consent() {
    let server = fake(|req, _| {
        if req.target.starts_with("/v1.0/me?") {
            ok(me_json())
        } else {
            Reply { status: 403, headers: vec![], body: r#"{"error":{"code":"Forbidden","message":"Missing scope permissions on the request."}}"#.into() }
        }
    })
    .await;
    let (ctx, _store, mut rx) = context();
    let teams = TeamsConnector::with_interval(account(), graph(&server.base), std::time::Duration::ZERO);
    teams.run(ctx).await.unwrap();
    let mut last = None;
    while let Ok(ev) = rx.try_recv() {
        if let EngineEvent::Status { state, detail, .. } = ev {
            last = Some((state, detail));
        }
    }
    let (state, detail) = last.unwrap();
    assert_eq!(state, birdsong_core::ConnectorState::Error);
    assert!(detail.unwrap().contains("Chat.ReadWrite"));
}

#[tokio::test]
async fn send_posts_html_and_shows_the_message_at_once() {
    let server = fake(|req, _| {
        if req.target.starts_with("/v1.0/me?") {
            return ok(me_json());
        }
        if req.method == "POST" && req.target == format!("/v1.0/chats/{CHAT}/messages") {
            let mut sent = message_json("99", ME, "Me Myself", "2026-12-01T13:00:00Z", "");
            sent["body"] = req.body["body"].clone();
            return Reply { status: 201, headers: vec![], body: sent.to_string() };
        }
        if req.method == "POST" && req.target.ends_with("/markChatReadForUser") {
            return Reply { status: 204, headers: vec![], body: String::new() };
        }
        ok(json!({"value": [chat_json(CHAT, "2026-12-01T10:01:00Z")]}))
    })
    .await;
    let (ctx, store, _rx) = context();
    let teams = TeamsConnector::with_interval(account(), graph(&server.base), std::time::Duration::ZERO);
    *teams.ctx.lock() = Some(ctx.clone());
    let conversation = birdsong_core::Conversation {
        id: "c".into(),
        account_id: "teams-1".into(),
        kind: AccountKind::Matrix,
        external_id: CHAT.into(),
        title: "Ada Lovelace".into(),
        participants: vec![],
        last_activity: 0,
        unread_count: 0,
        archived: false,
        muted: false,
    };
    teams.send(&conversation, "1 < 2\nok", None).await.unwrap();
    let post = server.requests().into_iter().find(|r| r.method == "POST").unwrap();
    assert_eq!(post.body, json!({"body": {"contentType": "html", "content": "1 &lt; 2<br>ok"}}));
    let msgs = stored(&store, CHAT);
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].body, "1 < 2\nok");
    assert!(msgs[0].outbound);

    // No tenant known yet: mark_read is a no-op. After a sync it posts.
    teams.mark_read(&conversation).await.unwrap();
    assert!(!server.requests().iter().any(|r| r.target.ends_with("markChatReadForUser")));
    let _ = teams.list_chats().await.map(|c| {
        for chat in c {
            teams.state.lock().chats.insert(chat.id.clone(), chat);
        }
    });
    teams.mark_read(&conversation).await.unwrap();
    let mark = server.requests().into_iter().find(|r| r.target.ends_with("markChatReadForUser")).unwrap();
    assert_eq!(mark.body, json!({"user": {"id": ME, "tenantId": "tenant-1"}}));
}

#[test]
fn query_values_use_percent_twenty() {
    let g = graph("https://graph.example.test/v1.0/");
    let u = g.url("chats/19:a@thread.v2/messages", &[("$filter", "lastModifiedDateTime gt 2026-12-01T10:01:00Z")]).unwrap();
    assert_eq!(
        u.as_str(),
        "https://graph.example.test/v1.0/chats/19:a@thread.v2/messages?$filter=lastModifiedDateTime%20gt%202026-12-01T10:01:00Z"
    );
}

#[test]
fn attachment_links_must_be_https_file_hosts() {
    assert!(map::safe_content_url("https://contoso.sharepoint.com/personal/x/Documents/a.pdf"));
    assert!(map::safe_content_url("https://contoso-my.SharePoint.com/a"));
    assert!(map::safe_content_url("https://graph.microsoft.com/v1.0/drives/x"));
    assert!(!map::safe_content_url("file:///etc/passwd"));
    assert!(!map::safe_content_url("http://contoso.sharepoint.com/a"));
    assert!(!map::safe_content_url("https://sharepoint.com.evil.example/a"));
    assert!(!map::safe_content_url("https://evilsharepoint.com/a"));
    assert!(!map::safe_content_url("javascript:alert(1)"));
    let mut v = message_json("9", "user-ada", "Ada Lovelace", "2026-12-01T10:00:00Z", "<p>file</p>");
    v["attachments"] = json!([{"id": "a", "contentType": "reference", "name": "x.txt", "contentUrl": "file:///Users/x/secret"}]);
    let (m, _, _) = message(mapped(v));
    assert_eq!(m.attachments.len(), 1);
    assert_eq!(m.attachments[0].url, None);
}

#[tokio::test]
async fn long_retry_after_stops_the_round() {
    let server = fake(|req, _| {
        if req.target.starts_with("/v1.0/me?") {
            return ok(me_json());
        }
        if req.target.starts_with("/v1.0/me/chats") {
            return ok(json!({"value": [chat_json(CHAT, "2026-12-01T10:01:00Z")]}));
        }
        Reply { status: 429, headers: vec![("Retry-After", "600".into())], body: r#"{"error":{"code":"TooManyRequests"}}"#.into() }
    })
    .await;
    let (ctx, _store, _rx) = context();
    let teams = TeamsConnector::with_interval(account(), graph(&server.base), std::time::Duration::ZERO);
    let err = teams.sync(&ctx).await.unwrap_err();
    let t = err.downcast_ref::<graph::Throttled>().unwrap();
    assert_eq!(t.wait, std::time::Duration::from_secs(600));
    // Only one message request: the long wait is not slept through.
    assert_eq!(server.requests().iter().filter(|r| r.target.contains("/messages")).count(), 1);
}

/// 300 changes since the cursor: one round reads 250, the rest is a gap the
/// next round fills, even though the chat list did not change.
#[tokio::test]
async fn a_long_gap_fills_over_several_rounds() {
    let at = |i: i64| (chrono::DateTime::from_timestamp(1_796_083_200 + i * 60, 0).unwrap()).to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let server = fake(move |req, base| {
        if req.target.starts_with("/v1.0/me?") {
            return ok(me_json());
        }
        if req.target.starts_with("/v1.0/me/chats") {
            return ok(json!({"value": [chat_json(CHAT, &at(300))]}));
        }
        let field = |k: &str| {
            req.target.split(['&', '?']).find_map(|kv| kv.strip_prefix(k)).map(str::to_string)
        };
        // First page: the OData filter; next pages: our own skip token.
        let (gt, lt, skip) = if let Some(skip) = field("skip=") {
            (field("gt=").unwrap(), field("lt="), skip.parse::<usize>().unwrap())
        } else {
            let filter = field("$filter=").unwrap();
            let gt = filter.split("gt ").nth(1).unwrap().split(' ').next().unwrap().to_string();
            let lt = filter.split("lt ").nth(1).map(|s| s.trim().to_string());
            (gt, lt, 0)
        };
        let (gt, lt) = (map::parse_time(Some(&gt)).unwrap(), lt.and_then(|l| map::parse_time(Some(&l))));
        let inside: Vec<i64> = (1..=300)
            .rev()
            .filter(|i| {
                let t = map::parse_time(Some(&at(*i))).unwrap();
                t > gt && lt.is_none_or(|l| t < l)
            })
            .collect();
        let page: Vec<Value> = inside
            .iter()
            .skip(skip)
            .take(50)
            .map(|i| message_json(&i.to_string(), "user-ada", "Ada Lovelace", &at(*i), &format!("<p>m{i}</p>")))
            .collect();
        let mut body = json!({"value": page});
        if inside.len() > skip + 50 {
            let lt = lt.map(|l| format!("&lt={}", chrono::DateTime::from_timestamp_millis(l).unwrap().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)));
            body["@odata.nextLink"] = json!(format!("{base}chats/{CHAT}/messages?skip={}&gt={}{}", skip + 50, chrono::DateTime::from_timestamp_millis(gt).unwrap().to_rfc3339_opts(chrono::SecondsFormat::Millis, true), lt.unwrap_or_default()));
        }
        ok(body)
    })
    .await;
    let (ctx, store, _rx) = context();
    ctx.set_cursor(&cursor_key(CHAT), &at(0));
    let teams = TeamsConnector::with_interval(account(), graph(&server.base), std::time::Duration::ZERO);
    teams.sync(&ctx).await.unwrap();
    assert_eq!(stored(&store, CHAT).len(), 250);
    assert_eq!(ctx.cursor(&cursor_key(CHAT)), Some(at(300)));
    assert_eq!(ctx.cursor(&gap_key(CHAT)), Some(format!("{} {}", at(0), at(51))));

    teams.sync(&ctx).await.unwrap();
    assert_eq!(stored(&store, CHAT).len(), 300);
    assert_eq!(ctx.cursor(&gap_key(CHAT)).as_deref(), Some(""));
}

#[tokio::test]
async fn a_post_is_not_retried_on_503_but_a_get_is() {
    let gets = Arc::new(AtomicUsize::new(0));
    let g = gets.clone();
    let server = fake(move |req, _| {
        if req.method == "POST" {
            return Reply { status: 503, headers: vec![("Retry-After", "0".into())], body: r#"{"error":{"code":"ServiceUnavailable"}}"#.into() };
        }
        if g.fetch_add(1, Ordering::SeqCst) == 0 {
            return Reply { status: 503, headers: vec![("Retry-After", "0".into())], body: "{}".into() };
        }
        ok(me_json())
    })
    .await;
    let client = graph(&server.base);
    let err = client.post(&format!("chats/{CHAT}/messages"), &json!({"body": {"content": "hi"}})).await.unwrap_err();
    assert_eq!(err.downcast_ref::<GraphError>().map(|e| e.status), Some(503));
    assert_eq!(server.requests().iter().filter(|r| r.method == "POST").count(), 1, "a 503 POST may have run; no second send");

    let me: Me = client.get("me", &[]).await.unwrap();
    assert_eq!(me.id, ME);
    assert_eq!(gets.load(Ordering::SeqCst), 2, "a GET is safe to send again");

    assert!(graph::retryable(&reqwest::Method::POST, reqwest::StatusCode::TOO_MANY_REQUESTS));
    assert!(!graph::retryable(&reqwest::Method::POST, reqwest::StatusCode::GATEWAY_TIMEOUT));
    assert!(graph::retryable(&reqwest::Method::GET, reqwest::StatusCode::GATEWAY_TIMEOUT));
}

#[tokio::test]
async fn reads_in_another_client_are_imported() {
    let read_until = Arc::new(parking_lot::Mutex::new("2026-12-01T09:00:00Z".to_string()));
    let r = read_until.clone();
    let server = fake(move |req, _| {
        if req.target.starts_with("/v1.0/me?") {
            return ok(me_json());
        }
        if req.target.starts_with("/v1.0/me/chats") {
            let mut chat = chat_json(CHAT, "2026-12-01T10:00:00Z");
            chat["viewpoint"]["lastMessageReadDateTime"] = json!(r.lock().clone());
            return ok(json!({"value": [chat]}));
        }
        if req.method == "GET" && req.target.starts_with(&format!("/v1.0/chats/{CHAT}/messages")) {
            return ok(json!({"value": [message_json("1", "user-ada", "Ada Lovelace", "2026-12-01T10:00:00Z", "<p>Lunch?</p>")]}));
        }
        Reply { status: 404, headers: vec![], body: "{}".into() }
    })
    .await;
    let (ctx, store, _rx) = context();
    let teams = TeamsConnector::with_interval(account(), graph(&server.base), std::time::Duration::ZERO);
    teams.sync(&ctx).await.unwrap();
    assert!(!stored(&store, CHAT)[0].read);

    // Read in Teams: only the viewpoint moves, the chat's activity does not.
    *read_until.lock() = "2026-12-01T10:05:00Z".into();
    let before = server.requests().len();
    teams.sync(&ctx).await.unwrap();
    assert!(stored(&store, CHAT)[0].read);
    assert!(server.requests()[before..].iter().all(|r| !r.target.contains("/messages")), "no message read is needed");
}
