#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing, clippy::panic)]

use ::core::prelude::v1::test;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use birdsong_core::{Connector, Context, Store};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::mpsc::unbounded_channel;

use super::api::{Api, ApiError, ChatMessage, Reply, Space, StaticToken, Transport, Verb};
use super::map::{self, Names, SpaceView};
use super::{GoogleChatConnector, cursor_key, setup};

type Route = Box<dyn Fn(Verb, &url::Url, Option<&Value>) -> Option<Reply> + Send + Sync>;

/// Answers each call from `route`; an unrouted call gets a 404.
struct Fake {
    route: Route,
    calls: Mutex<Vec<(Verb, String, Option<Value>)>>,
}

impl Fake {
    fn new(route: impl Fn(Verb, &url::Url, Option<&Value>) -> Option<Reply> + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self { route: Box::new(route), calls: Mutex::new(Vec::new()) })
    }

    fn urls(&self) -> Vec<String> {
        self.calls.lock().iter().map(|(_, u, _)| u.clone()).collect()
    }
}

#[async_trait]
impl Transport for Fake {
    async fn call(&self, verb: Verb, url: &str, token: &str, body: Option<&Value>) -> anyhow::Result<Reply> {
        assert_eq!(token, "tok");
        self.calls.lock().push((verb, url.to_string(), body.cloned()));
        let parsed = url::Url::parse(url)?;
        Ok((self.route)(verb, &parsed, body).unwrap_or_else(|| reply(404, json!({"error": {"code": 404, "message": "not routed", "status": "NOT_FOUND"}}))))
    }
}

fn reply(status: u16, body: Value) -> Reply {
    Reply { status, retry_after: None, body: serde_json::to_vec(&body).unwrap() }
}

fn ok(body: Value) -> Option<Reply> {
    Some(reply(200, body))
}

fn query(url: &url::Url, key: &str) -> Option<String> {
    url.query_pairs().find(|(k, _)| k == key).map(|(_, v)| v.into_owned())
}

fn api(fake: &Arc<Fake>) -> Api {
    let mut a = Api::new(fake.clone(), Arc::new(StaticToken("tok".into()))).with_base("https://chat.test/v1", "https://id.test/userinfo");
    a.retry_base = Duration::from_millis(1);
    a
}

#[tokio::test]
async fn spaces_follow_page_tokens_and_stop_at_the_cap() {
    let fake = Fake::new(|_, url, _| match query(url, "pageToken").as_deref() {
        None => ok(json!({"spaces": [{"name": "spaces/A", "spaceType": "SPACE", "displayName": "Team"}], "nextPageToken": "p2"})),
        Some("p2") => ok(json!({"spaces": [{"name": "spaces/B", "spaceType": "DIRECT_MESSAGE"}], "nextPageToken": ""})),
        _ => None,
    });
    let all = api(&fake).spaces(5).await.unwrap();
    assert!(all.complete);
    assert_eq!(all.items.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["spaces/A", "spaces/B"]);
    assert!(all.items[1].is_dm());
    let urls = fake.urls();
    assert_eq!(urls.len(), 2);
    assert!(urls[0].starts_with("https://chat.test/v1/spaces?pageSize=1000"), "{}", urls[0]);
    assert!(urls[1].contains("pageToken=p2"));

    let capped = api(&fake).spaces(1).await.unwrap();
    assert!(!capped.complete);
    assert_eq!(capped.items.len(), 1);
}

