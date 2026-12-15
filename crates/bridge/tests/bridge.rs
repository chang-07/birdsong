//! The client against a scripted helper (`fake/main.rs`), through the real engine
//! and store.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use std::collections::HashMap;
use std::fs;
use std::future::Future;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Once};
use std::time::{Duration, Instant};

use birdsong_bridge_client::{BridgeError, Login, Step, remove};
use birdsong_core::{AccountConfig, ConnectorState, Conversation, Engine, EngineEvent, Message, Receipt, Store};
use serde_json::{Value, json};
use tokio::runtime::Handle;
use tokio::sync::mpsc::UnboundedReceiver;

static SETUP: Once = Once::new();

fn home() -> PathBuf {
    SETUP.call_once(|| {
        let dir = std::env::temp_dir().join(format!("birdsong-bridge-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        unsafe {
            std::env::set_var("BIRDSONG_HOME", &dir);
            std::env::set_var("BIRDSONG_BRIDGE_BIN", env!("CARGO_BIN_EXE_birdsong-fake-bridge"));
        }
    });
    PathBuf::from(std::env::var("BIRDSONG_HOME").unwrap())
}

fn config(id: &str) -> AccountConfig {
    serde_json::from_value(json!({"id": id, "kind": "bridge", "label": "WhatsApp", "address": "+1 555", "network": "whatsapp"})).unwrap()
}

struct Rig {
    id: String,
    dir: PathBuf,
    engine: Arc<Engine>,
    events: UnboundedReceiver<EngineEvent>,
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < Duration::from_secs(20), "timed out waiting until {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

impl Rig {
    fn new(id: &str) -> Self {
        Self::with_store(id, Store::in_memory().unwrap())
    }

    fn with_store(id: &str, store: Store) -> Self {
        let dir = home().join("bridges").join(id);
        fs::create_dir_all(&dir).unwrap();
        let (engine, events) = Engine::new(Arc::new(store), Handle::current(), Box::new(birdsong_bridge_client::connector));
        Self { id: id.into(), dir, engine, events }
    }

    fn signed_in(self) -> Self {
        fs::write(self.dir.join("login"), "").unwrap();
        self
    }

    fn start(&self) {
        self.engine.add_and_start(&config(&self.id)).unwrap();
    }

    fn push(&self, line: impl ToString) {
        use std::io::Write;
        let mut f = fs::OpenOptions::new().create(true).append(true).open(self.dir.join("queue")).unwrap();
        f.write_all(format!("{}\n", line.to_string()).as_bytes()).unwrap();
    }

    fn read(&self, file: &str) -> String {
        fs::read_to_string(self.dir.join(file)).unwrap_or_default()
    }

    fn runs(&self) -> usize {
        self.read("runs").lines().count()
    }

    fn requests(&self, method: &str) -> Vec<Value> {
        self.read("requests").lines().map(|l| serde_json::from_str::<Value>(l).unwrap()).filter(|r| r["method"] == method).map(|r| r["params"].clone()).collect()
    }

    async fn acked(&self, seq: u64) {
        until(&format!("{seq} is acknowledged"), || self.read("acked") == seq.to_string()).await;
    }

    fn message(&self, external: &str) -> Option<Message> {
        self.engine.store.message(&Store::identifier(&[&self.id, external])).unwrap()
    }

    fn chat(&self, external: &str) -> Conversation {
        self.engine.store.conversation_by_external(&self.id, external).unwrap().unwrap()
    }

    fn thread(&self, external: &str) -> Vec<Message> {
        self.engine.store.conversation(&self.chat(external).id).unwrap().unwrap().1
    }

    /// Waits for a status, and returns its text.
    async fn status(&mut self, wanted: ConnectorState) -> Option<String> {
        let wait = async {
            loop {
                if let EngineEvent::Status { state, detail, .. } = self.events.recv().await.unwrap()
                    && state == wanted
                {
                    return detail;
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(20), wait).await.expect("status")
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.engine.stop_all();
    }
}

fn dm() -> Value {
    json!({"id": "c1", "title": "Ann", "kind": "dm", "people": [{"id": "ann", "name": "Ann", "me": false}, {"id": "me", "name": "Me", "me": true}]})
}

fn message(seq: u64, id: &str, text: &str) -> Value {
    json!({"event": "message", "seq": seq, "chat": dm(), "message": {"id": id, "sender": {"id": "ann", "name": "Ann"}, "sent_at": 1000 + seq, "text": text, "files": null}})
}

fn alive(pid: &str) -> bool {
    std::process::Command::new("kill").args(["-0", pid]).stderr(std::process::Stdio::null()).status().unwrap().success()
}

fn mode(p: &Path) -> u32 {
    fs::metadata(p).unwrap().permissions().mode() & 0o777
}

const THREADS: usize = 2;

fn test(f: impl Future<Output = ()>) {
    home();
    tokio::runtime::Builder::new_multi_thread().worker_threads(THREADS).enable_all().build().unwrap().block_on(f);
}

#[test]
fn events_are_stored_and_acknowledged() {
    test(async {
        let mut rig = Rig::new("deliver").signed_in();
        rig.push(message(1, "m1", "hello <b>you</b>"));
        let mut reply = message(2, "m2", "sure");
        reply["message"]["reply_to"] = json!({"message": "m1", "sender_name": "Ann", "text": "hello"});
        reply["message"]["files"] = json!([{"media": "pic/1", "name": "a.png", "mime": "image/png", "size": 12}]);
        rig.push(reply);
        let mut old = message(3, "m0", "from last year");
        old["message"]["read"] = json!(true);
        old["message"]["backfill"] = json!(true);
        old["message"]["sent_at"] = json!(5);
        rig.push(old);
        let mut mine = message(4, "m4", "mine");
        mine["message"]["outbound"] = json!(true);
        mine["message"]["sender"] = json!({"id": "me", "name": "Me", "me": true});
        mine["message"]["sent_at"] = json!(900);
        rig.push(mine);
        rig.start();
        rig.status(ConnectorState::Live).await;
        rig.acked(4).await;

        assert_eq!(mode(&rig.dir), 0o700);
        let chat = rig.chat("c1");
        assert_eq!((chat.title.as_str(), chat.unread_count), ("WhatsApp · Ann", 2));
        assert_eq!(chat.participants, ["Ann", "+1 555"], "two people: a direct chat");
        let m1 = rig.message("m1").unwrap();
        assert_eq!((m1.body.as_str(), m1.sender_name.as_str(), m1.sender_handle.as_str(), m1.read), ("hello <b>you</b>", "Ann", "whatsapp:ann", false));
        let m2 = rig.message("m2").unwrap();
        assert_eq!(m2.body, "\u{21AA} Ann: hello\nsure");
        assert_eq!((m2.attachments[0].url.as_deref(), m2.attachments[0].size), (Some("bridge://deliver/pic%2F1"), 12));
        assert!(rig.message("m0").unwrap().read, "history the helper calls read is read");
        assert!(rig.message("m4").unwrap().outbound);

        rig.push(json!({"event": "edit", "seq": 5, "chat": "c1", "message": "m2", "text": "sure!"}));
        rig.push(json!({"event": "reactions", "seq": 6, "chat": "c1", "message": "m1", "emoji": ["👍", "👍"]}));
        rig.push(json!({"event": "receipt", "seq": 7, "chat": "c1", "message": "m4", "delivered_at": 950, "read_at": 960}));
        rig.push(json!({"event": "receipt", "seq": 8, "chat": "c1", "message": "m4", "delivered_at": 970, "read_at": 0}));
        rig.push(json!({"event": "read", "seq": 9, "chat": "c1", "message": "m1"}));
        rig.push(json!({"event": "edit", "seq": 10, "chat": "c1", "message": "never seen", "text": "x"}));
        rig.acked(10).await;
        assert_eq!(rig.message("m2").unwrap().body, "\u{21AA} Ann: hello\nsure!", "an edit keeps the quote");
        assert_eq!(rig.message("m1").unwrap().reactions, ["👍", "👍"]);
        assert_eq!(rig.message("m4").unwrap().receipt, Receipt::Read(960), "a late delivery doesn't undo a read");
        assert_eq!((rig.message("m1").unwrap().read, rig.message("m2").unwrap().read), (true, false), "read up to m1");

        let mut renamed = dm();
        renamed["title"] = json!("Ann Lee");
        renamed["people"][0]["name"] = json!("Ann Lee");
        rig.push(json!({"event": "chat", "seq": 11, "chat": renamed}));
        rig.push(json!({"event": "reactions", "seq": 12, "chat": "c1", "message": "m1", "emoji": null}));
        rig.push(json!({"event": "delete", "seq": 13, "chat": "c1", "message": "m2"}));
        rig.acked(13).await;
        let chat = rig.chat("c1");
        assert_eq!((chat.title.as_str(), chat.participants.len()), ("WhatsApp · Ann Lee", 2));
        assert_eq!(rig.message("m1").unwrap().sender_name, "Ann Lee");
        assert!(rig.message("m1").unwrap().reactions.is_empty());
        assert!(rig.message("m2").is_none());
    });
}

#[test]
fn groups_and_network_flags() {
    test(async {
        let rig = Rig::new("flags").signed_in();
        let group = |muted: bool, archived: bool| {
            json!({"id": "g", "title": "Tom and Ann", "kind": "group", "muted": muted, "archived": archived,
                "people": [{"id": "ann", "name": "Ann"}, {"id": "tom", "name": "Tom"}, {"id": "me", "name": "Me", "me": true}]})
        };
        for seq in 1..=300u64 {
            let mut m = message(seq, &format!("g{seq}"), "old");
            m["chat"] = group(true, true);
            m["message"]["backfill"] = json!(true);
            m["message"]["read"] = json!(true);
            rig.push(m);
        }
        rig.start();
        rig.acked(300).await;
        let chat = rig.chat("g");
        assert_eq!((chat.title.as_str(), chat.muted, chat.archived, chat.unread_count), ("WhatsApp · Tom and Ann", true, true, 0));
        assert_eq!(chat.participants.len(), 3);
        assert_eq!(rig.thread("g").len(), 300);
        assert!(rig.requests("ack").len() < 30, "history is stored in batches");

        // The person's own choice stays until the network changes its mind.
        rig.engine.set_muted(&chat.id, false);
        rig.push(json!({"event": "chat", "seq": 301, "chat": group(true, true)}));
        rig.acked(301).await;
        assert!(!rig.chat("g").muted);
        rig.push(json!({"event": "chat", "seq": 302, "chat": group(false, false)}));
        rig.acked(302).await;
        assert!(!rig.chat("g").archived);
    });
}

#[test]
fn bad_lines_do_not_stop_the_rest() {
    test(async {
        let mut rig = Rig::new("garbage").signed_in();
        rig.push(message(1, "m1", "one"));
        rig.push("this is not JSON");
        rig.push(r#"{"id":"what"}"#);
        rig.push(r#"{"id":99999,"result":{}}"#);
        rig.push(json!({"event": "confetti", "seq": 2}));
        rig.push(json!({"event": "message", "seq": 3, "chat": "wrong shape"}));
        rig.push(message(4, "m4", "four"));
        rig.push("!big 5");
        rig.start();
        rig.status(ConnectorState::Live).await;
        rig.acked(5).await;
        rig.push(message(6, "m6", "six"));
        rig.acked(6).await;
        assert_eq!(rig.thread("c1").len(), 3);
        assert_eq!(rig.runs(), 1);
    });
}

#[test]
fn a_crash_restarts_the_helper_and_replays_change_nothing() {
    test(async {
        let mut rig = Rig::new("crash").signed_in();
        fs::write(rig.dir.join("crash"), "").unwrap();
        rig.push(message(1, "m1", "one"));
        rig.push(message(2, "m2", "two"));
        rig.push(message(3, "m3", "gone"));
        rig.push(json!({"event": "delete", "seq": 4, "chat": "c1", "message": "m3"}));
        rig.start();
        until("the first run stored something", || rig.message("m2").is_some()).await;
        rig.engine.store.mark_read(&rig.chat("c1").id, true).unwrap();
        let detail = rig.status(ConnectorState::Error).await.unwrap();
        assert!(detail.contains("WhatsApp helper stopped"), "{detail}");
        rig.acked(4).await;
        assert_eq!(rig.runs(), 2);
        let thread = rig.thread("c1");
        assert_eq!(thread.iter().map(|m| m.external_id.as_str()).collect::<Vec<_>>(), ["m1", "m2"]);
        assert!(thread.iter().all(|m| m.read), "a replay doesn't make messages unread");
        rig.status(ConnectorState::Live).await;
    });
}

#[test]
fn an_event_the_store_refuses_is_skipped() {
    test(async {
        let path = home().join("poison.sqlite");
        let store = Store::open(&path).unwrap();
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute_batch("CREATE TRIGGER poison BEFORE INSERT ON messages WHEN new.body = 'poison' BEGIN SELECT RAISE(ABORT, 'no'); END;")
            .unwrap();
        let rig = Rig::with_store("poison", store).signed_in();
        rig.push(message(1, "m1", "one"));
        rig.push(message(2, "m2", "poison"));
        rig.push(message(3, "m3", "three"));
        rig.start();
        rig.acked(3).await;
        assert_eq!(rig.thread("c1").iter().map(|m| m.body.as_str()).collect::<Vec<_>>(), ["one", "three"]);
        assert_eq!(rig.runs(), 1);
    });
}

#[test]
fn nothing_is_acknowledged_while_the_store_is_broken() {
    test(async {
        let path = home().join("busy.sqlite");
        let mut rig = Rig::with_store("busy", Store::open(&path).unwrap()).signed_in();
        rig.start();
        rig.status(ConnectorState::Live).await;
        let other = rusqlite::Connection::open(&path).unwrap();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        rig.push(message(1, "m1", "one"));
        let detail = rig.status(ConnectorState::Error).await.unwrap();
        assert!(detail.contains("couldn't save"), "{detail}");
        assert_eq!(rig.read("acked"), "");
        other.execute_batch("ROLLBACK").unwrap();
        rig.acked(1).await;
        assert_eq!(rig.thread("c1").len(), 1);
    });
}

#[test]
fn sent_messages_appear_once() {
    test(async {
        let mut rig = Rig::new("send").signed_in();
        rig.push(message(1, "m1", "hi"));
        rig.start();
        rig.status(ConnectorState::Live).await;
        rig.acked(1).await;
        let chat = rig.chat("c1").id;
        rig.engine.send(&chat, "hello").await.unwrap();
        assert!(rig.message("sent-2").is_some(), "shown before the event");
        rig.engine.send(&chat, "event first").await.unwrap();
        let m1 = rig.message("m1").unwrap();
        rig.engine.send_reply(&chat, "replied", Some(&m1.id)).await.unwrap();
        let file = rig.dir.join("photo.png");
        fs::write(&file, "png").unwrap();
        rig.engine.send_files(&chat, std::slice::from_ref(&file), Some("look")).await.unwrap();
        rig.acked(5).await;

        let mine: Vec<Message> = rig.thread("c1").into_iter().filter(|m| m.outbound).collect();
        let bodies: Vec<&str> = mine.iter().map(|m| m.body.as_str()).collect();
        assert_eq!(bodies, ["hello", "event first", "\u{21AA} Ann: hi\nreplied", "look"]);
        assert_eq!(mine[3].attachments[0].filename, "photo.png");
        assert_eq!(rig.requests("send")[2]["reply_to"], "m1");
        assert_eq!(rig.requests("send_file")[0], json!({"chat": "c1", "path": file, "caption": "look"}));
        assert_eq!(rig.chat("c1").title, "WhatsApp · Ann");

        rig.engine.react(&m1.id, "👍").await.unwrap();
        assert_eq!(rig.requests("react"), [json!({"chat": "c1", "message": "m1", "emoji": "👍"})]);
        rig.engine.mark_read(&chat, true);
        rig.engine.mark_read(&chat, true);
        until("the network hears it was read", || !rig.requests("mark_read").is_empty()).await;
        assert_eq!(rig.requests("mark_read")[0], json!({"chat": "c1", "message": "m1"}));

        let e = rig.engine.send(&chat, "nope").await.unwrap_err();
        assert_eq!(e.to_string(), "You can't message this person.");
        assert_eq!(rig.thread("c1").len(), 5);
        assert!(rig.engine.supports_reactions("send") && rig.engine.threads_replies("send"));
    });
}

#[test]
fn media_is_fetched_once_and_kept_inside_the_folder() {
    test(async {
        use birdsong_core::Attachment;
        use birdsong_matrix::{avatars, media};
        let mut rig = Rig::new("media").signed_in();
        let mut m = message(1, "m1", "hi");
        m["chat"]["people"][0]["avatar"] = json!("face");
        rig.push(m);
        let att = |id: &str| Attachment { filename: "a.png".into(), mime_type: "image/png".into(), url: Some(format!("bridge://media/{id}")), ..Default::default() };
        // Asked for before the helper is up, as a chat drawn at launch does.
        let early = tokio::spawn(async move { media::fetch(&att("pic%2F1")).await });
        rig.start();
        rig.status(ConnectorState::Live).await;
        let path = early.await.unwrap().unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "bytes of pic/1");
        assert!(path.starts_with(home().join("media")), "{}", path.display());
        assert_eq!(media::cached_path(&att("pic%2F1")), Some(path.clone()));
        media::fetch(&att("pic%2F1")).await.unwrap();
        assert_eq!(rig.requests("fetch_media").len(), 1);
        let quarantined = std::process::Command::new("xattr").arg("-p").arg("com.apple.quarantine").arg(&path).output().unwrap();
        assert!(String::from_utf8_lossy(&quarantined.stdout).contains("Birdsong"));

        for (id, why) in [("gone", "no longer available"), ("escape", "outside"), ("escape-relative", "outside")] {
            let e = media::fetch(&att(id)).await.unwrap_err();
            assert!(e.to_string().contains(why), "{id}: {e}");
        }
        assert!(media::fetch(&Attachment { url: Some("bridge://nobody/x".into()), ..att("x") }).await.is_err());

        rig.acked(1).await;
        for handle in ["whatsapp:ann", "c1"] {
            let face = avatars::fetch(handle).await.unwrap().unwrap();
            assert_eq!(fs::read_to_string(face).unwrap(), "bytes of face");
        }
    });
}

#[test]
fn signing_in_wakes_the_account() {
    test(async {
        let mut rig = Rig::new("signin");
        rig.start();
        let detail = rig.status(ConnectorState::Error).await.unwrap();
        assert!(detail.contains("Sign in to WhatsApp again"), "{detail}");
        tokio::time::sleep(Duration::from_millis(2500)).await;
        assert_eq!(rig.runs(), 1, "no restarts while signed out");

        let login = Login::open("whatsapp", "signin").await.unwrap();
        let flows = login.flows().await.unwrap();
        assert_eq!(flows.iter().map(|f| f.id.as_str()).collect::<Vec<_>>(), ["qr", "phone"]);
        let e = login.start("passkey").await.unwrap_err();
        assert_eq!(e.downcast_ref::<BridgeError>().unwrap().code, "unsupported");
        assert_eq!(login.start("qr").await.unwrap(), Step::Qr { instructions: "Scan it".into(), data: "qr-1".into(), image_url: None });
        assert!(matches!(login.wait().await.unwrap(), Step::Qr { data, .. } if data == "qr-2"));
        let pending = login.wait().await.unwrap();
        assert_eq!(format!("{pending:?}"), "Pending");
        assert_eq!(login.wait().await.unwrap(), Step::Done { id: "me".into(), name: "+1 555".into() });
        login.finish().await.unwrap();
        rig.status(ConnectorState::Live).await;

        rig.push(json!({"event": "state", "state": "logged_out", "detail": "removed on the phone"}));
        let detail = rig.status(ConnectorState::Error).await.unwrap();
        assert!(detail.contains("Sign in to WhatsApp again"), "{detail}");
        let runs = rig.runs();
        tokio::time::sleep(Duration::from_millis(2500)).await;
        assert_eq!(rig.runs(), runs);
        rig.push(message(1, "m1", "x"));
        let e = rig.engine.connector("signin").unwrap().send(&Conversation { id: "x".into(), account_id: "signin".into(), kind: Default::default(), external_id: "c1".into(), title: String::new(), participants: vec![], last_activity: 0, unread_count: 0, archived: false, muted: false }, "hi", None).await.unwrap_err();
        assert!(e.to_string().contains("signed out"), "{e}");
    });
}

#[test]
fn login_forms_web_pages_and_cancelling() {
    test(async {
        let dir = home().join("bridges/form");
        let login = Login::open("twitter", "form").await.unwrap();
        assert_eq!(mode(&dir), 0o700);
        let Step::Input { fields, .. } = login.start("phone").await.unwrap() else { panic!("expected a form") };
        assert_eq!((fields[0].kind.as_str(), fields[1].options[0].label.as_str(), fields[1].options[1].label.as_str()), ("phone_number", "us", "Canada"));
        let form = |v: &str| HashMap::from([("phone".to_string(), v.to_string())]);
        let e = login.input(form("abc")).await.unwrap_err();
        assert_eq!(e.to_string(), "That isn't a phone number.");
        assert!(matches!(login.input(form("+1555")).await.unwrap(), Step::Code { data, .. } if data == "ABCD-1234"));
        let pid = fs::read_to_string(dir.join("pid")).unwrap();
        login.cancel().await;
        assert!(!dir.exists(), "cancelling leaves nothing behind");
        assert!(!alive(&pid));

        let login = Login::open("twitter", "form").await.unwrap();
        let Step::Browser { cookies, .. } = login.start("web").await.unwrap() else { panic!("expected a page") };
        assert_eq!((cookies.url.as_str(), cookies.fields[0].sources[0].kind.as_str()), ("https://x.test", "cookie"));
        assert!(matches!(login.cookies(HashMap::from([("auth".into(), "c00kie".into())])).await.unwrap(), Step::Done { .. }));
        login.finish().await.unwrap();
        assert!(dir.join("login").exists());

        // Trying to sign in again and changing one's mind keeps the old sign-in.
        Login::open("twitter", "form").await.unwrap().cancel().await;
        assert!(dir.join("login").exists());

        let login = Login::open("twitter", "form").await.unwrap();
        let pid = fs::read_to_string(dir.join("pid")).unwrap();
        assert!(alive(&pid));
        drop(login);
        until("a dropped sign-in stops its helper", || !alive(&pid)).await;

        assert!(Login::open("myspace", "x").await.is_err());
        assert!(Login::open("twitter", "../x").await.is_err());
        assert!(!home().join("x").exists());
    });
}

#[test]
fn a_login_borrows_the_folder_from_a_running_account() {
    test(async {
        let mut rig = Rig::new("borrow").signed_in();
        rig.start();
        rig.status(ConnectorState::Live).await;
        let first = rig.read("pid");
        let login = Login::open("whatsapp", "borrow").await.unwrap();
        assert!(!alive(&first), "two helpers never share a folder");
        login.cancel().await;
        rig.status(ConnectorState::Live).await;
        assert_eq!(rig.runs(), 3);
    });
}

#[test]
fn stopping_kills_the_helper() {
    test(async {
        let mut rig = Rig::new("stop").signed_in();
        rig.start();
        rig.status(ConnectorState::Live).await;
        let pid = rig.read("pid");
        assert!(alive(&pid));
        rig.engine.stop_all();
        until("the helper is gone", || !alive(&pid)).await;
        rig.engine.start("stop");
        rig.status(ConnectorState::Live).await;
        assert_eq!(rig.runs(), 2);
    });
}

#[test]
fn removing_signs_out_and_deletes_the_folder() {
    test(async {
        let mark = |id: &str| home().join("bridges").join(format!("{id}.logged-out"));
        let mut rig = Rig::new("gone").signed_in();
        rig.start();
        rig.status(ConnectorState::Live).await;
        remove(&config("gone")).await.unwrap();
        assert!(mark("gone").exists() && !rig.dir.exists());
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!rig.dir.exists(), "the connector doesn't bring the folder back");
        rig.engine.remove_account_in("gone", &home());

        let rig = Rig::new("gone2").signed_in();
        remove(&config("gone2")).await.unwrap();
        assert!(mark("gone2").exists() && !rig.dir.exists());

        let rig = Rig::new("gone3").signed_in();
        fs::write(rig.dir.join("offline"), "").unwrap();
        let e = remove(&config("gone3")).await.unwrap_err();
        assert!(e.to_string().contains("couldn't sign out of WhatsApp: No connection."), "{e}");
        assert!(!rig.dir.exists());
        remove(&config("gone3")).await.unwrap();
    });
}