#[tokio::test]
async fn messages_after_sends_the_create_time_filter_and_pages() {
    let fake = Fake::new(|_, url, _| {
        assert_eq!(url.path(), "/v1/spaces/A/messages");
        assert_eq!(query(url, "filter").as_deref(), Some("createTime > \"2026-01-01T00:00:00.000001Z\""));
        assert_eq!(query(url, "orderBy").as_deref(), Some("createTime ASC"));
        match query(url, "pageToken").as_deref() {
            None => ok(json!({"messages": [{"name": "spaces/A/messages/1", "createTime": "2026-01-01T00:00:01Z", "text": "a"}], "nextPageToken": "n"})),
            Some("n") => ok(json!({"messages": [{"name": "spaces/A/messages/2", "createTime": "2026-01-01T00:00:02Z", "text": "b"}]})),
            _ => None,
        }
    });
    let page = api(&fake).messages_after("spaces/A", "2026-01-01T00:00:00.000001Z", 100, 5).await.unwrap();
    assert!(page.complete);
    assert_eq!(page.items.len(), 2);
    assert_eq!(map::newest_time(&page.items).as_deref(), Some("2026-01-01T00:00:02Z"));
    let capped = api(&fake).messages_after("spaces/A", "2026-01-01T00:00:00.000001Z", 100, 1).await.unwrap();
    assert!(!capped.complete);
}

#[tokio::test]
async fn latest_messages_come_back_oldest_first() {
    let fake = Fake::new(|_, url, _| {
        assert_eq!(query(url, "orderBy").as_deref(), Some("createTime DESC"));
        assert_eq!(query(url, "pageSize").as_deref(), Some("2"));
        ok(json!({"messages": [{"name": "m/2", "createTime": "2026-01-01T00:00:02Z"}, {"name": "m/1", "createTime": "2026-01-01T00:00:01Z"}]}))
    });
    let msgs = api(&fake).latest_messages("spaces/A", 2).await.unwrap();
    assert_eq!(msgs.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(), ["m/1", "m/2"]);
}

#[tokio::test]
async fn rate_limits_are_retried_then_reported() {
    let hits = Arc::new(Mutex::new(0));
    let h = hits.clone();
    let fake = Fake::new(move |_, _, _| {
        let mut n = h.lock();
        *n += 1;
        if *n <= 2 {
            Some(Reply { status: 429, retry_after: Some(Duration::from_millis(1)), body: Vec::new() })
        } else if *n == 3 {
            ok(json!({"spaces": []}))
        } else {
            Some(reply(429, json!({"error": {"code": 429, "message": "Quota exceeded", "status": "RESOURCE_EXHAUSTED"}})))
        }
    });
    assert!(api(&fake).spaces(1).await.unwrap().items.is_empty());
    assert_eq!(*hits.lock(), 3);

    let e = api(&fake).spaces(1).await.unwrap_err();
    let api_err = e.downcast_ref::<ApiError>().expect("api error");
    assert!(api_err.is_rate_limit());
    assert_eq!(*hits.lock(), 3 + 6, "one try and five retries");
    assert!(e.to_string().contains("limiting"), "{e}");
}

#[tokio::test]
async fn client_errors_are_not_retried() {
    let fake = Fake::new(|_, _, _| Some(reply(403, json!({"error": {"code": 403, "message": "Google Chat API has not been used in project 12 before or it is disabled.", "status": "PERMISSION_DENIED"}}))));
    let e = api(&fake).spaces(1).await.unwrap_err();
    assert_eq!(fake.urls().len(), 1);
    assert!(e.to_string().contains("enable Google Chat API"), "{e}");
}

#[test]
fn errors_say_what_to_do() {
    let app = ApiError::from_reply(404, br#"{"error":{"code":404,"message":"Google Chat app not found. To create a Chat app, you must turn on the Chat API and configure the app in the Google Cloud console.","status":"NOT_FOUND"}}"#);
    assert!(app.to_string().contains("Configuration"), "{app}");
    let scope = ApiError::from_reply(403, br#"{"error":{"code":403,"message":"Request had insufficient authentication scopes.","status":"PERMISSION_DENIED"}}"#);
    assert!(scope.to_string().contains("Reconnect"), "{scope}");
    assert!(ApiError::from_reply(401, b"{}").to_string().contains("reconnect"));
    let other = ApiError::from_reply(500, b"plain text failure");
    assert!(other.to_string().contains("plain text failure"), "{other}");
}

fn canned_messages() -> Vec<ChatMessage> {
    serde_json::from_value(json!([
        {
            "name": "spaces/DM/messages/1",
            "sender": {"name": "users/200", "type": "HUMAN", "displayName": "Ada Lovelace"},
            "createTime": "2026-03-01T10:00:00.123456Z",
            "text": "hello",
            "thread": {"name": "spaces/DM/threads/t1"}
        },
        {
            "name": "spaces/DM/messages/2",
            "sender": {"name": "users/100", "type": "HUMAN"},
            "createTime": "2026-03-01T10:05:00Z",
            "text": "hi back"
        },
        {
            "name": "spaces/DM/messages/3",
            "sender": {"name": "users/200", "type": "HUMAN"},
            "createTime": "2026-03-01T10:10:00Z",
            "text": "",
            "attachment": [{"name": "a/1", "contentName": "plan.pdf", "contentType": "application/pdf"}]
        },
        {
            "name": "spaces/DM/messages/4",
            "sender": {"name": "users/200", "type": "HUMAN"},
            "createTime": "2026-03-01T10:11:00Z",
            "deleteTime": "2026-03-01T10:12:00Z"
        },
        {
            "name": "spaces/DM/messages/5",
            "sender": {"name": "users/300", "type": "BOT"},
            "createTime": "2026-03-01T10:20:00Z",
            "cardsV2": [{"cardId": "c"}]
        }
    ]))
    .unwrap()
}

#[test]
fn messages_map_to_incoming() {
    let msgs = canned_messages();
    let mut names = Names::new();
    map::learn_messages(&mut names, &msgs);
    let space: Space = serde_json::from_value(json!({"name": "spaces/DM", "spaceType": "DIRECT_MESSAGE"})).unwrap();
    let others = vec!["Ada Lovelace".to_string()];
    let last_read = map::parse_time("2026-03-01T10:05:00Z");
    let view = SpaceView { space: &space, title: "Ada Lovelace", participants: &others, self_id: "users/100", names: &names, last_read };
    let out: Vec<_> = msgs.iter().filter_map(|m| map::to_incoming(m, &view)).collect();
    assert_eq!(out.len(), 4, "the deleted message is skipped");

    assert_eq!(out[0].external_id, "spaces/DM/messages/1");
    assert_eq!(out[0].thread_key, "spaces/DM");
    assert_eq!(out[0].sender_name, "Ada Lovelace");
    assert_eq!(out[0].sender_handle, "users/200");
    assert_eq!(out[0].sent_at, 1_772_359_200_123);
    assert!(!out[0].outbound);
    assert!(out[0].read, "before the read marker");

    assert!(out[1].outbound);
    assert!(out[1].read);

    assert_eq!(out[2].sender_name, "Ada Lovelace", "name learned from an earlier message");
    assert_eq!(out[2].body, "📎 plan.pdf");
    assert!(!out[2].read, "after the read marker");

    assert_eq!(out[3].sender_name, "Chat app");
    assert!(out[3].body.contains("card"));
}

#[test]
fn titles_and_participants() {
    let members: Vec<super::api::Membership> = serde_json::from_value(json!([
        {"name": "spaces/DM/members/100", "state": "JOINED", "member": {"name": "users/100", "type": "HUMAN", "displayName": "Me Myself"}},
        {"name": "spaces/DM/members/200", "state": "JOINED", "member": {"name": "users/200", "type": "HUMAN", "displayName": "Ada Lovelace"}},
        {"name": "spaces/DM/members/400", "state": "INVITED", "member": {"name": "users/400", "type": "HUMAN", "displayName": "Pending"}}
    ]))
    .unwrap();
    let mut names = Names::new();
    map::learn_members(&mut names, &members);
    let others = map::participants(&members, &names, "users/100");
    assert_eq!(others, ["Ada Lovelace"]);

    let dm = Space { name: "spaces/DM".into(), space_type: Some("DIRECT_MESSAGE".into()), ..Space::default() };
    assert_eq!(map::space_title(&dm, &others, None), "Ada Lovelace");
    assert_eq!(map::space_title(&dm, &[], Some("Bob")), "Bob");
    assert_eq!(map::space_title(&dm, &["Unknown person".into()], None), "Direct message");
    let named = Space { display_name: Some("Launch".into()), ..dm.clone() };
    assert_eq!(map::space_title(&named, &others, None), "Launch");
}

#[test]
fn spaces_sort_by_activity_and_consumer_addresses_are_caught() {
    let mut spaces: Vec<Space> = serde_json::from_value(json!([
        {"name": "old", "lastActiveTime": "2025-01-01T00:00:00Z"},
        {"name": "none"},
        {"name": "new", "lastActiveTime": "2026-01-01T00:00:00Z"}
    ]))
    .unwrap();
    map::by_activity(&mut spaces);
    assert_eq!(spaces.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["new", "old", "none"]);

    assert!(map::is_consumer_address("someone@gmail.com"));
    assert!(map::is_consumer_address("Someone@GoogleMail.com"));
    assert!(!map::is_consumer_address("someone@corp.example"));
    assert_eq!(map::rfc3339(1_772_359_200_123), "2026-03-01T10:00:00.123000Z");
}

#[test]
fn provider_asks_for_chat_scopes() {
    let p = setup::provider();
    for s in ["chat.spaces.readonly", "chat.messages", "chat.memberships.readonly", "chat.users.readstate", "email"] {
        assert!(p.scope.contains(s), "{s}");
    }
    assert!(!p.scope.contains("mail.google.com"));
    assert_eq!(p.token_endpoint, "https://oauth2.googleapis.com/token");
    let c = setup::config("me@corp.example", "cid.apps.googleusercontent.com");
    assert_eq!(c.kind, birdsong_core::ConfigKind::Googlechat);
    assert_eq!(c.account_kind(), birdsong_core::AccountKind::Matrix);
    assert_eq!(c.id, "googlechat-me-corp-example");
}

/// A small Chat workspace: one DM (no display name) and one named space.
fn workspace(state: Arc<Mutex<Value>>) -> Arc<Fake> {
    Fake::new(move |verb, url, body| {
        let path = url.path().to_string();
        match (verb, path.as_str()) {
            (Verb::Get, "/userinfo") => ok(json!({"sub": "100", "email": "me@corp.example"})),
            (Verb::Get, "/v1/spaces") => ok(json!({"spaces": state.lock()["spaces"].clone()})),
            (Verb::Get, "/v1/spaces/DM/members") => ok(json!({"memberships": [
                {"name": "spaces/DM/members/100", "member": {"name": "users/100", "type": "HUMAN"}},
                {"name": "spaces/DM/members/200", "member": {"name": "users/200", "type": "HUMAN", "displayName": "Ada Lovelace"}}
            ]})),
            (Verb::Get, "/v1/users/me/spaces/DM/spaceReadState") => ok(json!({"lastReadTime": "2026-03-01T10:00:00Z"})),
            (Verb::Get, "/v1/users/me/spaces/TEAM/spaceReadState") => ok(state.lock().get("team_read").cloned().unwrap_or_else(|| json!({}))),
            (Verb::Get, "/v1/spaces/DM/messages") => {
                let st = state.lock();
                match query(url, "filter") {
                    None => ok(json!({"messages": st["dm_latest"].clone()})),
                    Some(f) => {
                        assert!(f.starts_with("createTime > \""), "{f}");
                        ok(json!({"messages": st["dm_new"].clone()}))
                    }
                }
            }
            (Verb::Get, "/v1/spaces/TEAM/messages") => ok(json!({"messages": [
                {"name": "spaces/TEAM/messages/9", "sender": {"name": "users/300", "type": "HUMAN", "displayName": "Grace"}, "createTime": "2026-02-01T09:00:00Z", "text": "standup?"}
            ]})),
            (Verb::Get, "/v1/spaces/DM/messages/1") => ok(json!({"name": "spaces/DM/messages/1", "thread": {"name": "spaces/DM/threads/t1"}})),
            (Verb::Post, "/v1/spaces/DM/messages") => {
                let text = body.and_then(|b| b["text"].as_str()).unwrap_or_default().to_string();
                ok(json!({"name": "spaces/DM/messages/sent", "sender": {"name": "users/100", "type": "HUMAN"}, "createTime": "2026-03-01T11:00:00Z", "text": text}))
            }
            (Verb::Patch, "/v1/users/me/spaces/DM/spaceReadState") => ok(json!({"lastReadTime": body.and_then(|b| b["lastReadTime"].as_str())})),
            _ => None,
        }
    })
}

fn harness(fake: &Arc<Fake>) -> (GoogleChatConnector, Context, Arc<Store>) {
    let config = setup::config("me@corp.example", "cid.apps.googleusercontent.com");
    let store = Arc::new(Store::in_memory().unwrap());
    let account = config.account();
    store.upsert_account(&account).unwrap();
    let (tx, _rx) = unbounded_channel();
    let ctx = Context::new(store.clone(), &account, tx);
    let conn = GoogleChatConnector::with_api(&config, api(fake));
    (conn, ctx, store)
}

fn stored(store: &Store, account: &str, space: &str) -> (birdsong_core::Conversation, Vec<birdsong_core::Message>) {
    let conv = store.conversation_by_external(account, space).unwrap().expect("conversation");
    store.conversation(&conv.id).unwrap().unwrap()
}

#[tokio::test]
async fn sync_backfills_then_polls_from_the_cursor() {
    let state = Arc::new(Mutex::new(json!({
        "spaces": [
            {"name": "spaces/DM", "spaceType": "DIRECT_MESSAGE", "lastActiveTime": "2026-03-01T10:05:00Z"},
            {"name": "spaces/TEAM", "spaceType": "SPACE", "displayName": "Team", "lastActiveTime": "2026-02-01T09:00:00Z"}
        ],
        "dm_latest": [
            {"name": "spaces/DM/messages/1", "sender": {"name": "users/200", "type": "HUMAN"}, "createTime": "2026-03-01T10:00:00Z", "text": "hello"},
            {"name": "spaces/DM/messages/2", "sender": {"name": "users/100", "type": "HUMAN"}, "createTime": "2026-03-01T10:05:00Z", "text": "hi"}
        ],
        "dm_new": []
    })));
    let fake = workspace(state.clone());
    let (conn, ctx, store) = harness(&fake);
    let id = conn.account().id.clone();

    conn.sync(&ctx, true).await.unwrap();
    let (conv, msgs) = stored(&store, &id, "spaces/DM");
    assert_eq!(conv.title, "Ada Lovelace", "DM named after the other member");
    assert_eq!(msgs.len(), 2);
    assert_eq!(msgs[0].sender_name, "Ada Lovelace");
    assert!(msgs[0].read);
    assert!(msgs[1].outbound);
    assert_eq!(ctx.cursor(&cursor_key("spaces/DM")).as_deref(), Some("2026-03-01T10:05:00Z"));
    let (team, team_msgs) = stored(&store, &id, "spaces/TEAM");
    assert_eq!(team.title, "Team");
    assert_eq!(team_msgs[0].sender_name, "Grace");
    assert!(!team_msgs[0].read);
    assert!(!fake.urls().iter().any(|u| u.contains("TEAM/members")), "named spaces skip the member listing");

    // Nothing moved: the next poll lists spaces, checks the read state of
    // the space with an unread message, and stops there.
    let before = fake.urls().len();
    conn.sync(&ctx, false).await.unwrap();
    let urls = fake.urls();
    assert_eq!(urls.len(), before + 2, "{:?}", &urls[before..]);
    assert!(urls[before + 1].ends_with("/users/me/spaces/TEAM/spaceReadState"));

    // New activity in the DM: only messages after the cursor are read.
    {
        let mut st = state.lock();
        st["spaces"][0]["lastActiveTime"] = json!("2026-03-01T10:30:00Z");
        st["dm_new"] = json!([
            {"name": "spaces/DM/messages/3", "sender": {"name": "users/200", "type": "HUMAN"}, "createTime": "2026-03-01T10:30:00Z", "text": "lunch?"}
        ]);
    }
    conn.sync(&ctx, false).await.unwrap();
    let (_, msgs) = stored(&store, &id, "spaces/DM");
    assert_eq!(msgs.len(), 3);
    assert_eq!(msgs[2].body, "lunch?");
    assert!(!msgs[2].read);
    assert_eq!(ctx.cursor(&cursor_key("spaces/DM")).as_deref(), Some("2026-03-01T10:30:00Z"));
    assert!(fake.urls().iter().any(|u| u.contains("filter=createTime")));
    assert_eq!(fake.urls().iter().filter(|u| u.contains("TEAM/messages")).count(), 1, "the quiet space is not read again");
}

#[tokio::test]
async fn edits_to_stored_messages_are_applied() {
    let state = Arc::new(Mutex::new(json!({
        "spaces": [{"name": "spaces/DM", "spaceType": "DIRECT_MESSAGE", "lastActiveTime": "2026-03-01T10:00:00Z"}],
        "dm_latest": [
            {"name": "spaces/DM/messages/1", "sender": {"name": "users/200", "type": "HUMAN"}, "createTime": "2026-03-01T10:00:00Z", "text": "helo"}
        ],
        "dm_new": []
    })));
    let fake = workspace(state.clone());
    let (conn, ctx, store) = harness(&fake);
    let id = conn.account().id.clone();
    conn.sync(&ctx, true).await.unwrap();
    assert_eq!(stored(&store, &id, "spaces/DM").1[0].body, "helo");

    {
        let mut st = state.lock();
        st["spaces"][0]["lastActiveTime"] = json!("2026-03-01T10:01:00Z");
        st["dm_latest"][0]["text"] = json!("hello");
        st["dm_latest"][0]["lastUpdateTime"] = json!("2026-03-01T10:01:00Z");
    }
    conn.sync(&ctx, false).await.unwrap();
    let (_, msgs) = stored(&store, &id, "spaces/DM");
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].body, "hello", "the edit replaces the stored text");
}

#[tokio::test]
async fn reads_in_another_client_are_imported() {
    let state = Arc::new(Mutex::new(json!({
        "spaces": [{"name": "spaces/TEAM", "spaceType": "SPACE", "displayName": "Team", "lastActiveTime": "2026-02-01T09:00:00Z"}],
        "dm_latest": [], "dm_new": []
    })));
    let fake = workspace(state.clone());
    let (conn, ctx, store) = harness(&fake);
    let id = conn.account().id.clone();
    conn.sync(&ctx, true).await.unwrap();
    assert!(!stored(&store, &id, "spaces/TEAM").1[0].read);

    // The read state is older than the message: it stays unread.
    state.lock()["team_read"] = json!({"lastReadTime": "2026-02-01T08:00:00Z"});
    conn.sync(&ctx, false).await.unwrap();
    assert!(!stored(&store, &id, "spaces/TEAM").1[0].read);

    state.lock()["team_read"] = json!({"lastReadTime": "2026-02-01T09:30:00Z"});
    conn.sync(&ctx, false).await.unwrap();
    assert!(stored(&store, &id, "spaces/TEAM").1[0].read, "read elsewhere, so read here");

    // Nothing is unread now: the read state is no longer asked for.
    let before = fake.urls().len();
    conn.sync(&ctx, false).await.unwrap();
    assert_eq!(fake.urls().len(), before + 1);
}

#[tokio::test]
async fn a_retried_create_keeps_its_request_id() {
    let hits = Arc::new(Mutex::new(0));
    let h = hits.clone();
    let fake = Fake::new(move |verb, _, body| {
        assert_eq!(verb, Verb::Post);
        let mut n = h.lock();
        *n += 1;
        if *n == 1 {
            Some(reply(503, json!({"error": {"code": 503, "message": "unavailable", "status": "UNAVAILABLE"}})))
        } else {
            ok(json!({"name": "spaces/A/messages/1", "text": body.and_then(|b| b["text"].as_str())}))
        }
    });
    let sent = api(&fake).create_message("spaces/A", "hi", None, "birdsong-abc").await.unwrap();
    assert_eq!(sent.name, "spaces/A/messages/1");
    let urls = fake.urls();
    assert_eq!(urls.len(), 2);
    for u in &urls {
        assert_eq!(query(&url::Url::parse(u).unwrap(), "requestId").as_deref(), Some("birdsong-abc"), "{u}");
    }
}

#[tokio::test]
async fn send_reply_and_mark_read() {
    let state = Arc::new(Mutex::new(json!({
        "spaces": [{"name": "spaces/DM", "spaceType": "DIRECT_MESSAGE", "lastActiveTime": "2026-03-01T10:00:00Z"}],
        "dm_latest": [
            {"name": "spaces/DM/messages/1", "sender": {"name": "users/200", "type": "HUMAN"}, "createTime": "2026-03-01T10:00:00Z", "text": "hello"}
        ],
        "dm_new": []
    })));
    let fake = workspace(state);
    let (conn, ctx, store) = harness(&fake);
    let id = conn.account().id.clone();
    *conn.ctx.lock() = Some(ctx.clone());
    conn.sync(&ctx, true).await.unwrap();
    let (conv, msgs) = stored(&store, &id, "spaces/DM");

    conn.send(&conv, "plain", None).await.unwrap();
    let (_, after) = stored(&store, &id, "spaces/DM");
    assert!(after.iter().any(|m| m.external_id == "spaces/DM/messages/sent" && m.outbound), "sent message shows at once");

    conn.reply(&conv, "threaded", &msgs[0]).await.unwrap();
    let calls = fake.calls.lock().clone();
    let posts: Vec<_> = calls.iter().filter(|(v, _, _)| *v == Verb::Post).collect();
    assert_eq!(posts.len(), 2);
    assert_eq!(posts[0].2.as_ref().unwrap(), &json!({"text": "plain"}));
    let ids: Vec<String> = posts.iter().map(|p| query(&url::Url::parse(&p.1).unwrap(), "requestId").unwrap()).collect();
    assert!(ids.iter().all(|i| i.starts_with("birdsong-")), "{ids:?}");
    assert_ne!(ids[0], ids[1], "each send has its own request id");
    assert!(posts[1].1.contains("messageReplyOption=REPLY_MESSAGE_FALLBACK_TO_NEW_THREAD"));
    assert_eq!(posts[1].2.as_ref().unwrap(), &json!({"text": "threaded", "thread": {"name": "spaces/DM/threads/t1"}}));

    conn.mark_read(&conv).await.unwrap();
    let patch = fake.calls.lock().iter().find(|(v, _, _)| *v == Verb::Patch).cloned().unwrap();
    assert!(patch.1.contains("updateMask=lastReadTime"));
    assert!(patch.2.unwrap()["lastReadTime"].as_str().unwrap().ends_with('Z'));
}

#[tokio::test]
async fn one_failing_space_does_not_stop_the_sync() {
    let state = Arc::new(Mutex::new(json!({
        "spaces": [
            {"name": "spaces/GONE", "spaceType": "SPACE", "displayName": "Gone", "lastActiveTime": "2026-03-02T00:00:00Z"},
            {"name": "spaces/TEAM", "spaceType": "SPACE", "displayName": "Team", "lastActiveTime": "2026-02-01T09:00:00Z"}
        ],
        "dm_latest": [], "dm_new": []
    })));
    let fake = workspace(state);
    let (conn, ctx, store) = harness(&fake);
    conn.sync(&ctx, true).await.unwrap();
    assert!(store.conversation_by_external(&conn.account().id, "spaces/TEAM").unwrap().is_some());
    assert!(ctx.cursor(&cursor_key("spaces/GONE")).is_none());
}
