#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use ::core::prelude::v1::test;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Once};

use birdsong_core::secrets::{self, Purpose};
use birdsong_core::{Account, AccountKind, Connector, Context, Conversation, EngineEvent, Store};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use url::Url;

use crate::matrix::{self, MatrixConnector, keys};
use crate::naming::*;
use crate::{beeper, crypto, dispatch, media, setup, ssss, transport};

static HOME: Once = Once::new();

fn home() -> PathBuf {
    HOME.call_once(|| {
        let dir = std::env::temp_dir().join(format!("birdsong-matrix-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        unsafe { std::env::set_var("BIRDSONG_HOME", &dir) };
    });
    PathBuf::from(std::env::var("BIRDSONG_HOME").unwrap())
}

const ME: &str = "@me:example.org";

fn account(id: &str) -> Account {
    Account {
        id: id.into(),
        kind: AccountKind::Matrix,
        label: "Test".into(),
        self_handle: ME.into(),
        color_hex: "#4DAB6D".into(),
    }
}

fn context(id: &str) -> (Context, Arc<Store>, UnboundedReceiver<EngineEvent>) {
    let store = Arc::new(Store::in_memory().unwrap());
    let acct = account(id);
    store.upsert_account(&acct).unwrap();
    let (tx, rx) = unbounded_channel();
    (Context::new(store.clone(), &acct, tx), store, rx)
}

fn connector(id: &str, homeserver: &str) -> MatrixConnector {
    home();
    let dir = home().join("crypto-tests").join(id);
    MatrixConnector::with_crypto_dir(account(id), Url::parse(homeserver).unwrap(), id, dir)
}

fn messages(store: &Store, account: &str, room: &str) -> Vec<birdsong_core::Message> {
    let conv = store.conversation_by_external(account, room).unwrap().expect("conversation");
    store.conversation(&conv.id).unwrap().unwrap().1
}

#[derive(Debug, Clone)]
struct Req {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

impl Req {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
}

type Handler = Arc<dyn Fn(&Req) -> (u16, Vec<(String, String)>, Vec<u8>) + Send + Sync>;

struct Mock {
    base: String,
    log: Arc<Mutex<Vec<Req>>>,
}

async fn mock(handler: Handler) -> Mock {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let log: Arc<Mutex<Vec<Req>>> = Arc::default();
    let l = log.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else { return };
            let h = handler.clone();
            let l = l.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 8192];
                let head_end = loop {
                    let n = sock.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break p + 4;
                    }
                };
                let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
                let mut lines = head.split("\r\n");
                let first = lines.next().unwrap_or("");
                let mut parts = first.split(' ');
                let method = parts.next().unwrap_or("").to_string();
                let path = parts.next().unwrap_or("").to_string();
                let mut headers = HashMap::new();
                for line in lines {
                    if let Some((k, v)) = line.split_once(':') {
                        headers.insert(k.trim().to_lowercase(), v.trim().to_string());
                    }
                }
                let len: usize = headers.get("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
                let mut body = buf[head_end..].to_vec();
                while body.len() < len {
                    let n = sock.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    body.extend_from_slice(&tmp[..n]);
                }
                let req = Req { method, path, headers, body };
                let (status, extra, out) = h(&req);
                l.lock().push(req);
                let mut resp = format!("HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n", out.len());
                for (k, v) in extra {
                    resp.push_str(&format!("{k}: {v}\r\n"));
                }
                resp.push_str("\r\n");
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.write_all(&out).await;
                let _ = sock.shutdown().await;
            });
        }
    });
    Mock { base: format!("http://{addr}"), log }
}

fn ok(v: Value) -> (u16, Vec<(String, String)>, Vec<u8>) {
    (200, vec![("Content-Type".into(), "application/json".into())], serde_json::to_vec(&v).unwrap())
}

fn status(code: u16, v: Value) -> (u16, Vec<(String, String)>, Vec<u8>) {
    (code, vec![], serde_json::to_vec(&v).unwrap())
}

#[test]
fn pinned_state_keys_and_paths() {
    home();
    assert_eq!(keys::SINCE, "since");
    assert_eq!(keys::OLM_RESET, "olmreset1");
    assert_eq!(keys::SELF_SIGNED, "selfsigned1");
    assert_eq!(keys::BACKUP_BODY_FIX, "backupbodyfix1");
    assert_eq!(keys::BACKUP_VERSION, "backup_version");
    assert_eq!(keys::encrypted("!r:x"), "enc.!r:x");
    assert_eq!(keys::share_fix("!r:x"), "sharefix1.!r:x");
    assert_eq!(keys::device_default("matrix-a-b"), "matrix.device.matrix-a-b");
    assert_eq!(keys::LEGACY_PREFS_DOMAIN, "com.omnibox.app");
    assert_eq!(keys::BACKUP_CREDENTIALS_FILE, "backup-credentials.json");
    assert_eq!(crypto::STORE_FILE, "matrix-sdk-crypto.sqlite3");
    assert_eq!(secrets::key("acct", Purpose::MatrixToken), "acct.matrix-token");
    assert_eq!(secrets::key("acct", Purpose::Matrix), "acct.matrix");
    assert_eq!(secrets::key("acct", Purpose::BackupKey), "acct.backup-key");
    assert_eq!(beeper::KEYCHAIN_SERVICE, "beeper-desktop-api");
    assert_eq!(beeper::KEYCHAIN_ACCOUNT, "beeper");
    assert_eq!(beeper::DEFAULT_BASE_URL, "http://localhost:23373");
    assert_eq!(INITIAL_SYNC_FILTER, r#"{"room":{"timeline":{"limit":40},"state":{"lazy_load_members":true}}}"#);
    let dir = matrix::crypto_dir("matrix-changg-beeper-com");
    assert!(dir.ends_with("crypto/matrix-changg-beeper-com"));
}

#[test]
fn naming_helpers() {
    home();
    assert_eq!(localpart("@alice:example.org"), "alice");
    assert_eq!(localpart("alice"), "alice");
    assert_eq!(localpart("@nocolon"), "@nocolon");
    assert_eq!(localpart("@:x"), "");
    let mut names = HashMap::new();
    names.insert("@a:x".to_string(), "Ann".to_string());
    let ids = |n: usize| (0..n).map(|i| if i == 0 { "@a:x".to_string() } else { format!("@u{i}:x") }).collect::<Vec<_>>();
    assert_eq!(describe_members(&ids(1), &names), "Ann");
    assert_eq!(describe_members(&ids(2), &names), "Ann and u1");
    assert_eq!(describe_members(&ids(3), &names), "Ann, u1 and u2");
    assert_eq!(describe_members(&ids(6), &names), "Ann, u1 and 4 others");
    assert_eq!(describe_members(&[], &names), "");
    assert_eq!(fallback_title("!r:x", &["@me:x".into()], "@me:x"), "!r:x");
    assert_eq!(strip_reply_fallback("> <@a:x> hi\n> there\n\nreply"), "reply");
    assert_eq!(strip_reply_fallback("> only quotes"), "> only quotes");
    assert_eq!(strip_reply_fallback("plain"), "plain");
    assert_eq!(strip_reply_fallback(""), "");
    assert_eq!(render(Some("m.emote"), "waves", Some("@a:x"), Some(&names)), "* Ann waves");
    assert_eq!(render(Some("m.emote"), "waves", Some("@b:x"), None), "* b waves");
    assert_eq!(render(Some("m.emote"), "waves", None, None), "* someone waves");
    assert_eq!(render(Some("m.text"), "hi", None, None), "hi");
    assert_eq!(timestamp(&json!({"origin_server_ts": 1_700_000_000_000_i64})), 1_700_000_000_000);
    assert_eq!(timestamp(&json!({"origin_server_ts": 1.5e12})), 1_500_000_000_000);
    assert!(timestamp(&json!({"origin_server_ts": "soon"})) > 0);
}

#[test]
fn media_urls() {
    home();
    let hs = Url::parse("https://matrix.example.org").unwrap();
    assert_eq!(
        transport::download_url("mxc://example.org/abcDEF123", &hs).unwrap().as_str(),
        "https://matrix.example.org/_matrix/client/v1/media/download/example.org/abcDEF123"
    );
    assert_eq!(
        transport::thumbnail_url("mxc://example.org/abc", &hs).unwrap().as_str(),
        "https://matrix.example.org/_matrix/client/v1/media/thumbnail/example.org/abc?width=96&height=96&method=crop"
    );
    let slash = Url::parse("https://matrix.example.org/").unwrap();
    assert_eq!(
        transport::download_url("mxc://s/id", &slash).unwrap().as_str(),
        "https://matrix.example.org/_matrix/client/v1/media/download/s/id"
    );
    for bad in ["", "mxc://", "mxc://server", "mxc://server/", "mxc:///id", "https://x/y", "mxc:/x/y"] {
        assert!(transport::download_url(bad, &hs).is_none(), "{bad}");
        assert!(transport::thumbnail_url(bad, &hs).is_none(), "{bad}");
    }
    let odd = transport::download_url("mxc://s/a b?c#d", &hs).unwrap();
    assert!(!odd.as_str().contains(' ') && odd.query().is_none() && odd.fragment().is_none());
    assert!(transport::build_url(&hs, "/a?b", &[]).is_none());
    assert_eq!(transport::escape("!room:example.org"), "%21room%3Aexample%2Eorg");
    let q = transport::build_url(&hs, "/_matrix/client/v3/sync", &[("filter", INITIAL_SYNC_FILTER)]).unwrap();
    assert_eq!(q.query_pairs().next().unwrap().1, INITIAL_SYNC_FILTER);
    assert_eq!(media::cache_key("https://x/y", "image/png", "a.png").len(), 44);
    assert!(media::cache_key("u", "image/x-odd", "").ends_with(".img"));
    assert!(media::cache_key("u", "application/pdf", "doc.PDF").ends_with(".pdf"));
    assert!(media::cache_key("u", "application/pdf", "../../etc").ends_with(".bin"));
}

#[test]
fn recovery_keys_and_secret_storage() {
    home();
    let key: Vec<u8> = (0u8..32).collect();
    let encoded = ssss::encode_recovery_key(&key);
    let spaced: String = encoded.chars().collect::<Vec<_>>().chunks(4).map(|c| c.iter().collect::<String>()).collect::<Vec<_>>().join(" ");
    assert_eq!(ssss::decode_recovery_key(&spaced).unwrap(), key);
    assert!(ssss::decode_recovery_key("").is_err());
    assert!(ssss::decode_recovery_key("0OIl").is_err());
    assert!(ssss::decode_recovery_key("abc").is_err());
    let mut tampered: Vec<char> = encoded.chars().collect();
    tampered[10] = if tampered[10] == 'a' { 'b' } else { 'a' };
    assert!(ssss::decode_recovery_key(&tampered.into_iter().collect::<String>()).is_err());
    let mut bad_header = vec![0x8C, 0x01];
    bad_header.extend_from_slice(&key);
    let p = bad_header.iter().fold(0u8, |a, b| a ^ b);
    bad_header.push(p);
    assert!(ssss::decode_recovery_key(&ssss::base58_encode(&bad_header)).is_err());
    assert!(ssss::decode_recovery_key(&"z".repeat(5000)).is_err());

    assert_eq!(ssss::base58_decode(&ssss::base58_encode(&[0, 0, 1, 2, 255])).unwrap(), vec![0, 0, 1, 2, 255]);

    let secret = ssss::encrypt_secret(b"backup-seed", "m.megolm_backup.v1", &key, [7u8; 16]);
    assert_eq!(ssss::decrypt_secret(&secret, "m.megolm_backup.v1", &key).unwrap(), b"backup-seed");
    assert!(ssss::decrypt_secret(&secret, "m.cross_signing.master", &key).is_err());
    assert!(ssss::decrypt_secret(&secret, "m.megolm_backup.v1", &[1u8; 32]).is_err());

    let (aes, mac_key) = ssss::derive_keys(&key, "m.megolm_backup.v1");
    let ct = ssss::aes_ctr(b"legacy", &aes, &[3u8; 16]).unwrap();
    let ct_b64 = ssss::encode_base64(&ct);
    use hmac::Mac;
    let mut m = hmac::Hmac::<sha2::Sha256>::new_from_slice(&mac_key).unwrap();
    m.update(ct_b64.as_bytes());
    let legacy = ssss::EncryptedSecret {
        iv: ssss::encode_base64(&[3u8; 16]),
        ciphertext: ct_b64,
        mac: ssss::encode_base64(&m.finalize().into_bytes()),
    };
    assert_eq!(ssss::decrypt_secret(&legacy, "m.megolm_backup.v1", &key).unwrap(), b"legacy");

    let check = ssss::encrypt_secret(&[0u8; 32], "", &key, [9u8; 16]);
    assert!(ssss::verify_key(&key, &check.iv, &check.mac));
    assert!(!ssss::verify_key(&[2u8; 32], &check.iv, &check.mac));
    assert!(!ssss::verify_key(&key, "!!", &check.mac));
    assert!(!ssss::verify_key(&key, &check.iv, "short"));

    let bad = ssss::EncryptedSecret { iv: "AAAA".into(), ciphertext: "%%%".into(), mac: "x".into() };
    assert!(ssss::decrypt_secret(&bad, "n", &key).is_err());
    assert!(ssss::EncryptedSecret::from_json(&json!({"iv": 1})).is_none());
}

#[test]
fn crypto_primitives_match_known_vectors() {
    home();
    let key = hex::decode("603deb1015ca71be2b73aef0857d77811f352c073b6108d72d9810a30914dff4").unwrap();
    let iv = hex::decode("f0f1f2f3f4f5f6f7f8f9fafbfcfdfeff").unwrap();
    let pt = hex::decode("6bc1bee22e409f96e93d7e117393172a").unwrap();
    assert_eq!(hex::encode(ssss::aes_ctr(&pt, &key, &iv).unwrap()), "601ec313775789a5b7a7f504bbf3d228");
    assert!(ssss::aes_ctr(&pt, &key[..5], &iv).is_err());
    assert_eq!(
        hex::encode(ssss::key_from_passphrase("password", "salt", 1)),
        "867f70cf1ade02cff3752599a3a53dc4af34c7a669815ae5d513554e1c8cf252"
    );
    assert_eq!(ssss::decode_base64("-_8"), ssss::decode_base64("+/8="));
    assert_eq!(ssss::decode_base64("aGk"), Some(b"hi".to_vec()));
    assert_eq!(ssss::decode_base64("not base64!"), None);
    assert!(media::decrypt_if_needed(b"x", Some("short"), Some("AAAAAAAAAAAAAAAAAAAAAA")).is_none());
    assert!(media::decrypt_if_needed(b"x", None, None).is_none());
}

fn fixture_sync() -> Value {
    json!({
        "next_batch": "s2",
        "account_data": { "events": [
            { "type": "m.direct", "content": { "@bob:example.org": ["!dm:example.org"], "@bad:x": "notalist" } },
            "garbage"
        ]},
        "rooms": {
            "join": {
                "!team:example.org": {
                    "summary": { "m.heroes": ["@ann:example.org"] },
                    "state": { "events": [
                        { "type": "m.room.name", "content": { "name": "Team Room" } },
                        { "type": "m.room.member", "state_key": "@ann:example.org", "content": { "membership": "join", "displayname": "Ann Example", "avatar_url": "mxc://example.org/ann" } },
                        { "type": "m.room.member", "state_key": ME, "content": { "membership": "join" } },
                        { "type": "m.room.member", "content": { "membership": "join" } },
                        { "type": 7 },
                        42
                    ]},
                    "timeline": { "events": [
                        { "type": "m.room.message", "event_id": "$m1", "sender": "@ann:example.org", "origin_server_ts": 1000, "content": { "msgtype": "m.text", "body": "hello team" } },
                        { "type": "m.room.message", "event_id": "$m2", "sender": "@ann:example.org", "origin_server_ts": 2000, "content": { "msgtype": "m.emote", "body": "waves" } },
                        { "type": "m.room.message", "event_id": "$m3", "sender": ME, "origin_server_ts": 3000, "content": { "msgtype": "m.text", "body": "> <@ann:example.org> hello team\n\nhi Ann", "m.relates_to": { "m.in_reply_to": { "event_id": "$m1" } } } },
                        { "type": "m.room.message", "event_id": "$m4", "sender": "@ann:example.org", "origin_server_ts": 4000, "content": { "msgtype": "m.image", "body": "cat.png", "url": "mxc://example.org/cat", "info": { "mimetype": "image/png", "size": 1234 } } },
                        { "type": "m.room.message", "event_id": "$m5", "sender": "@ann:example.org", "origin_server_ts": 5000, "content": { "msgtype": "m.file", "body": "doc.pdf", "file": { "url": "mxc://example.org/doc", "key": { "k": "a2V5" }, "iv": "aXY" }, "info": { "size": "big" } } },
                        { "type": "m.room.message", "event_id": "$m6", "sender": "@ann:example.org", "origin_server_ts": 6000, "content": { "msgtype": "m.text", "body": "* hello everyone", "m.new_content": { "msgtype": "m.text", "body": "hello everyone" }, "m.relates_to": { "rel_type": "m.replace", "event_id": "$m1" } } },
                        { "type": "m.reaction", "event_id": "$r1", "sender": ME, "content": { "m.relates_to": { "rel_type": "m.annotation", "event_id": "$m1", "key": "👍" } } },
                        { "type": "m.reaction", "event_id": "$r2", "sender": "@ann:example.org", "content": { "m.relates_to": { "rel_type": "m.annotation", "event_id": "$m1", "key": "🎉" } } },
                        { "type": "m.room.redaction", "event_id": "$x1", "sender": "@ann:example.org", "redacts": "$r2", "content": {} },
                        { "type": "m.room.message", "event_id": "$m7", "sender": "@ann:example.org", "origin_server_ts": 7000, "content": { "msgtype": "m.text", "body": "oops" } },
                        { "type": "m.room.redaction", "event_id": "$x2", "sender": "@ann:example.org", "content": { "redacts": "$m7" } },
                        { "type": "m.room.message", "event_id": "$m8", "sender": "@ann:example.org", "content": { "body": "" } },
                        { "type": "m.room.message", "event_id": "$m9", "sender": "@ann:example.org", "content": { "body": "gone" }, "unsigned": { "redacted_because": {} } },
                        { "type": "m.room.message", "sender": "@ann:example.org", "content": { "body": "no id" } },
                        { "type": "m.room.message", "event_id": "$m10", "sender": "@ann:example.org", "content": "not an object" },
                        { "type": "m.room.encrypted", "event_id": "$e1", "sender": "@ann:example.org", "origin_server_ts": 8000, "content": { "algorithm": "m.megolm.v1.aes-sha2", "ciphertext": "AAAA", "session_id": "S", "sender_key": "K" } },
                        { "type": "m.room.encryption", "state_key": "", "content": { "algorithm": "m.megolm.v1.aes-sha2" } }
                    ], "limited": false }
                },
                "!dm:example.org": {
                    "timeline": { "events": [
                        { "type": "m.room.message", "event_id": "$d1", "sender": "@bob:example.org", "origin_server_ts": 100, "content": { "msgtype": "m.text", "body": "hey" } }
                    ]}
                },
                "!weird:example.org": "not an object",
                "!empty:example.org": { "timeline": { "events": "nope" }, "state": [] }
            },
            "leave": { "!gone:example.org": {} }
        }
    })
}

#[tokio::test]
async fn sync_processing_maps_events_like_the_swift_connector() {
    home();
    let (ctx, store, _rx) = context("acct-sync");
    let c = connector("acct-sync", "https://matrix.example.org");
    c.process_sync(&ctx, &fixture_sync()).await;

    let msgs = messages(&store, "acct-sync", "!team:example.org");
    let by_id: HashMap<&str, &birdsong_core::Message> = msgs.iter().map(|m| (m.external_id.as_str(), m)).collect();
    assert_eq!(by_id["$m1"].body, "hello everyone");
    assert_eq!(by_id["$m1"].sender_name, "Ann Example");
    assert_eq!(by_id["$m1"].reactions, vec!["👍".to_string()]);
    assert_eq!(by_id["$m2"].body, "* Ann Example waves");
    assert_eq!(by_id["$m3"].body, "hi Ann");
    assert!(by_id["$m3"].outbound);
    let img = &by_id["$m4"].attachments[0];
    assert_eq!(img.url.as_deref(), Some("https://matrix.example.org/_matrix/client/v1/media/download/example.org/cat"));
    assert_eq!((img.mime_type.as_str(), img.size, img.filename.as_str()), ("image/png", 1234, "cat.png"));
    let doc = &by_id["$m5"].attachments[0];
    assert_eq!((doc.key.as_deref(), doc.iv.as_deref(), doc.size), (Some("a2V5"), Some("aXY"), 0));
    assert_eq!(doc.mime_type, "application/octet-stream");
    assert!(!by_id.contains_key("$m6"));
    assert!(!by_id.contains_key("$m7"));
    for absent in ["$m8", "$m9", "$m10"] {
        assert!(!by_id.contains_key(absent), "{absent}");
    }
    assert_eq!(by_id["$e1"].body, ENCRYPTED_PLACEHOLDER);
    assert_eq!(by_id["$m1"].sent_at, 1000);

    let conv = store.conversation_by_external("acct-sync", "!team:example.org").unwrap().unwrap();
    assert_eq!(conv.title, "Team Room");
    assert_eq!(ctx.cursor("enc.!team:example.org").as_deref(), Some("1"));
    assert!(c.room("!team:example.org").unwrap().is_encrypted);
    assert_eq!(c.last_event_id("!team:example.org").as_deref(), Some("$m7"));
    assert!(crate::avatars::source("@ann:example.org").unwrap().url.contains("/media/thumbnail/example.org/ann"));

    let dm = store.conversation_by_external("acct-sync", "!dm:example.org").unwrap().unwrap();
    assert_eq!(dm.title, "bob");
    assert!(store.conversation_by_external("acct-sync", "!weird:example.org").unwrap().is_none());

    c.process_sync(&ctx, &fixture_sync()).await;
    assert_eq!(messages(&store, "acct-sync", "!team:example.org").len(), msgs.len());
}

#[tokio::test]
async fn hostile_sync_payloads_never_panic() {
    home();
    let (ctx, _store, _rx) = context("acct-hostile");
    let c = connector("acct-hostile", "https://matrix.example.org");
    let mut deep = json!("x");
    for _ in 0..100 {
        deep = json!([deep]);
    }
    let payloads = vec![
        json!(null),
        json!([]),
        json!({"rooms": []}),
        json!({"rooms": {"join": []}}),
        json!({"rooms": {"join": {"!a:x": {"timeline": {"events": [null, 1, "s", [], {"type": null}]}}}}}),
        json!({"rooms": {"join": {"!a:x": {"summary": {"m.heroes": [1, null, "@h:x"]}, "timeline": {"events": [
            {"type": "m.room.message", "event_id": 5, "sender": [], "content": {"body": {}}},
            {"type": "m.room.message", "event_id": "$1", "sender": "@s:x", "origin_server_ts": "NaN", "content": {"body": "ok", "msgtype": 3, "url": 9, "info": []}},
            {"type": "m.room.message", "event_id": "$2", "sender": "@s:x", "content": {"body": "ok", "msgtype": "m.image", "url": "mxc://%%%/\u{0}", "info": {"size": 1e300}}},
            {"type": "m.room.message", "event_id": "$3", "sender": "@s:x", "content": {"body": "x", "m.relates_to": {"rel_type": "m.replace", "event_id": 4}}},
            {"type": "m.room.redaction", "redacts": 5},
            {"type": "m.reaction", "event_id": "$r", "content": {"m.relates_to": {"rel_type": "m.annotation", "event_id": "$1", "key": "k".repeat(1000)}}},
            {"type": "m.room.encrypted", "event_id": "$e"},
            {"type": "m.room.member", "state_key": "@s:x", "content": {"membership": "join", "displayname": 5}}
        ]}}}}}),
        json!({"account_data": {"events": {"type": "m.direct"}}, "rooms": {"leave": []}}),
        json!({"account_data": {"events": [{"type": "m.direct", "content": []}]}}),
        json!({"rooms": {"join": {"!deep:x": {"timeline": {"events": [{"type": "m.room.message", "event_id": "$d", "sender": "@s:x", "content": {"body": "deep", "extra": deep}}]}}}}}),
    ];
    for p in &payloads {
        c.process_sync(&ctx, p).await;
    }
    let slice = crypto::SyncSlice::from_sync(&json!({"to_device": {"events": "x"}, "device_lists": {"changed": [1, "@a:x"]}, "device_one_time_keys_count": {"signed_curve25519": "fifty", "x": 3}}));
    assert_eq!(slice.changed_devices, vec!["@a:x".to_string()]);
    assert_eq!(slice.one_time_key_counts.len(), 1);
    assert!(slice.to_device_events.is_empty());
    assert!(serde_json::from_str::<Value>(&"[".repeat(10_000)).is_err());
}

#[tokio::test]
async fn sends_reads_and_resolves_names_through_the_client_server_api() {
    home();
    let handler: Handler = Arc::new(|r: &Req| {
        if r.path.contains("/state/m.room.encryption") {
            return status(404, json!({"errcode": "M_NOT_FOUND", "error": "no"}));
        }
        if r.path.starts_with("/_matrix/client/v3/profile/%40zed") {
            return ok(json!({"displayname": "Zed Person", "avatar_url": "mxc://example.org/zed"}));
        }
        if r.path.starts_with("/_matrix/client/v3/profile/") {
            return status(404, json!({"errcode": "M_NOT_FOUND"}));
        }
        if r.path.contains("/state/m.room.name") {
            return ok(json!({"name": "Fetched Name"}));
        }
        ok(json!({"event_id": "$sent"}))
    });
    let m = mock(handler).await;
    let (ctx, store, _rx) = context("acct-net");
    let c = connector("acct-net", &m.base);
    c.process_sync(
        &ctx,
        &json!({"rooms": {"join": {"!plain:example.org": {"timeline": {"events": [
            {"type": "m.room.message", "event_id": "$p1", "sender": "@zed:example.org", "origin_server_ts": 1, "content": {"body": "yo"}}
        ]}}}}}),
    )
    .await;
    let conv = store.conversation_by_external("acct-net", "!plain:example.org").unwrap().unwrap();
    c.send(&conv, "hello there", None).await.unwrap();
    c.mark_read(&conv).await.unwrap();

    let log = m.log.lock().clone();
    let put = log.iter().find(|r| r.method == "PUT").expect("send request");
    assert!(put.path.starts_with("/_matrix/client/v3/rooms/%21plain%3Aexample%2Eorg/send/m.room.message/omnibox-"));
    assert_eq!(put.json(), json!({"msgtype": "m.text", "body": "hello there"}));
    let target = messages(&store, "acct-net", "!plain:example.org").into_iter().find(|m| m.external_id == "$p1").unwrap();
    c.reply(&conv, "sure", &target).await.unwrap();
    let log = m.log.lock().clone();
    let reply = log.iter().rev().find(|r| r.method == "PUT").unwrap();
    assert_eq!(reply.json(), json!({"msgtype": "m.text", "body": "sure", "m.relates_to": {"m.in_reply_to": {"event_id": "$p1"}}}));
    let receipt = log.iter().find(|r| r.path.contains("/receipt/m.read/")).expect("receipt");
    assert!(receipt.path.ends_with("/receipt/m.read/%24p1"));
    assert_eq!(ctx.cursor("enc.!plain:example.org").as_deref(), Some("0"));

    let inner_names = {
        let msgs = messages(&store, "acct-net", "!plain:example.org");
        msgs[0].sender_name.clone()
    };
    assert_eq!(inner_names, "zed");
}

#[tokio::test]
async fn encrypted_rooms_never_receive_plaintext() {
    home();
    let m = mock(Arc::new(|_r: &Req| ok(json!({})))).await;
    let (ctx, store, _rx) = context("acct-enc");
    let c = connector("acct-enc", &m.base);
    c.process_sync(&ctx, &json!({"rooms": {"join": {"!sec:example.org": {
        "state": {"events": [{"type": "m.room.encryption", "state_key": "", "content": {}}]},
        "timeline": {"events": [{"type": "m.room.message", "event_id": "$s", "sender": "@a:example.org", "content": {"body": "x"}}]}
    }}}}))
    .await;
    let conv = store.conversation_by_external("acct-enc", "!sec:example.org").unwrap().unwrap();
    let err = c.send(&conv, "secret", None).await.unwrap_err();
    assert!(format!("{err:#}").contains("encrypt"));
    assert!(m.log.lock().iter().all(|r| r.method != "PUT"));

    let failing = mock(Arc::new(|_r: &Req| status(500, json!({"error": "down"})))).await;
    let c2 = connector("acct-enc2", &failing.base);
    let fake = Conversation {
        id: "x".into(),
        account_id: "acct-enc2".into(),
        kind: AccountKind::Matrix,
        external_id: "!unknown:example.org".into(),
        title: String::new(),
        participants: vec![],
        last_activity: 0,
        unread_count: 0,
        archived: false,
        muted: false,
    };
    assert!(c2.send(&fake, "secret", None).await.is_err());
    assert!(failing.log.lock().iter().all(|r| r.method != "PUT"));
}

#[tokio::test]
async fn sender_and_room_names_resolve_via_profiles() {
    home();
    let handler: Handler = Arc::new(|r: &Req| {
        if r.path.starts_with("/_matrix/client/v3/profile/%40ghost") {
            return ok(json!({"displayname": "Ghost Bridge User"}));
        }
        if r.path.contains("/sync") {
            return ok(json!({"next_batch": "n1", "rooms": {"join": {"!g:example.org": {"summary": {"m.heroes": ["@ghost:example.org", ME]}, "timeline": {"events": [
                {"type": "m.room.message", "event_id": "$g1", "sender": "@ghost:example.org", "content": {"body": "boo"}}
            ]}}}}}));
        }
        status(404, json!({}))
    });
    let m = mock(handler).await;
    let (ctx, store, _rx) = context("acct-names");
    secrets::set(&secrets::key("acct-names", Purpose::MatrixToken), "tok").unwrap();
    let c = Arc::new(connector("acct-names", &m.base));
    std::fs::create_dir_all(c.crypto_directory()).unwrap();
    std::fs::write(c.crypto_directory().join(keys::DEVICE_ID_FILE), "DEV1").unwrap();
    ctx.set_cursor(keys::OLM_RESET, "1");
    let runner = c.clone();
    let rctx = ctx.clone();
    let task = tokio::spawn(async move { runner.run(rctx).await });
    for _ in 0..100 {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        if let Ok(Some(conv)) = store.conversation_by_external("acct-names", "!g:example.org")
            && conv.title == "Ghost Bridge User"
        {
            break;
        }
    }
    task.abort();
    let conv = store.conversation_by_external("acct-names", "!g:example.org").unwrap().unwrap();
    assert_eq!(conv.title, "Ghost Bridge User");
    assert_eq!(messages(&store, "acct-names", "!g:example.org")[0].sender_name, "Ghost Bridge User");
    assert_eq!(ctx.cursor("since").as_deref(), Some("n1"));
    let log = m.log.lock().clone();
    let first_sync = log.iter().find(|r| r.path.contains("/sync")).unwrap();
    assert!(first_sync.path.contains("filter="));
    assert_eq!(first_sync.headers.get("authorization").map(String::as_str), Some("Bearer tok"));
    assert!(log.iter().any(|r| r.path.contains("/keys/upload")), "crypto machine uploaded device keys");
    assert!(c.encryption_running());
    secrets::delete(&secrets::key("acct-names", Purpose::MatrixToken));
}

fn megolm_fixture(room: &str) -> (String, Value, Value) {
    use matrix_sdk_crypto::vodozemac::megolm::{GroupSession, InboundGroupSession, SessionConfig};
    use matrix_sdk_crypto::vodozemac::{Curve25519SecretKey, Ed25519SecretKey};
    let mut outbound = GroupSession::new(SessionConfig::version_1());
    let mut inbound = InboundGroupSession::new(&outbound.session_key(), SessionConfig::version_1());
    let sender_key = matrix_sdk_crypto::vodozemac::Curve25519PublicKey::from(&Curve25519SecretKey::new()).to_base64();
    let ed = Ed25519SecretKey::new().public_key().to_base64();
    let export = json!({
        "algorithm": "m.megolm.v1.aes-sha2",
        "room_id": room,
        "sender_key": sender_key,
        "session_id": outbound.session_id(),
        "session_key": inbound.export_at(0).unwrap().to_base64(),
        "sender_claimed_keys": { "ed25519": ed },
        "forwarding_curve25519_key_chain": []
    });
    let plaintext = json!({"type": "m.room.message", "room_id": room, "content": {"msgtype": "m.text", "body": "> quoted\n\nsecret hello", "m.relates_to": {"m.in_reply_to": {"event_id": "$q"}}}});
    let ciphertext = outbound.encrypt(plaintext.to_string()).to_base64();
    let event = json!({
        "type": "m.room.encrypted",
        "event_id": "$enc1",
        "sender": "@ann:example.org",
        "origin_server_ts": 9000,
        "room_id": room,
        "content": {
            "algorithm": "m.megolm.v1.aes-sha2",
            "sender_key": sender_key,
            "ciphertext": ciphertext,
            "session_id": outbound.session_id(),
            "device_id": "ANNDEVICE"
        }
    });
    (outbound.session_id(), export, event)
}

#[tokio::test]
async fn room_key_import_unlocks_pending_messages() {
    home();
    let m = mock(Arc::new(|r: &Req| {
        if r.path.contains("/keys/upload") {
            return ok(json!({"one_time_key_counts": {"signed_curve25519": 50}}));
        }
        ok(json!({}))
    }))
    .await;
    let (ctx, store, _rx) = context("acct-keys");
    let room = "!locked:example.org";
    let (_sid, export, event) = megolm_fixture(room);
    secrets::set(&secrets::key("acct-keys", Purpose::MatrixToken), "tok").unwrap();
    let c = Arc::new(connector("acct-keys", &m.base));
    std::fs::create_dir_all(c.crypto_directory()).unwrap();
    std::fs::write(c.crypto_directory().join(keys::DEVICE_ID_FILE), "KEYDEV").unwrap();
    ctx.set_cursor(keys::OLM_RESET, "1");
    let runner = c.clone();
    let rctx = ctx.clone();
    let task = tokio::spawn(async move { runner.run(rctx).await });
    for _ in 0..200 {
        if c.encryption_running() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    task.abort();
    assert!(c.encryption_running());

    c.process_sync(&ctx, &json!({"rooms": {"join": {room: {"timeline": {"events": [event]}}}}})).await;
    assert_eq!(messages(&store, "acct-keys", room)[0].body, ENCRYPTED_PLACEHOLDER);
    assert_eq!(store.pending_decryption_count("acct-keys").unwrap(), 1);

    let key: matrix_sdk_crypto::olm::ExportedRoomKey = serde_json::from_value(export).unwrap();
    let file = matrix_sdk_crypto::encrypt_room_key_export(&[key], "pass phrase", 10).unwrap();
    assert!(c.import_room_keys(file.clone(), "wrong".into()).await.is_err());
    let r = c.import_room_keys(file, "pass phrase".into()).await.unwrap();
    assert_eq!((r.imported, r.total), (1, 1));
    assert_eq!(messages(&store, "acct-keys", room)[0].body, "secret hello");
    assert_eq!(store.pending_decryption_count("acct-keys").unwrap(), 0);
    assert!(c.import_room_keys("garbage".into(), "x".into()).await.is_err());
    secrets::delete(&secrets::key("acct-keys", Purpose::MatrixToken));
}

#[test]
fn backup_helpers_tolerate_malformed_input() {
    home();
    let seed = {
        let k = matrix_sdk_crypto::store::types::BackupDecryptionKey::new();
        k.to_base64()
    };
    assert!(crypto::backup_public_key(&seed).is_some());
    assert!(crypto::backup_public_key("not a seed").is_none());
    let (keys, total) = crypto::decrypt_backup(
        &seed,
        &json!({"rooms": {"!r:x": {"sessions": {"s1": {"session_data": {"ephemeral": "x", "mac": "y", "ciphertext": "z"}}, "s2": {}, "s3": 5}}, "!q:x": []}}),
    )
    .unwrap();
    assert_eq!((keys.len(), total), (0, 3));
    assert_eq!(crypto::decrypt_backup(&seed, &json!({"nope": 1})).unwrap().1, 0);
    assert!(crypto::decrypt_backup("bad", &json!({})).is_err());
    assert!(matrix::decrypt_secret(&json!({"encrypted": {}}), "n", "k", &[0u8; 32]).is_err());
}

#[tokio::test]
async fn setup_login_discovery_and_probe() {
    home();
    let m = mock(Arc::new(|r: &Req| {
        if r.path == "/_matrix/client/v3/login" {
            let body = r.json();
            if body["password"] == "right" && body["identifier"]["user"] == "@me:example.org" {
                return ok(json!({"access_token": "T1", "device_id": "D1"}));
            }
            return status(403, json!({"errcode": "M_FORBIDDEN", "error": "Invalid password"}));
        }
        if r.path == "/_matrix/client/versions" {
            return ok(json!({"versions": ["v1.11"]}));
        }
        if r.path == "/.well-known/matrix/client" {
            return ok(json!({"m.homeserver": {"base_url": "https://matrix.example.org/"}}));
        }
        status(404, json!({}))
    }))
    .await;
    let l = setup::login(&m.base, "@me:example.org", "right").await.unwrap();
    assert_eq!(l, setup::Login { access_token: "T1".into(), device_id: Some("D1".into()) });
    assert_eq!(setup::login(&m.base, "@me:example.org", "wrong").await.unwrap_err(), "Invalid password");
    assert!(setup::login("not a url", "@me:x", "p").await.is_err());
    let body = setup::login_body("@u:x", "p", None);
    assert_eq!(body["initial_device_display_name"], "Birdsong");
    assert_eq!(body["type"], "m.login.password");
    assert!(body.get("device_id").is_none());
    assert_eq!(setup::login_body("@u:x", "p", Some("D")).get("device_id"), Some(&json!("D")));
    assert!(setup::probe_homeserver(&m.base).await);
    assert!(!setup::probe_homeserver("ftp://x").await);
    let host = m.base.trim_start_matches("http://");
    assert_eq!(setup::discover_with(&format!("@me:{host}"), "http").await.as_deref(), Some("https://matrix.example.org"));
    assert_eq!(setup::server_name("@a:beeper.com"), Some("beeper.com"));
    assert_eq!(setup::server_name("nocolon"), None);
}

#[tokio::test]
async fn media_fetch_strips_auth_on_redirect_and_decrypts() {
    home();
    home();
    let key = [5u8; 32];
    let iv = [0u8; 16];
    let plaintext = b"\x89PNG fake image bytes".to_vec();
    let encrypted = ssss::aes_ctr(&plaintext, &key, &iv).unwrap();
    let enc_body = encrypted.clone();
    let m = mock(Arc::new(move |r: &Req| {
        if r.path.starts_with("/_matrix/client/v1/media/download/") {
            return (307, vec![("Location".into(), "/signed/blob".into())], vec![]);
        }
        if r.path == "/signed/blob" {
            return (200, vec![], enc_body.clone());
        }
        (404, vec![], vec![])
    }))
    .await;
    let hs = Url::parse(&m.base).unwrap();
    let att = birdsong_core::Attachment {
        filename: "pic.png".into(),
        mime_type: "image/png".into(),
        size: 0,
        url: transport::download_url("mxc://example.org/pic", &hs).map(|u| u.to_string()),
        key: Some(ssss::encode_base64(&key)),
        iv: Some(ssss::encode_base64(&iv)),
    };
    media::set_token(hs.host_str().unwrap(), "media-token");
    let path = media::fetch(&att).await.unwrap();
    assert!(path.starts_with(home().join("media")));
    assert_eq!(std::fs::read(&path).unwrap(), plaintext);
    assert_eq!(media::cached_path(&att), Some(path));
    let log = m.log.lock().clone();
    assert_eq!(log[0].headers.get("authorization").map(String::as_str), Some("Bearer media-token"));
    assert!(!log[1].headers.contains_key("authorization"));

    let missing = birdsong_core::Attachment { url: Some(format!("{}/nothing", m.base)), ..Default::default() };
    assert!(media::fetch(&missing).await.is_err());
    assert!(media::fetch(&birdsong_core::Attachment::default()).await.is_err());
    let weird = birdsong_core::Attachment { url: Some("javascript:alert(1)".into()), ..Default::default() };
    assert!(media::fetch(&weird).await.is_err());
}

fn beeper_handler(network: &'static str) -> Handler {
    Arc::new(move |r: &Req| {
        if r.path.starts_with("/v1/chats?") {
            return ok(json!({"items": [
                {"id": "!c1:beeper.local", "network": network, "title": "Friends", "type": "group", "lastActivity": "2026-01-01T00:00:00Z", "unreadCount": 1,
                 "participants": {"items": [{"id": "@p:beeper", "fullName": "Pat", "imgURL": "/tmp/pat.png"}, 5]}},
                {"id": 5},
                {"title": "no id"}
            ], "hasMore": false}));
        }
        if r.path.starts_with("/v1/chats/!c1:beeper.local/messages") && r.method == "GET" {
            return ok(json!({"items": [
                {"id": "b1", "senderID": "@p:beeper", "senderName": "Pat", "timestamp": "2026-01-01T00:00:00.123Z", "text": "hi <b>there</b> :smile:", "isUnread": true,
                 "reactions": [{"reactionKey": "👍", "emoji": true}, {"reactionKey": "party", "emoji": false}, {"reactionKey": ""}]},
                {"id": "b2", "senderID": "@me", "senderName": "Me", "timestamp": "2026-01-01T00:01:00Z", "text": "reply", "isSender": true, "linkedMessageID": "b1"},
                {"id": "b3", "text": "", "attachments": [{"fileName": "a.jpg", "mimeType": "image/jpeg", "srcURL": "file:///tmp/a.jpg", "fileSize": 12.0}]},
                {"id": "b4", "text": ""},
                {"text": "missing id"},
                {"id": "b5", "timestamp": 12, "text": 7}
            ]}));
        }
        if r.path.starts_with("/v1/chats/!c1:beeper.local/messages") && r.method == "POST" {
            return ok(json!({"chatID": "!c1:beeper.local", "pendingMessageID": "pm1"}));
        }
        if r.path == "/v1/chats/!c1:beeper.local" {
            return ok(json!({"id": "!c1:beeper.local", "network": network, "title": "Friends"}));
        }
        if r.path.ends_with("/read") {
            return ok(json!({}));
        }
        if r.path == "/v1/assets/upload/base64" {
            return ok(json!({"uploadID": "up1", "fileName": "pic.png"}));
        }
        if r.path == "/v1/accounts" {
            return ok(json!([{"accountID": "a1", "network": "whatsapp"}, {"network": "x"}]));
        }
        status(404, json!({}))
    })
}

#[tokio::test]
async fn beeper_backfill_maps_chats_messages_and_reactions() {
    home();
    let m = mock(beeper_handler("whatsapp")).await;
    let (ctx, store, _rx) = context("beeper");
    let acct = Account { id: "beeper".into(), kind: AccountKind::Matrix, label: "Beeper".into(), self_handle: "beeper".into(), color_hex: "#000".into() };
    let client = beeper::BeeperClient::new(&m.base, "btok");
    let c = beeper::BeeperConnector::with_options(acct, client.clone(), std::time::Duration::ZERO, 50);
    c.run(ctx.clone()).await.unwrap();
    let msgs = messages(&store, "beeper", "!c1:beeper.local");
    let by_id: HashMap<&str, &birdsong_core::Message> = msgs.iter().map(|m| (m.external_id.as_str(), m)).collect();
    assert_eq!(by_id.len(), 3);
    assert_eq!(by_id["b1"].body, "hi there 😄");
    assert!(by_id["b1"].read, "answered by b2, so read");
    assert_eq!(by_id["b1"].reactions, vec!["👍".to_string(), ":party:".to_string()]);
    assert_eq!(by_id["b1"].sent_at, 1_767_225_600_123);
    let (quote, rest) = birdsong_core::text::split_reply(&by_id["b2"].body);
    assert!(quote.unwrap().starts_with("Pat: hi"));
    assert_eq!(rest, "reply");
    assert!(by_id["b2"].outbound);
    assert_eq!(by_id["b3"].attachments[0].size, 12);
    assert_eq!(by_id["b3"].sender_name, "Unknown");
    let conv = store.conversation_by_external("beeper", "!c1:beeper.local").unwrap().unwrap();
    assert_eq!(conv.title, "Whatsapp · Friends");
    assert_eq!(crate::avatars::source("@p:beeper").unwrap().url, "file:///tmp/pat.png");

    assert_eq!(beeper::BeeperClient::new(&m.base, "btok").accounts().await.unwrap().len(), 1);
    let log = m.log.lock().clone();
    assert!(log.iter().all(|r| r.headers.get("authorization").map(String::as_str) == Some("Bearer btok")));

    c.send(&conv, "hello", None).await.unwrap();
    let posted = m.log.lock().iter().filter(|r| r.method == "POST" && r.path.ends_with("/messages")).count();
    assert_eq!(posted, 1);
    c.mark_read(&conv).await.unwrap();
    assert!(m.log.lock().iter().any(|r| r.path == "/v1/chats/!c1:beeper.local/read"));
    assert!(c.threads_replies());
    c.reply(&conv, "on it", by_id["b1"]).await.unwrap();
    let log = m.log.lock().clone();
    let sent = log.iter().rev().find(|r| r.method == "POST" && r.path.ends_with("/messages")).unwrap();
    assert_eq!(sent.json(), json!({"text": "on it", "replyToMessageID": "b1"}));

    c.react(&conv, by_id["b1"], "❤️").await.unwrap();
    let log = m.log.lock().clone();
    let reacted = log.iter().rev().find(|r| r.path.contains("/reactions")).unwrap();
    assert_eq!((reacted.method.as_str(), reacted.path.as_str()), ("POST", "/v1/chats/!c1:beeper.local/messages/b1/reactions"));
    assert_eq!(reacted.json(), json!({"reactionKey": "❤️"}));

    let dir = tempfile::tempdir().unwrap();
    let pic = dir.path().join("pic.png");
    std::fs::write(&pic, b"png-bytes").unwrap();
    c.send_file(&conv, &pic, Some("look")).await.unwrap();
    let log = m.log.lock().clone();
    let upload = log.iter().find(|r| r.path == "/v1/assets/upload/base64").unwrap();
    assert_eq!(upload.json(), json!({"content": "cG5nLWJ5dGVz", "fileName": "pic.png"}));
    let sent = log.iter().rev().find(|r| r.method == "POST" && r.path.ends_with("/messages")).unwrap();
    assert_eq!(sent.json(), json!({"attachment": {"uploadID": "up1"}, "text": "look"}));
}

#[tokio::test]
async fn discord_sends_go_through_after_approval() {
    home();
    let m = mock(beeper_handler("Discord")).await;
    let client = beeper::BeeperClient::new(&m.base, "btok");
    let item = birdsong_core::OutboxItem {
        id: "o1".into(),
        account_id: "beeper".into(),
        conversation_id: "c".into(),
        conversation_external_id: "!c1:beeper.local".into(),
        conversation_title: "Discord · x".into(),
        network: Some("Discord".into()),
        body: "hey".into(),
        status: birdsong_core::OutboxStatus::Approved,
        created_by: "agent".into(),
        created_at: 0,
        approved_at: None,
        sent_at: None,
        error: None,
        envelope: None,
    };
    assert!(dispatch::dispatch(&item, None).await.is_err());
    dispatch::dispatch(&item, Some(&client)).await.unwrap();
    let posted = m.log.lock().iter().filter(|r| r.method == "POST" && r.path.ends_with("/messages")).count();
    assert_eq!(posted, 1);
}

#[test]
fn beeper_helpers() {
    home();
    assert_eq!(beeper::capitalized("whatsapp"), "Whatsapp");
    assert_eq!(beeper::capitalized("LinkedIn messages"), "Linkedin Messages");
    assert_eq!(beeper::parse_time(Some("2026-01-01T00:00:00Z")), Some(1_767_225_600_000));
    assert_eq!(beeper::parse_time(Some("yesterday")), None);
    assert_eq!(beeper::encode_id("!a:b/c?d#e"), "!a:b%2Fc%3Fd%23e");
    assert_eq!(beeper::avatar_url(Some("/x/y z.png")).as_deref(), Some("file:///x/y%20z.png"));
    assert_eq!(beeper::avatar_url(Some("")), None);
    assert!(beeper::BeeperChat::from_json(&json!({"id": ""})).is_none());
    assert!(beeper::BeeperMessage::from_json(&json!([])).is_none());
}

#[test]
fn factory_validates_configs() {
    home();
    let mut cfg: birdsong_core::AccountConfig = serde_json::from_value(json!({
        "id": "matrix-me-example-org", "kind": "matrix", "label": "example.org", "address": ME, "homeserver": "https://matrix.example.org"
    }))
    .unwrap();
    home();
    let c = crate::connector(&cfg).unwrap();
    assert!(crate::as_matrix(c.as_ref()).is_some());
    assert_eq!(c.account().self_handle, ME);
    for bad in [None, Some("not a url"), Some("mailto:x@y"), Some("ftp://x")] {
        cfg.homeserver = bad.map(str::to_string);
        assert!(crate::connector(&cfg).is_err());
    }
    cfg.kind = birdsong_core::ConfigKind::Imap;
    assert!(crate::connector(&cfg).is_err());
}

#[tokio::test]
#[ignore = "needs BIRDSONG_STORE_COPY pointing at a copy of an existing crypto store"]
async fn existing_crypto_store_opens() {
    home();
    let dir = PathBuf::from(std::env::var("BIRDSONG_STORE_COPY").unwrap());
    let user = std::env::var("BIRDSONG_STORE_USER").unwrap();
    let device = crypto::store_device_id(&dir).await.expect("store has an account");
    println!("store device id: {device}");
    let http = Arc::new(transport::Http::new(Url::parse("http://127.0.0.1:9").unwrap(), None));
    let c = crypto::Crypto::open(&user, &device, &dir, http).await.unwrap();
    assert_eq!(c.device_id(), device);
    println!("room keys in store: {:?}", c.room_key_count().await);
    println!("backup enabled: {}", c.backup_enabled().await);
}

#[tokio::test]
async fn edits_and_redactions_require_the_original_sender() {
    home();
    let (ctx, store, _rx) = context("acct-authz");
    let c = connector("acct-authz", "https://matrix.example.org");
    let room = "!authz:example.org";
    let sync = |events: Value| json!({"rooms": {"join": {room: {"timeline": {"events": events}}}}});
    c.process_sync(&ctx, &sync(json!([
        {"type": "m.room.message", "event_id": "$mine", "sender": ME, "origin_server_ts": 1, "content": {"msgtype": "m.text", "body": "my words"}},
        {"type": "m.room.message", "event_id": "$eves", "sender": "@eve:example.org", "origin_server_ts": 2, "content": {"msgtype": "m.text", "body": "eve words"}},
        {"type": "m.reaction", "event_id": "$myreact", "sender": ME, "content": {"m.relates_to": {"rel_type": "m.annotation", "event_id": "$eves", "key": "👍"}}},
        {"type": "m.room.message", "event_id": "$forged", "sender": "@eve:example.org", "origin_server_ts": 3, "content": {"msgtype": "m.text", "body": "* rewritten", "m.new_content": {"msgtype": "m.text", "body": "rewritten"}, "m.relates_to": {"rel_type": "m.replace", "event_id": "$mine"}}},
        {"type": "m.room.redaction", "event_id": "$x1", "sender": "@eve:example.org", "redacts": "$mine", "content": {}},
        {"type": "m.room.redaction", "event_id": "$x2", "sender": "@eve:example.org", "redacts": "$myreact", "content": {}},
        {"type": "m.room.redaction", "event_id": "$x3", "redacts": "$eves", "content": {}}
    ])))
    .await;
    let by_id = |id: &str| messages(&store, "acct-authz", room).into_iter().find(|m| m.external_id == id);
    assert_eq!(by_id("$mine").unwrap().body, "my words");
    assert_eq!(by_id("$eves").unwrap().reactions, vec!["👍".to_string()]);
    assert!(by_id("$eves").is_some());

    c.process_sync(&ctx, &sync(json!([
        {"type": "m.room.message", "event_id": "$edit", "sender": ME, "origin_server_ts": 4, "content": {"msgtype": "m.text", "body": "* fixed", "m.new_content": {"msgtype": "m.text", "body": "fixed"}, "m.relates_to": {"rel_type": "m.replace", "event_id": "$mine"}}},
        {"type": "m.room.redaction", "event_id": "$x4", "sender": ME, "redacts": "$myreact", "content": {}},
        {"type": "m.room.redaction", "event_id": "$x5", "sender": "@eve:example.org", "content": {"redacts": "$eves"}}
    ])))
    .await;
    assert_eq!(by_id("$mine").unwrap().body, "fixed");
    assert!(by_id("$eves").is_none());
    assert!(messages(&store, "acct-authz", room).iter().all(|m| m.reactions.is_empty()));
}

#[tokio::test]
async fn beeper_mxc_attachments_come_through_its_local_api() {
    home();
    let m = mock(Arc::new(|r: &Req| {
        if r.path == "/v1/assets/serve?url=mxc%3A%2F%2Flocal.beeper.com%2Fme_pic" {
            return (200, vec![], b"picture".to_vec());
        }
        (404, vec![], vec![])
    }))
    .await;
    beeper::BeeperClient::new(&m.base, "btok").serve_media();
    let att = birdsong_core::Attachment {
        filename: "pic.png".into(),
        mime_type: "image/png".into(),
        url: Some("mxc://local.beeper.com/me_pic".into()),
        ..Default::default()
    };
    let path = media::fetch_with(&att, Some("matrix-token")).await.unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"picture");
    assert_eq!(media::cached_path(&att), Some(path));
    let log = m.log.lock().clone();
    assert_eq!(log[0].headers.get("authorization").map(String::as_str), Some("Bearer btok"), "Beeper gets its own token");

    // A refused token and a closed Beeper say so, instead of a bare HTTP code.
    let gone = birdsong_core::Attachment { url: Some("mxc://local.beeper.com/other".into()), ..att.clone() };
    let m401 = mock(Arc::new(|_: &Req| (401, vec![], vec![]))).await;
    beeper::BeeperClient::new(&m401.base, "old").serve_media();
    let e = media::fetch(&gone).await.unwrap_err().to_string();
    assert!(e.contains("refused the token"), "{e}");
    assert!(media::fetch(&gone).await.unwrap_err().to_string().contains("refused the token"), "a fresh failure keeps its reason");
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = closed.local_addr().unwrap().port();
    drop(closed);
    beeper::BeeperClient::new(&format!("http://127.0.0.1:{port}"), "btok").serve_media();
    let later = birdsong_core::Attachment { url: Some("mxc://local.beeper.com/third".into()), ..att };
    let e = media::fetch(&later).await.unwrap_err().to_string();
    assert_eq!(e, "Beeper Desktop is not running");
}

#[cfg(target_os = "macos")]
fn quarantine_attr(path: &std::path::Path) -> Option<String> {
    use std::os::unix::ffi::OsStrExt;
    let p = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    let mut buf = [0u8; 256];
    let n = unsafe { libc::getxattr(p.as_ptr(), c"com.apple.quarantine".as_ptr(), buf.as_mut_ptr().cast(), buf.len(), 0, 0) };
    (n >= 0).then(|| String::from_utf8_lossy(&buf[..n as usize]).into_owned())
}

#[tokio::test]
async fn media_cache_is_quarantined_and_failures_expire() {
    home();
    let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let h = hits.clone();
    let m = mock(Arc::new(move |r: &Req| {
        if r.path == "/flaky/report.pdf" {
            return if h.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 { (500, vec![], vec![]) } else { (200, vec![], b"%PDF fake".to_vec()) };
        }
        (404, vec![], vec![])
    }))
    .await;
    let url = format!("{}/flaky/report.pdf", m.base);
    let att = birdsong_core::Attachment { filename: "report.pdf".into(), mime_type: "application/pdf".into(), url: Some(url.clone()), ..Default::default() };
    assert!(media::fetch(&att).await.is_err());
    assert!(media::fetch(&att).await.is_err());
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1, "a fresh failure is not retried immediately");
    let past = std::time::Instant::now().checked_sub(std::time::Duration::from_secs(11)).unwrap();
    media::record_failure(&url, past, "HTTP 500");
    let path = media::fetch(&att).await.unwrap();
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 2);
    assert_eq!(std::fs::read(&path).unwrap(), b"%PDF fake");

    let stamp = std::time::UNIX_EPOCH + std::time::Duration::from_secs(0x6553_f100);
    assert_eq!(media::quarantine_value(stamp), "0081;6553f100;Birdsong;");
    #[cfg(target_os = "macos")]
    {
        let attr = quarantine_attr(&path).expect("quarantine xattr set");
        assert!(attr.starts_with("0081;") && attr.ends_with(";Birdsong;"), "{attr}");
        let dir = tempfile::tempdir().unwrap();
        let avatar = dir.path().join("a.png");
        media::write_atomic(dir.path(), &avatar, b"img").await.unwrap();
        assert!(quarantine_attr(&avatar).is_some());
    }
}

#[tokio::test]
async fn read_receipt_failures_are_reported() {
    home();
    let failing = mock(Arc::new(|_r: &Req| status(500, json!({"error": "down"})))).await;
    let (ctx, store, _rx) = context("acct-receipt");
    let c = connector("acct-receipt", &failing.base);
    c.process_sync(&ctx, &json!({"rooms": {"join": {"!r:example.org": {"timeline": {"events": [
        {"type": "m.room.message", "event_id": "$r1", "sender": "@a:example.org", "content": {"body": "hi"}}
    ]}}}}}))
    .await;
    let conv = store.conversation_by_external("acct-receipt", "!r:example.org").unwrap().unwrap();
    assert!(c.mark_read(&conv).await.is_err());

    let acct = Account { id: "beeper-receipt".into(), kind: AccountKind::Matrix, label: "Beeper".into(), self_handle: "beeper".into(), color_hex: "#000".into() };
    let b = beeper::BeeperConnector::with_options(acct, beeper::BeeperClient::new(&failing.base, "btok"), std::time::Duration::ZERO, 5);
    assert!(b.mark_read(&conv).await.is_err());
}

#[tokio::test]
async fn beeper_poll_reports_outages_and_refetches_failed_chats() {
    use std::sync::atomic::{AtomicBool, Ordering};
    home();
    let chats_down = Arc::new(AtomicBool::new(false));
    let msgs_down = Arc::new(AtomicBool::new(false));
    let second = Arc::new(AtomicBool::new(false));
    let (cd, md, sc) = (chats_down.clone(), msgs_down.clone(), second.clone());
    let m = mock(Arc::new(move |r: &Req| {
        let later = sc.load(Ordering::SeqCst);
        if r.path.starts_with("/v1/chats?") {
            if cd.load(Ordering::SeqCst) {
                return status(503, json!({}));
            }
            let activity = if later { "2026-01-02T00:00:00Z" } else { "2026-01-01T00:00:00Z" };
            return ok(json!({"items": [{"id": "!p:beeper.local", "network": "signal", "title": "Pat", "lastActivity": activity, "unreadCount": 0}]}));
        }
        if r.path.starts_with("/v1/chats/!p:beeper.local/messages") {
            if md.load(Ordering::SeqCst) {
                return status(500, json!({}));
            }
            let mut items = vec![json!({"id": "p1", "senderID": "@p", "senderName": "Pat", "timestamp": "2026-01-01T00:00:00Z", "text": "first"})];
            if later {
                items.push(json!({"id": "p2", "senderID": "@p", "senderName": "Pat", "timestamp": "2026-01-02T00:00:00Z", "text": "second"}));
            }
            return ok(json!({"items": items}));
        }
        status(404, json!({}))
    }))
    .await;
    let (ctx, store, mut rx) = context("beeper-poll");
    let acct = Account { id: "beeper-poll".into(), kind: AccountKind::Matrix, label: "Beeper".into(), self_handle: "beeper".into(), color_hex: "#000".into() };
    let c = Arc::new(beeper::BeeperConnector::with_options(acct, beeper::BeeperClient::new(&m.base, "btok"), std::time::Duration::from_millis(20), 5));
    let runner = c.clone();
    let rctx = ctx.clone();
    let task = tokio::spawn(async move { runner.run(rctx).await });

    let mut states = Vec::new();
    let mut wait_for = async |rx: &mut UnboundedReceiver<EngineEvent>, want: birdsong_core::ConnectorState| {
        for _ in 0..200 {
            while let Ok(ev) = rx.try_recv() {
                if let EngineEvent::Status { state, .. } = ev {
                    states.push(state);
                }
            }
            if states.last() == Some(&want) {
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        false
    };
    assert!(wait_for(&mut rx, birdsong_core::ConnectorState::Live).await);
    chats_down.store(true, Ordering::SeqCst);
    assert!(wait_for(&mut rx, birdsong_core::ConnectorState::Error).await, "outage is reported");
    chats_down.store(false, Ordering::SeqCst);
    assert!(wait_for(&mut rx, birdsong_core::ConnectorState::Live).await, "recovers to live");

    msgs_down.store(true, Ordering::SeqCst);
    second.store(true, Ordering::SeqCst);
    let failed_fetches = || m.log.lock().iter().filter(|r| r.path.contains("/messages")).count();
    let before = failed_fetches();
    for _ in 0..200 {
        if failed_fetches() >= before + 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    msgs_down.store(false, Ordering::SeqCst);
    let mut found = false;
    for _ in 0..200 {
        if store.conversation_by_external("beeper-poll", "!p:beeper.local").ok().flatten().is_some()
            && messages(&store, "beeper-poll", "!p:beeper.local").iter().any(|m| m.external_id == "p2")
        {
            found = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    task.abort();
    assert!(found, "a chat whose fetch failed is fetched again on the next poll");
}

async fn start_crypto(id: &str, handler: Handler, before_run: impl FnOnce(&std::path::Path)) -> (Arc<MatrixConnector>, Context, Arc<Store>, Mock) {
    let m = mock(handler).await;
    let (ctx, store, _rx) = context(id);
    secrets::set(&secrets::key(id, Purpose::MatrixToken), "tok").unwrap();
    let c = Arc::new(connector(id, &m.base));
    let _ = std::fs::remove_dir_all(c.crypto_directory());
    std::fs::create_dir_all(c.crypto_directory()).unwrap();
    std::fs::write(c.crypto_directory().join(keys::DEVICE_ID_FILE), "DEV").unwrap();
    before_run(c.crypto_directory());
    ctx.set_cursor(keys::OLM_RESET, "1");
    let runner = c.clone();
    let rctx = ctx.clone();
    let task = tokio::spawn(async move { runner.run(rctx).await });
    for _ in 0..200 {
        if c.encryption_running() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    task.abort();
    assert!(c.encryption_running());
    (c, ctx, store, m)
}

fn crypto_mock(extra: impl Fn(&Req) -> Option<(u16, Vec<(String, String)>, Vec<u8>)> + Send + Sync + 'static) -> Handler {
    Arc::new(move |r: &Req| {
        if let Some(resp) = extra(r) {
            return resp;
        }
        if r.path.contains("/keys/upload") {
            return ok(json!({"one_time_key_counts": {"signed_curve25519": 50}}));
        }
        if r.path.contains("/sync") {
            return ok(json!({"next_batch": "n"}));
        }
        ok(json!({}))
    })
}

#[tokio::test]
async fn backup_cursors_are_set_only_after_their_step_succeeds() {
    home();
    let seed = matrix_sdk_crypto::store::types::BackupDecryptionKey::new().to_base64();
    let (c, ctx, _store, _m) = start_crypto("acct-cursors", crypto_mock(|_| None), |dir| {
        std::fs::write(dir.join(keys::BACKUP_CREDENTIALS_FILE), json!({"seed": seed, "version": "1"}).to_string()).unwrap();
    })
    .await;
    for _ in 0..200 {
        if ctx.cursor(keys::BACKUP_BODY_FIX).is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert_eq!(ctx.cursor(keys::BACKUP_BODY_FIX).as_deref(), Some("1"));
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert_eq!(ctx.cursor(keys::SELF_SIGNED), None, "self-signing without cross-signing keys fails and stays pending");
    drop(c);
    secrets::delete(&secrets::key("acct-cursors", Purpose::MatrixToken));
}

#[tokio::test]
async fn encrypted_sends_cover_every_joined_member() {
    home();
    let room = "!full:example.org";
    let handler = crypto_mock(|r| {
        r.path.contains("/joined_members").then(|| {
            ok(json!({"joined": {ME: {}, "@ann:example.org": {"display_name": "Ann"}, "@carl:example.org": {"display_name": "Carl"}}}))
        })
    });
    let (c, ctx, store, m) = start_crypto("acct-members", handler, |_| {}).await;
    c.process_sync(&ctx, &json!({"rooms": {"join": {room: {
        "state": {"events": [
            {"type": "m.room.encryption", "state_key": "", "content": {"algorithm": "m.megolm.v1.aes-sha2"}},
            {"type": "m.room.member", "state_key": "@ann:example.org", "content": {"membership": "join"}},
            {"type": "m.room.member", "state_key": ME, "content": {"membership": "join"}}
        ]},
        "timeline": {"events": [{"type": "m.room.message", "event_id": "$h", "sender": "@ann:example.org", "content": {"body": "hi"}}]}
    }}}}))
    .await;
    let conv = store.conversation_by_external("acct-members", room).unwrap().unwrap();
    c.send(&conv, "for everyone", None).await.unwrap();
    let joined_fetches = || m.log.lock().iter().filter(|r| r.path.contains("/joined_members")).count();
    assert_eq!(joined_fetches(), 1);
    let log = m.log.lock().clone();
    assert!(
        log.iter().any(|r| r.path.contains("/keys/query") && r.json()["device_keys"].get("@carl:example.org").is_some()),
        "members missing from the lazy-loaded state are tracked for the room key"
    );
    let put = log.iter().rev().find(|r| r.method == "PUT" && r.path.contains("/send/m.room.encrypted/")).expect("encrypted send");
    assert!(!String::from_utf8_lossy(&put.body).contains("for everyone"));

    c.send(&conv, "again", None).await.unwrap();
    assert_eq!(joined_fetches(), 1, "member list is cached");
    c.process_sync(&ctx, &json!({"rooms": {"join": {room: {"timeline": {"events": [
        {"type": "m.room.member", "state_key": "@dee:example.org", "event_id": "$j", "sender": "@dee:example.org", "content": {"membership": "join"}}
    ]}}}}}))
    .await;
    c.send(&conv, "welcome", None).await.unwrap();
    assert_eq!(joined_fetches(), 2, "membership changes invalidate the cache");
    secrets::delete(&secrets::key("acct-members", Purpose::MatrixToken));
}

#[tokio::test]
#[ignore]
async fn live_beeper_events_arrive() {
    let client = beeper::BeeperClient::from_keychain().unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let task = tokio::spawn(async move { client.events(&tx).await });
    let first = tokio::time::timeout(std::time::Duration::from_secs(10), rx.recv()).await.unwrap();
    assert_eq!(first, Some(beeper::Feed::Up));
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(25);
    let mut n = 0;
    while let Ok(Some(ev)) = tokio::time::timeout_at(deadline, rx.recv()).await {
        n += 1;
        eprintln!("{:?}", matches!(ev, beeper::Feed::Chat(_)));
    }
    eprintln!("events: {n}");
    task.abort();
}

#[test]
fn beeper_feed_events_are_parsed() {
    assert_eq!(beeper::feed_event(r#"{"type":"ready","version":1,"chatIDs":[]}"#), Some(beeper::Feed::Up));
    assert_eq!(
        beeper::feed_event(r#"{"type":"message.upserted","seq":1,"ts":"x","chatID":"!c:beeper.local","ids":["m"]}"#),
        Some(beeper::Feed::Messages("!c:beeper.local".into(), vec!["m".into()]))
    );
    assert_eq!(
        beeper::feed_event(r#"{"type":"message.upserted","chatID":"!c:beeper.local"}"#),
        Some(beeper::Feed::Messages("!c:beeper.local".into(), vec![]))
    );
    assert_eq!(
        beeper::feed_event(r#"{"type":"chat.upserted","chatID":"!c:beeper.local"}"#),
        Some(beeper::Feed::Chat("!c:beeper.local".into()))
    );
    assert_eq!(beeper::feed_event(r#"{"type":"subscriptions.updated","chatIDs":["*"]}"#), None);
    assert_eq!(beeper::feed_event("nope"), None);
}

async fn run_until(c: &Arc<MatrixConnector>, ctx: &Context, mut done: impl FnMut() -> bool) {
    let runner = c.clone();
    let rctx = ctx.clone();
    let task = tokio::spawn(async move { runner.run(rctx).await });
    for _ in 0..200 {
        if done() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    task.abort();
}

fn prepared(id: &str, base: &str) -> (Arc<MatrixConnector>, Context, Arc<Store>) {
    let (ctx, store, _rx) = context(id);
    secrets::set(&secrets::key(id, Purpose::MatrixToken), "tok").unwrap();
    let c = Arc::new(connector(id, base));
    let _ = std::fs::remove_dir_all(c.crypto_directory());
    std::fs::create_dir_all(c.crypto_directory()).unwrap();
    std::fs::write(c.crypto_directory().join(keys::DEVICE_ID_FILE), "DEV").unwrap();
    ctx.set_cursor(keys::OLM_RESET, "1");
    (c, ctx, store)
}

fn text_event(id: &str, ts: u64) -> Value {
    json!({"type": "m.room.message", "event_id": id, "sender": "@ann:example.org", "origin_server_ts": ts, "content": {"msgtype": "m.text", "body": id}})
}

#[tokio::test]
async fn limited_timelines_are_back_paginated_until_the_gap_closes() {
    home();
    let room = "!gap:example.org";
    let m = mock(crypto_mock(move |r: &Req| {
        if r.path.contains("/sync") && r.path.contains("since=s0") {
            return Some(ok(json!({"next_batch": "s1", "rooms": {"join": {room: {"timeline": {"limited": true, "prev_batch": "p1", "events": [text_event("$new", 50)]}}}}})));
        }
        if r.path.contains("/sync") && r.path.contains("since=s1") {
            return Some(ok(json!({"next_batch": "s1"})));
        }
        if r.path.contains("/messages") && r.path.contains("from=p1") {
            return Some(ok(json!({"chunk": [text_event("$g3", 40), text_event("$g2", 30)], "end": "p2"})));
        }
        if r.path.contains("/messages") && r.path.contains("from=p2") {
            return Some(ok(json!({"chunk": [text_event("$g1", 20), text_event("$old", 10)], "end": "p3"})));
        }
        None
    }))
    .await;
    let (c, ctx, store) = prepared("acct-gap", &m.base);
    c.process_sync(&ctx, &json!({"rooms": {"join": {room: {"timeline": {"events": [text_event("$old", 10)]}}}}})).await;
    ctx.set_cursor(keys::SINCE, "s0");
    run_until(&c, &ctx, || ctx.cursor("since").as_deref() == Some("s1")).await;
    let mut ids: Vec<String> = messages(&store, "acct-gap", room).into_iter().map(|m| m.external_id).collect();
    ids.sort();
    assert_eq!(ids, ["$g1", "$g2", "$g3", "$new", "$old"]);
    assert_eq!(ctx.cursor("since").as_deref(), Some("s1"));
    let log = m.log.lock().clone();
    let incremental = log.iter().find(|r| r.path.contains("since=s0")).unwrap();
    assert!(incremental.path.contains("filter="), "incremental syncs carry the lazy-load filter");
    let pages = log.iter().filter(|r| r.path.contains("/messages")).count();
    assert!(pages >= 2, "paged back until the stored event was reached");
    secrets::delete(&secrets::key("acct-gap", Purpose::MatrixToken));
}

#[tokio::test]
async fn failed_gap_fill_keeps_the_since_token() {
    home();
    let room = "!gapfail:example.org";
    let m = mock(crypto_mock(move |r: &Req| {
        if r.path.contains("/sync") && r.path.contains("since=s0") {
            return Some(ok(json!({"next_batch": "s1", "rooms": {"join": {room: {"timeline": {"limited": true, "prev_batch": "p1", "events": [text_event("$new", 50)]}}}}})));
        }
        if r.path.contains("/messages") {
            return Some(status(500, json!({"errcode": "M_UNKNOWN"})));
        }
        None
    }))
    .await;
    let (c, ctx, _store) = prepared("acct-gapfail", &m.base);
    ctx.set_cursor(keys::SINCE, "s0");
    run_until(&c, &ctx, || m.log.lock().iter().any(|r| r.path.contains("/messages"))).await;
    assert_eq!(ctx.cursor("since").as_deref(), Some("s0"), "an unfilled gap must not be skipped");
    secrets::delete(&secrets::key("acct-gapfail", Purpose::MatrixToken));
}

fn session_db(path: &std::path::Path, with_table: bool) {
    let db = rusqlite::Connection::open(path).unwrap();
    if with_table {
        db.execute_batch("CREATE TABLE session (id INTEGER); INSERT INTO session VALUES (1), (2);").unwrap();
    } else {
        db.execute_batch("CREATE TABLE other (id INTEGER);").unwrap();
    }
}

fn session_count(path: &std::path::Path) -> i64 {
    rusqlite::Connection::open(path).unwrap().query_row("SELECT COUNT(*) FROM session", [], |r| r.get(0)).unwrap()
}

#[tokio::test]
async fn olm_reset_runs_once_per_crypto_store_even_after_readding_the_account() {
    home();
    let (c, ctx, _store) = prepared("acct-olm", "http://127.0.0.1:9");
    let db = c.crypto_directory().join(crypto::STORE_FILE);
    let marker = c.crypto_directory().join(keys::OLM_RESET_MARKER);
    std::fs::remove_file(c.crypto_directory().join(keys::DEVICE_ID_FILE)).unwrap();
    let (fresh_ctx, _s, _rx) = context("acct-olm");

    session_db(&db, true);
    c.reset_olm_sessions_once(&fresh_ctx).await;
    assert_eq!(session_count(&db), 0, "the first run clears the stale sessions");
    assert!(marker.is_file());
    assert_eq!(fresh_ctx.cursor(keys::OLM_RESET).as_deref(), Some("1"));

    // Account removed and re-added: sync_state is empty, the crypto dir is not.
    rusqlite::Connection::open(&db).unwrap().execute("INSERT INTO session VALUES (7)", []).unwrap();
    let (readded_ctx, _s2, _rx2) = context("acct-olm");
    assert!(readded_ctx.cursor(keys::OLM_RESET).is_none());
    c.reset_olm_sessions_once(&readded_ctx).await;
    assert_eq!(session_count(&db), 1, "healthy sessions survive a re-add");
    let _ = ctx;
}

#[tokio::test]
async fn olm_reset_tolerates_schema_changes_and_respects_the_legacy_cursor() {
    home();
    let (c, ctx, _store) = prepared("acct-olm2", "http://127.0.0.1:9");
    let db = c.crypto_directory().join(crypto::STORE_FILE);
    let marker = c.crypto_directory().join(keys::OLM_RESET_MARKER);
    let (blank, _s, _rx) = context("acct-olm2");
    session_db(&db, false);
    c.reset_olm_sessions_once(&blank).await;
    assert!(marker.is_file(), "a schema mismatch is logged and not retried");

    // Stores that already ran the old cursor-gated reset only get the marker.
    std::fs::remove_file(&marker).unwrap();
    session_db(&db, true);
    c.reset_olm_sessions_once(&ctx).await;
    assert!(marker.is_file());
    assert_eq!(session_count(&db), 2);
}

#[tokio::test]
async fn new_crypto_stores_are_encrypted_and_legacy_stores_keep_opening() {
    home();
    let http = Arc::new(transport::Http::new(Url::parse("http://127.0.0.1:9").unwrap(), None));

    let fresh = home().join("crypto-tests").join("enc-fresh");
    let _ = std::fs::remove_dir_all(&fresh);
    let c = crypto::Crypto::open(ME, "ENCDEV", &fresh, http.clone()).await.unwrap();
    drop(c);
    assert!(fresh.join(crypto::ENCRYPTED_MARKER).is_file());
    assert!(crypto::keychain::get(&fresh.to_string_lossy()).is_some());
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(&fresh).unwrap().permissions().mode() & 0o777, 0o700);
    assert_eq!(crypto::store_device_id(&fresh).await.as_deref(), Some("ENCDEV"), "reopens with the saved passphrase");
    let c = crypto::Crypto::open(ME, "ENCDEV", &fresh, http.clone()).await.unwrap();
    assert_eq!(c.device_id(), "ENCDEV");
    drop(c);

    // Losing the passphrase must fail loudly, never fall back to opening plaintext.
    crypto::keychain::FAKE.lock().remove(&fresh.to_string_lossy().into_owned());
    assert!(crypto::Crypto::open(ME, "ENCDEV", &fresh, http.clone()).await.is_err());

    let legacy = home().join("crypto-tests").join("enc-legacy");
    let _ = std::fs::remove_dir_all(&legacy);
    std::fs::create_dir_all(&legacy).unwrap();
    {
        use matrix_sdk_crypto::OlmMachineBuilder;
        let store = matrix_sdk_sqlite::SqliteCryptoStore::open(&legacy, None).await.unwrap();
        let user = ruma_user(ME);
        OlmMachineBuilder::new(&user, "OLDDEV".into()).with_crypto_store(store).build().await.unwrap();
    }
    let c = crypto::Crypto::open(ME, "OLDDEV", &legacy, http).await.unwrap();
    assert_eq!(c.device_id(), "OLDDEV");
    assert!(!legacy.join(crypto::ENCRYPTED_MARKER).exists(), "existing plaintext stores are not converted");
    assert!(crypto::keychain::get(&legacy.to_string_lossy()).is_none());
}

#[test]
fn crypto_passphrase_is_found_after_the_data_folder_is_renamed() {
    let tmp = tempfile::tempdir().unwrap();
    let old = tmp.path().join("Omnibox/crypto/acct");
    let new = tmp.path().join("Birdsong/crypto/acct");
    std::fs::create_dir_all(&new).unwrap();
    std::fs::write(new.join(crypto::ENCRYPTED_MARKER), b"1").unwrap();
    let (old_key, new_key) = (old.to_string_lossy().into_owned(), new.to_string_lossy().into_owned());

    // Saved under the old path only, as every existing install has it.
    crypto::keychain::FAKE.lock().insert(old_key.clone(), "pass-1".into());
    assert_eq!(crypto::store_passphrase(&new).unwrap().as_deref(), Some("pass-1"));
    assert_eq!(crypto::keychain::get(&new_key).as_deref(), Some("pass-1"), "copied under the new path");
    assert_eq!(crypto::keychain::get(&old_key).as_deref(), Some("pass-1"), "old item left for older builds");

    // Once copied, the new path wins even if the old item changes or goes away.
    crypto::keychain::FAKE.lock().remove(&old_key);
    assert_eq!(crypto::store_passphrase(&new).unwrap().as_deref(), Some("pass-1"));

    // Missing everywhere is still a hard error, never a plaintext store.
    crypto::keychain::FAKE.lock().remove(&new_key);
    assert!(crypto::store_passphrase(&new).is_err());
}

fn ruma_user(id: &str) -> ruma::OwnedUserId {
    ruma::UserId::parse(id).unwrap()
}

#[test]
fn crypto_log_is_capped_rotated_and_private() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let logs = dir.path().join("support");
    let path = logs.join("crypto.log");
    for i in 0..40 {
        crate::cryptolog::write_capped(&path, 200, &format!("line number {i} with some padding"));
    }
    let rotated = logs.join("crypto.log.1");
    assert!(rotated.is_file());
    assert!(std::fs::metadata(&path).unwrap().len() < 400, "live log stays near the cap");
    for f in [&path, &rotated] {
        assert_eq!(std::fs::metadata(f).unwrap().permissions().mode() & 0o777, 0o600);
    }
    assert_eq!(std::fs::metadata(&logs).unwrap().permissions().mode() & 0o777, 0o700);
    assert!(!logs.join("crypto.log.2").exists());
}

#[test]
fn crypto_log_kept_open_still_rotates_and_survives_deletion() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("logs").join("crypto.log");
    let mut log = crate::cryptolog::kept_open(&path);
    for i in 0..40 {
        log(200, &format!("line number {i} with some padding"));
    }
    assert!(path.with_file_name("crypto.log.1").is_file());
    assert!(std::fs::metadata(&path).unwrap().len() < 400);
    assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    std::fs::remove_file(&path).unwrap();
    for i in 0..64 {
        log(1 << 20, &format!("after delete {i}"));
    }
    assert!(std::fs::read_to_string(&path).unwrap().contains("after delete"));
}

#[tokio::test]
async fn backup_credentials_file_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(keys::BACKUP_CREDENTIALS_FILE);
    std::fs::write(&file, br#"{"seed":"s","version":"1"}"#).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(matrix::load_backup_credentials_file(dir.path()).is_some());
    assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
}

#[tokio::test]
async fn beeper_backfill_skips_a_failing_chat() {
    home();
    let m = mock(Arc::new(|r: &Req| {
        if r.path.starts_with("/v1/chats?") {
            return ok(json!({"items": [
                {"id": "!bad:beeper.local", "network": "signal", "title": "Bad", "lastActivity": "2026-01-01T00:00:00Z"},
                {"id": "!good:beeper.local", "network": "signal", "title": "Good", "lastActivity": "2026-01-01T00:00:00Z"}
            ]}));
        }
        if r.path.starts_with("/v1/chats/!bad:beeper.local/messages") {
            return status(500, json!({}));
        }
        if r.path.starts_with("/v1/chats/!good:beeper.local/messages") {
            return ok(json!({"items": [{"id": "g1", "senderID": "@g", "senderName": "Gus", "timestamp": "2026-01-01T00:00:00Z", "text": "hello"}]}));
        }
        status(404, json!({}))
    }))
    .await;
    let (ctx, store, _rx) = context("beeper-skip");
    let acct = Account { id: "beeper-skip".into(), kind: AccountKind::Matrix, label: "Beeper".into(), self_handle: "beeper".into(), color_hex: "#000".into() };
    let c = beeper::BeeperConnector::with_options(acct, beeper::BeeperClient::new(&m.base, "btok"), std::time::Duration::ZERO, 5);
    c.run(ctx).await.unwrap();
    assert_eq!(messages(&store, "beeper-skip", "!good:beeper.local").len(), 1);
}

#[tokio::test]
async fn beeper_poll_pages_forward_from_the_saved_cursor() {
    home();
    let polls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let m = mock(Arc::new(move |r: &Req| {
        if r.path.starts_with("/v1/chats?") {
            let n = polls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            return ok(json!({"items": [{"id": "!q:beeper.local", "network": "signal", "title": "Quinn", "lastActivity": format!("2026-01-01T00:00:{:02}Z", n % 60), "unreadCount": 1}]}));
        }
        if r.path.starts_with("/v1/chats/!q:beeper.local/messages") {
            let msg = |id: &str, ts: &str| json!({"id": id, "senderID": "@q", "senderName": "Quinn", "timestamp": ts, "text": id});
            if r.path.contains("cursor=c1") {
                return ok(json!({"items": [msg("q2", "2026-01-01T00:02:00Z")], "newestCursor": "c2", "hasMore": true}));
            }
            if r.path.contains("cursor=c2") {
                return ok(json!({"items": [msg("q3", "2026-01-01T00:03:00Z")], "newestCursor": "c3", "hasMore": false}));
            }
            return ok(json!({"items": [msg("q1", "2026-01-01T00:01:00Z")], "newestCursor": "c1"}));
        }
        status(404, json!({}))
    }))
    .await;
    let (ctx, store, _rx) = context("beeper-cursor");
    let acct = Account { id: "beeper-cursor".into(), kind: AccountKind::Matrix, label: "Beeper".into(), self_handle: "beeper".into(), color_hex: "#000".into() };
    let c = Arc::new(beeper::BeeperConnector::with_options(acct, beeper::BeeperClient::new(&m.base, "btok"), std::time::Duration::from_millis(20), 5));
    let runner = c.clone();
    let rctx = ctx.clone();
    let task = tokio::spawn(async move { runner.run(rctx).await });
    for _ in 0..200 {
        if ctx.cursor("beeper.cursor.!q:beeper.local").as_deref() == Some("c3") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    task.abort();
    let mut ids: Vec<String> = messages(&store, "beeper-cursor", "!q:beeper.local").into_iter().map(|m| m.external_id).collect();
    ids.sort();
    assert_eq!(ids, ["q1", "q2", "q3"], "every page since the cursor is stored");
    assert!(m.log.lock().iter().any(|r| r.path.contains("direction=after")));
}

#[tokio::test]
async fn undecryptable_attachments_are_not_cached_as_files() {
    home();
    let m = mock(Arc::new(|r: &Req| if r.path == "/enc/blob" { (200, vec![], b"ciphertext-bytes".to_vec()) } else { (404, vec![], vec![]) })).await;
    let att = birdsong_core::Attachment {
        filename: "x.bin".into(),
        mime_type: "application/octet-stream".into(),
        size: 0,
        url: Some(format!("{}/enc/blob", m.base)),
        key: Some(ssss::encode_base64(&[1u8; 7])),
        iv: Some(ssss::encode_base64(&[0u8; 16])),
    };
    assert!(media::fetch(&att).await.is_err());
    assert!(media::cached_path(&att).is_none(), "ciphertext must not be stored as the attachment");
}

#[tokio::test]
async fn reactions_after_a_restart_build_on_the_stored_ones() {
    home();
    let m = mock(Arc::new(|_r: &Req| ok(json!({})))).await;
    let (ctx, store, _rx) = context("acct-seed");
    let room = "!seed:example.org";
    let react = |id: &str, key: &str| json!({"type": "m.reaction", "event_id": id, "sender": "@ann:example.org", "content": {"m.relates_to": {"rel_type": "m.annotation", "event_id": "$t", "key": key}}});
    let first = connector("acct-seed", &m.base);
    first
        .process_sync(&ctx, &json!({"rooms": {"join": {room: {"timeline": {"events": [
            {"type": "m.room.message", "event_id": "$t", "sender": "@ann:example.org", "origin_server_ts": 1, "content": {"body": "hi"}},
            react("$r1", "👍")
        ]}}}}}))
        .await;
    assert_eq!(messages(&store, "acct-seed", room)[0].reactions, ["👍"]);
    let second = connector("acct-seed", &m.base);
    second.process_sync(&ctx, &json!({"rooms": {"join": {room: {"timeline": {"events": [react("$r2", "❤️")]}}}}})).await;
    assert_eq!(messages(&store, "acct-seed", room)[0].reactions, ["👍", "❤️"]);
}

#[tokio::test]
async fn room_name_lookups_back_off_across_restarts() {
    home();
    let m = mock(Arc::new(|r: &Req| {
        if r.path.contains("/state/m.room.name") {
            return ok(json!({"name": "Tom and Jerry"}));
        }
        if r.path.contains("/joined_members") {
            return ok(json!({"joined": {}}));
        }
        status(404, json!({}))
    }))
    .await;
    let (ctx, _store, _rx) = context("acct-backoff");
    let room = "!tj:example.org";
    let first = connector("acct-backoff", &m.base);
    first
        .process_sync(&ctx, &json!({"rooms": {"join": {room: {
            "state": {"events": [{"type": "m.room.name", "state_key": "", "content": {"name": "Tom and Jerry"}}]},
            "timeline": {"events": [{"type": "m.room.message", "event_id": "$x", "sender": "@tom:example.org", "content": {"body": "hi"}}]}
        }}}}))
        .await;
    let lookups = || m.log.lock().iter().filter(|r| r.path.contains("/state/m.room.name")).count();
    first.resolve_room_names_for_tests(&ctx).await;
    assert_eq!(lookups(), 1);
    first.resolve_room_names_for_tests(&ctx).await;
    assert_eq!(lookups(), 1, "backed off");
    let restarted = connector("acct-backoff", &m.base);
    restarted.resolve_room_names_for_tests(&ctx).await;
    assert_eq!(lookups(), 1, "backoff survives a restart");
    let saved: HashMap<String, (u32, i64)> = serde_json::from_str(&ctx.cursor(keys::ROOM_NAME_BACKOFF).unwrap()).unwrap();
    assert_eq!(saved[room].0, 1);
    ctx.set_cursor(keys::ROOM_NAME_BACKOFF, &json!({room: [1, 0]}).to_string());
    let later = connector("acct-backoff", &m.base);
    later.resolve_room_names_for_tests(&ctx).await;
    assert_eq!(lookups(), 2);
    let saved: HashMap<String, (u32, i64)> = serde_json::from_str(&ctx.cursor(keys::ROOM_NAME_BACKOFF).unwrap()).unwrap();
    let wait = saved[room].1 - birdsong_core::now_millis();
    assert_eq!(saved[room].0, 2);
    assert!(wait > 19 * 60 * 1000 && wait <= 20 * 60 * 1000, "{wait}");
}

#[test]
fn pending_events_are_retried_only_for_sessions_whose_keys_arrived() {
    let keys: std::collections::HashSet<crypto::RoomKey> =
        [crypto::RoomKey { room_id: "!a:x".into(), session_id: "S1".into() }].into_iter().collect();
    let event = |session: &str| json!({"content": {"session_id": session}}).to_string();
    assert!(matrix::unlocked_by(&keys, "!a:x", &event("S1")));
    assert!(!matrix::unlocked_by(&keys, "!a:x", &event("S2")));
    assert!(!matrix::unlocked_by(&keys, "!b:x", &event("S1")));
    assert!(matrix::unlocked_by(&keys, "!a:x", "not json"), "unreadable rows are picked up so they get cleared");
}

#[tokio::test]
async fn to_device_batches_without_room_keys_do_not_retry_locked_messages() {
    use std::sync::atomic::{AtomicBool, Ordering};
    home();
    let chatter = Arc::new(AtomicBool::new(false));
    let on = chatter.clone();
    let handler = crypto_mock(move |r| {
        (r.path.contains("/sync") && on.load(Ordering::SeqCst)).then(|| {
            ok(json!({"next_batch": "n2", "to_device": {"events": [{"type": "m.dummy", "sender": "@ann:example.org", "content": {}}]}}))
        })
    });
    let (c, ctx, store, _m) = start_crypto("acct-retry", handler, |_| {}).await;
    let room = "!locked2:example.org";
    let (_sid, _export, event) = megolm_fixture(room);
    c.process_sync(&ctx, &json!({"rooms": {"join": {room: {"timeline": {"events": [event]}}}}})).await;
    assert_eq!(store.pending_decryption_count("acct-retry").unwrap(), 1);
    chatter.store(true, Ordering::SeqCst);
    let before = c.retry_passes();
    for _ in 0..4 {
        c.sync_for_tests(&ctx).await.unwrap();
    }
    assert_eq!(c.retry_passes(), before + 1, "one sweep, not one per to-device batch");
    secrets::delete(&secrets::key("acct-retry", Purpose::MatrixToken));
}

type SimMessage = (String, String, Vec<String>);

#[derive(Default)]
struct SimChat {
    id: String,
    unread: i64,
    listed: Vec<String>,
    members: Vec<String>,
    messages: Vec<SimMessage>,
    links: HashMap<String, String>,
}

#[derive(Default)]
struct BeeperSim {
    chats: Vec<SimChat>,
}

fn sim_ts(i: usize) -> String {
    format!("2026-01-01T{:02}:{:02}:{:02}Z", i / 3600, (i / 60) % 60, i % 60)
}

impl BeeperSim {
    fn new(chats: usize, per_chat: usize) -> Arc<Mutex<Self>> {
        let mut sim = Self::default();
        for c in 0..chats {
            let mut chat = SimChat { id: format!("!b{c}:beeper.local"), listed: vec![format!("@s{c}")], ..Default::default() };
            chat.members = chat.listed.clone();
            for _ in 0..per_chat {
                let sender = format!("@s{c}");
                chat.messages.push((String::new(), sender, vec![]));
            }
            sim.chats.push(chat);
        }
        for chat in &mut sim.chats {
            for (i, m) in chat.messages.iter_mut().enumerate() {
                m.0 = format!("{}-m{i}", chat.id);
            }
        }
        Arc::new(Mutex::new(sim))
    }

    fn add(&mut self, chat: usize, sender: &str) -> String {
        let c = &mut self.chats[chat];
        let id = format!("{}-m{}", c.id, c.messages.len());
        c.messages.push((id.clone(), sender.to_string(), vec![]));
        c.unread += 1;
        id
    }

    fn chat_json(c: &SimChat, full: bool) -> Value {
        let people = if full { &c.members } else { &c.listed };
        json!({"id": c.id, "network": "signal", "title": format!("Chat {}", c.id), "type": "group",
               "lastActivity": sim_ts(c.messages.len()), "unreadCount": c.unread,
               "participants": {"items": people.iter().map(|p| json!({"id": p, "fullName": p})).collect::<Vec<_>>()}})
    }

    fn message_json(c: &SimChat, i: usize, m: &SimMessage) -> Value {
        json!({"id": m.0, "senderID": m.1, "senderName": m.1, "timestamp": sim_ts(i), "text": format!("body {i}"),
               "linkedMessageID": c.links.get(&m.0),
               "reactions": m.2.iter().map(|r| json!({"reactionKey": r, "emoji": true})).collect::<Vec<_>>()})
    }

    fn handler(sim: Arc<Mutex<Self>>) -> Handler {
        Arc::new(move |r: &Req| {
            let s = sim.lock();
            let (path, query) = r.path.split_once('?').unwrap_or((&r.path, ""));
            if path == "/v1/chats" {
                return ok(json!({"items": s.chats.iter().map(|c| Self::chat_json(c, false)).collect::<Vec<_>>(), "hasMore": false}));
            }
            let Some(rest) = path.strip_prefix("/v1/chats/") else { return status(404, json!({})) };
            let (chat_id, tail) = rest.split_once('/').unwrap_or((rest, ""));
            let Some(c) = s.chats.iter().find(|c| c.id == chat_id) else { return status(404, json!({})) };
            if tail.is_empty() {
                return ok(Self::chat_json(c, query.contains("maxParticipantCount")));
            }
            let after = query.split('&').find_map(|kv| kv.strip_prefix("cursor=c")).and_then(|n| n.parse::<usize>().ok());
            let all: Vec<(usize, &SimMessage)> = c.messages.iter().enumerate().collect();
            let (items, more) = match after {
                Some(k) => (all.into_iter().filter(|(i, _)| *i > k).collect::<Vec<_>>(), false),
                None => {
                    let start = all.len().saturating_sub(20);
                    (all[start..].to_vec(), start > 0)
                }
            };
            let newest = c.messages.len().saturating_sub(1);
            ok(json!({"items": items.iter().rev().map(|(i, m)| Self::message_json(c, *i, m)).collect::<Vec<_>>(),
                      "newestCursor": format!("c{newest}"), "hasMore": more}))
        })
    }
}

fn beeper_account(id: &str) -> Account {
    Account { id: id.into(), kind: AccountKind::Matrix, label: "Beeper".into(), self_handle: "beeper".into(), color_hex: "#000".into() }
}

fn message_event(chat: &str, ids: &[&str]) -> beeper::Feed {
    beeper::feed_event(&json!({"type": "message.upserted", "chatID": chat, "ids": ids}).to_string()).unwrap()
}

#[derive(Debug, Default, PartialEq, Eq)]
struct BeeperCalls {
    list: usize,
    chat: usize,
    members: usize,
    latest: usize,
    after: usize,
}

fn beeper_calls(log: &[Req]) -> BeeperCalls {
    let mut n = BeeperCalls::default();
    for r in log {
        let (path, query) = r.path.split_once('?').unwrap_or((&r.path, ""));
        if path == "/v1/chats" {
            n.list += 1;
        } else if path.ends_with("/messages") && query.contains("direction=after") {
            n.after += 1;
        } else if path.ends_with("/messages") {
            n.latest += 1;
        } else if query.contains("maxParticipantCount") {
            n.members += 1;
        } else {
            n.chat += 1;
        }
    }
    n
}

async fn beeper_sim_connector(id: &str, sim: &Arc<Mutex<BeeperSim>>) -> (beeper::BeeperConnector, Context, Arc<Store>, Mock) {
    home();
    let m = mock(BeeperSim::handler(sim.clone())).await;
    let (ctx, store, _rx) = context(id);
    let c = beeper::BeeperConnector::with_options(beeper_account(id), beeper::BeeperClient::new(&m.base, "btok"), std::time::Duration::ZERO, 50);
    c.run(ctx.clone()).await.unwrap();
    (c, ctx, store, m)
}

fn since(m: &Mock, from: usize) -> BeeperCalls {
    beeper_calls(&m.log.lock()[from..])
}

#[tokio::test]
async fn beeper_new_message_events_read_only_what_is_new() {
    let sim = BeeperSim::new(3, 5);
    let (c, ctx, store, m) = beeper_sim_connector("beeper-ev", &sim).await;
    let mark = m.log.lock().len();
    let id = sim.lock().add(1, "@s1");
    c.apply_events(&ctx, vec![message_event("!b1:beeper.local", &[&id])]).await;
    assert_eq!(since(&m, mark), BeeperCalls { after: 1, ..Default::default() });
    assert!(messages(&store, "beeper-ev", "!b1:beeper.local").iter().any(|x| x.external_id == id));

    let mark = m.log.lock().len();
    let ids: Vec<String> = (0..4).map(|_| sim.lock().add(2, "@s2")).collect();
    let events = ids.iter().map(|i| message_event("!b2:beeper.local", &[i])).collect();
    c.apply_events(&ctx, events).await;
    assert_eq!(since(&m, mark), BeeperCalls { after: 1, ..Default::default() }, "a burst in one chat is one read");
    assert_eq!(messages(&store, "beeper-ev", "!b2:beeper.local").len(), 9);
}

#[tokio::test]
async fn beeper_reactions_on_older_messages_still_arrive() {
    let sim = BeeperSim::new(1, 5);
    let (c, ctx, store, m) = beeper_sim_connector("beeper-react", &sim).await;
    let target = sim.lock().chats[0].messages[2].0.clone();
    sim.lock().chats[0].messages[2].2.push("🎉".into());
    let mark = m.log.lock().len();
    c.apply_events(&ctx, vec![message_event("!b0:beeper.local", &[&target])]).await;
    assert_eq!(since(&m, mark), BeeperCalls { after: 1, latest: 1, ..Default::default() });
    let got = messages(&store, "beeper-react", "!b0:beeper.local").into_iter().find(|x| x.external_id == target).unwrap();
    assert_eq!(got.reactions, ["🎉"]);
}

#[tokio::test]
async fn beeper_poll_skips_unchanged_chats_even_when_unread() {
    let sim = BeeperSim::new(4, 3);
    sim.lock().add(0, "@s0");
    let (c, ctx, _store, m) = beeper_sim_connector("beeper-quiet", &sim).await;
    let mark = m.log.lock().len();
    c.poll(&ctx).await;
    assert_eq!(since(&m, mark), BeeperCalls { list: 1, ..Default::default() });
    sim.lock().add(3, "@s3");
    let mark = m.log.lock().len();
    c.poll(&ctx).await;
    assert_eq!(since(&m, mark), BeeperCalls { list: 1, after: 1, ..Default::default() });
}

#[tokio::test]
async fn beeper_unlisted_senders_fetch_members_once() {
    let sim = BeeperSim::new(1, 2);
    sim.lock().chats[0].members.push("@late".into());
    let (c, ctx, _store, m) = beeper_sim_connector("beeper-people", &sim).await;
    let mark = m.log.lock().len();
    for _ in 0..3 {
        let id = sim.lock().add(0, "@late");
        c.apply_events(&ctx, vec![message_event("!b0:beeper.local", &[&id])]).await;
    }
    assert_eq!(since(&m, mark).members, 1);
}

#[tokio::test]
async fn beeper_restart_reads_each_chat_once_unless_there_is_a_gap() {
    let sim = BeeperSim::new(3, 30);
    let (_c, ctx, store, m) = beeper_sim_connector("beeper-restart", &sim).await;
    let mark = m.log.lock().len();
    let again = beeper::BeeperConnector::with_options(beeper_account("beeper-restart"), beeper::BeeperClient::new(&m.base, "btok"), std::time::Duration::ZERO, 50);
    again.run(ctx.clone()).await.unwrap();
    assert_eq!(since(&m, mark), BeeperCalls { list: 1, latest: 3, ..Default::default() });

    for _ in 0..25 {
        sim.lock().add(0, "@s0");
    }
    let mark = m.log.lock().len();
    let third = beeper::BeeperConnector::with_options(beeper_account("beeper-restart"), beeper::BeeperClient::new(&m.base, "btok"), std::time::Duration::ZERO, 50);
    third.run(ctx.clone()).await.unwrap();
    assert_eq!(since(&m, mark), BeeperCalls { list: 1, latest: 3, after: 1, ..Default::default() });
    assert_eq!(messages(&store, "beeper-restart", "!b0:beeper.local").len(), 20 + 25);
}

#[tokio::test]
async fn beeper_replies_caught_up_alone_keep_their_quote() {
    let sim = BeeperSim::new(1, 3);
    let (c, ctx, store, _m) = beeper_sim_connector("beeper-quote", &sim).await;
    let original = sim.lock().chats[0].messages[1].0.clone();
    let reply = sim.lock().add(0, "@s0");
    sim.lock().chats[0].links.insert(reply.clone(), original);
    c.apply_events(&ctx, vec![message_event("!b0:beeper.local", &[&reply])]).await;
    let got = messages(&store, "beeper-quote", "!b0:beeper.local").into_iter().find(|x| x.external_id == reply).unwrap();
    let (quote, rest) = birdsong_core::text::split_reply(&got.body);
    assert_eq!((quote, rest), (Some("@s0: body 1"), "body 3"));
}

#[tokio::test]
#[ignore]
async fn bench_beeper_request_counts() {
    let sim = BeeperSim::new(50, 30);
    for c in 0..10 {
        sim.lock().add(c, &format!("@s{c}"));
    }
    sim.lock().chats[0].members.push("@late".into());
    let (c, ctx, _store, m) = beeper_sim_connector("beeper-bench", &sim).await;
    eprintln!("first backfill:        {:?}", since(&m, 0));

    let mark = m.log.lock().len();
    let again = beeper::BeeperConnector::with_options(beeper_account("beeper-bench"), beeper::BeeperClient::new(&m.base, "btok"), std::time::Duration::ZERO, 50);
    again.run(ctx.clone()).await.unwrap();
    eprintln!("restart backfill:      {:?}", since(&m, mark));

    let mark = m.log.lock().len();
    for i in 0..20 {
        let chat = 10 + i % 10;
        let id = sim.lock().add(chat, &format!("@s{chat}"));
        c.apply_events(&ctx, vec![message_event(&format!("!b{chat}:beeper.local"), &[&id])]).await;
    }
    eprintln!("20 new-message events: {:?}", since(&m, mark));

    let mark = m.log.lock().len();
    for i in 0..5 {
        let id = sim.lock().add(0, "@late");
        let _ = i;
        c.apply_events(&ctx, vec![message_event("!b0:beeper.local", &[&id])]).await;
    }
    eprintln!("5 events, unlisted sender: {:?}", since(&m, mark));

    let mark = m.log.lock().len();
    let target = sim.lock().chats[5].messages[3].0.clone();
    sim.lock().chats[5].messages[3].2.push("👍".into());
    c.apply_events(&ctx, vec![message_event("!b5:beeper.local", &[&target])]).await;
    eprintln!("1 reaction event:      {:?}", since(&m, mark));

    let mark = m.log.lock().len();
    c.poll(&ctx).await;
    eprintln!("first poll after events: {:?}", since(&m, mark));
    let mark = m.log.lock().len();
    for _ in 0..5 {
        c.poll(&ctx).await;
    }
    eprintln!("5 quiet polls:         {:?}", since(&m, mark));
}

/// The `from=` token of a `/messages` request.
fn from_token(path: &str) -> Option<String> {
    path.split(['?', '&']).find_map(|kv| kv.strip_prefix("from=")).map(str::to_string)
}

#[tokio::test]
async fn a_gap_longer_than_the_page_cap_fills_over_several_syncs() {
    home();
    let room = "!longgap:example.org";
    let m = mock(Arc::new(move |r: &Req| {
        if r.path.contains("/sync") && r.path.contains("since=s0") {
            return ok(json!({"next_batch": "s1", "rooms": {"join": {room: {"timeline": {"limited": true, "prev_batch": "p0", "events": [text_event("$new", 1_000)]}}}}}));
        }
        if r.path.contains("/sync") {
            return ok(json!({"next_batch": "s2"}));
        }
        if r.path.contains("/messages") {
            let n: u64 = from_token(&r.path).and_then(|t| t.strip_prefix('p').and_then(|n| n.parse().ok())).unwrap_or(0);
            let chunk = if n < 15 { vec![text_event(&format!("$g{n}"), 900 - n)] } else { vec![text_event("$old", 10)] };
            return ok(json!({"chunk": chunk, "end": format!("p{}", n + 1)}));
        }
        ok(json!({}))
    }))
    .await;
    let (ctx, store, _rx) = context("acct-longgap");
    let c = connector("acct-longgap", &m.base);
    c.process_sync(&ctx, &json!({"rooms": {"join": {room: {"timeline": {"events": [text_event("$old", 10)]}}}}})).await;
    ctx.set_cursor(keys::SINCE, "s0");

    c.sync_for_tests(&ctx).await.unwrap();
    assert_eq!(messages(&store, "acct-longgap", room).len(), 2 + 10, "the first sync reads up to the page cap");
    assert!(ctx.cursor(keys::GAPS).is_some_and(|g| g.contains("p10")), "the rest of the gap is remembered");

    c.sync_for_tests(&ctx).await.unwrap();
    let mut ids: Vec<String> = messages(&store, "acct-longgap", room).into_iter().map(|m| m.external_id).collect();
    ids.sort();
    let mut want: Vec<String> = (0..15).map(|n| format!("$g{n}")).chain(["$new".into(), "$old".into()]).collect();
    want.sort();
    assert_eq!(ids, want, "the next sync closes the gap");
    assert_eq!(ctx.cursor(keys::GAPS).as_deref(), Some("{}"));
}

#[tokio::test]
async fn read_receipts_from_other_devices_mark_messages_read() {
    home();
    let room = "!reads:example.org";
    let (ctx, store, _rx) = context("acct-reads");
    let c = connector("acct-reads", "http://127.0.0.1:9");
    let events = [text_event("$a", 10), text_event("$b", 20), text_event("$c", 30)];
    c.process_sync(&ctx, &json!({"rooms": {"join": {room: {"timeline": {"events": events}}}}})).await;
    let unread = |store: &Store| -> Vec<String> {
        messages(store, "acct-reads", room).into_iter().filter(|m| !m.read).map(|m| m.external_id).collect()
    };
    assert_eq!(unread(&store), ["$a", "$b", "$c"]);

    let someone_else = json!({"type": "m.receipt", "content": {"$c": {"m.read": {"@ann:example.org": {"ts": 99}}}}});
    let mine = json!({"type": "m.receipt", "content": {"$b": {"m.read": {ME: {"ts": 25}}}}});
    c.process_sync(&ctx, &json!({"rooms": {"join": {room: {"ephemeral": {"events": [someone_else, mine]}}}}})).await;
    assert_eq!(unread(&store), ["$c"], "only our own receipt counts, up to the event it names");

    let fully_read = json!({"type": "m.fully_read", "content": {"event_id": "$c"}});
    c.process_sync(&ctx, &json!({"rooms": {"join": {room: {"account_data": {"events": [fully_read]}}}}})).await;
    assert!(unread(&store).is_empty());
}

#[tokio::test]
async fn a_key_import_with_nothing_locked_keeps_the_account() {
    home();
    let room = "!keep:example.org";
    let (ctx, store, _rx) = context("acct-keep");
    let c = connector("acct-keep", "http://127.0.0.1:9");
    c.process_sync(&ctx, &json!({"rooms": {"join": {room: {"timeline": {"events": [text_event("$k", 10)]}}}}})).await;
    ctx.set_cursor(keys::SINCE, "s9");

    c.unlock_or_resync_for_tests(&ctx).await;
    assert_eq!(ctx.cursor(keys::SINCE).as_deref(), Some("s9"), "nothing was locked, so nothing re-syncs");
    assert_eq!(messages(&store, "acct-keep", room).len(), 1);

    store.remember_undecrypted("acct-keep", "$locked", room, "{}").unwrap();
    store.remember_undecrypted("acct-keep", "$locked2", room, r#"{"content": {}}"#).unwrap();
    c.unlock_or_resync_for_tests(&ctx).await;
    assert_eq!(ctx.cursor(keys::SINCE).as_deref(), Some(""), "locked messages that stay locked start a fresh sync");
    assert_eq!(messages(&store, "acct-keep", room).len(), 1, "a re-sync keeps stored history");
}

#[tokio::test]
async fn beeper_long_gap_fills_over_several_polls_and_survives_errors() {
    home();
    let failing = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let unread = Arc::new(std::sync::atomic::AtomicI64::new(1));
    let (f, u) = (failing.clone(), unread.clone());
    let m = mock(Arc::new(move |r: &Req| {
        let msg = |n: usize| json!({"id": format!("m{n}"), "senderID": "@q", "senderName": "Quinn", "timestamp": format!("2026-01-01T00:{n:02}:00Z"), "text": "x", "isUnread": true});
        if r.path.starts_with("/v1/chats?") {
            let n = u.load(std::sync::atomic::Ordering::SeqCst);
            return ok(json!({"items": [{"id": "!g:beeper.local", "network": "signal", "title": "Quinn", "lastActivity": "2026-01-01T00:59:00Z", "unreadCount": n}]}));
        }
        if !r.path.starts_with("/v1/chats/!g:beeper.local/messages") {
            return status(404, json!({}));
        }
        let after = r.path.split(['?', '&']).find_map(|kv| kv.strip_prefix("cursor=c")).and_then(|n| n.parse::<usize>().ok());
        match after {
            Some(_) if f.load(std::sync::atomic::Ordering::SeqCst) => status(500, json!({})),
            Some(k) if k < 9 => ok(json!({"items": [msg(k + 1)], "newestCursor": format!("c{}", k + 1), "hasMore": k + 1 < 9})),
            Some(_) => ok(json!({"items": [], "newestCursor": "c9", "hasMore": false})),
            None => ok(json!({"items": [msg(9)], "newestCursor": "c9", "hasMore": true})),
        }
    }))
    .await;
    let (ctx, store, _rx) = context("beeper-gap");
    ctx.set_cursor("beeper.cursor.!g:beeper.local", "c0");
    let c = beeper::BeeperConnector::with_options(beeper_account("beeper-gap"), beeper::BeeperClient::new(&m.base, "btok"), std::time::Duration::ZERO, 50);
    c.run(ctx.clone()).await.unwrap();
    assert_eq!(ctx.cursor("beeper.cursor.!g:beeper.local").as_deref(), Some("c5"), "the cursor stays inside the gap");

    failing.store(true, std::sync::atomic::Ordering::SeqCst);
    let mark = m.log.lock().len();
    c.poll(&ctx).await;
    assert_eq!(ctx.cursor("beeper.cursor.!g:beeper.local").as_deref(), Some("c5"), "a 500 keeps the cursor");
    assert_eq!(since(&m, mark).latest, 0, "a 500 does not jump to the latest page");

    failing.store(false, std::sync::atomic::Ordering::SeqCst);
    c.poll(&ctx).await;
    let mut ids: Vec<String> = messages(&store, "beeper-gap", "!g:beeper.local").into_iter().map(|m| m.external_id).collect();
    ids.sort();
    assert_eq!(ids, (1..=9).map(|n| format!("m{n}")).collect::<Vec<_>>(), "no message of the gap is lost");
    assert!(messages(&store, "beeper-gap", "!g:beeper.local").iter().all(|m| !m.read));

    unread.store(0, std::sync::atomic::Ordering::SeqCst);
    let mark = m.log.lock().len();
    c.poll(&ctx).await;
    assert!(messages(&store, "beeper-gap", "!g:beeper.local").iter().all(|m| m.read), "read on another device means read here");
    assert!(!m.log.lock()[mark..].iter().any(|r| r.path.ends_with("/read")), "importing read state sends no receipt");
}

#[tokio::test]
async fn a_newly_joined_room_reads_one_short_page_and_it_arrives_read() {
    home();
    let room = "!bigroom:example.org";
    let m = mock(Arc::new(move |r: &Req| {
        if r.path.contains("/sync") {
            return ok(json!({"next_batch": "s1", "rooms": {"join": {room: {"timeline": {"limited": true, "prev_batch": "p0", "events": [text_event("$live", 10_000)]}}}}}));
        }
        if r.path.contains("/messages") {
            // A room with endless history: every page is full and has a next page.
            let n: u64 = from_token(&r.path).and_then(|t| t.strip_prefix('p').and_then(|n| n.parse().ok())).unwrap_or(0);
            let chunk: Vec<Value> = (0..50).map(|i| text_event(&format!("$h{n}-{i}"), 9_000 - n * 100 - i)).collect();
            return ok(json!({"chunk": chunk, "end": format!("p{}", n + 1)}));
        }
        ok(json!({}))
    }))
    .await;
    let (ctx, store, _rx) = context("acct-newroom");
    let c = connector("acct-newroom", &m.base);
    ctx.set_cursor(keys::SINCE, "s0");
    c.sync_for_tests(&ctx).await.unwrap();

    let pages: Vec<Req> = m.log.lock().iter().filter(|r| r.path.contains("/messages")).cloned().collect();
    assert_eq!(pages.len(), 1, "one page, not the whole history");
    assert!(pages[0].path.contains("limit=50"), "{}", pages[0].path);
    let stored = messages(&store, "acct-newroom", room);
    assert_eq!(stored.len(), 51);
    let unread: Vec<String> = stored.iter().filter(|m| !m.read).map(|m| m.external_id.clone()).collect();
    assert_eq!(unread, ["$live"], "older history arrives read; the live event stays unread");
    assert!(!ctx.cursor(keys::GAPS).unwrap_or_default().contains(room), "no gap is remembered for a new room");
}

#[tokio::test]
async fn reactions_and_edits_that_arrive_before_their_target_apply_when_it_is_stored() {
    home();
    let (ctx, store, _rx) = context("acct-early");
    let c = connector("acct-early", "http://127.0.0.1:9");
    let room = "!early:example.org";
    let sync = |events: Value| json!({"rooms": {"join": {room: {"timeline": {"events": events}}}}});
    c.process_sync(&ctx, &sync(json!([
        text_event("$other", 1),
        {"type": "m.reaction", "event_id": "$r", "sender": ME, "content": {"m.relates_to": {"rel_type": "m.annotation", "event_id": "$late", "key": "🎉"}}},
        {"type": "m.room.message", "event_id": "$e", "sender": "@ann:example.org", "origin_server_ts": 30, "content": {"msgtype": "m.text", "body": "* fixed", "m.new_content": {"msgtype": "m.text", "body": "fixed"}, "m.relates_to": {"rel_type": "m.replace", "event_id": "$late"}}}
    ])))
    .await;
    assert_eq!(messages(&store, "acct-early", room).len(), 1, "the relations are not messages of their own");

    // A later gap fill brings the target.
    c.process_sync(&ctx, &sync(json!([text_event("$late", 20)]))).await;
    let late = messages(&store, "acct-early", room).into_iter().find(|m| m.external_id == "$late").unwrap();
    assert_eq!(late.body, "fixed");
    assert_eq!(late.reactions, ["🎉"]);
    assert!(store.ready_relations("acct-early", 10).unwrap().is_empty());
}

/// Encrypts each plaintext with one Megolm session: (room key export, encrypted events).
fn megolm_events(room: &str, plaintexts: &[(&str, Value)]) -> (Value, Vec<Value>) {
    use matrix_sdk_crypto::vodozemac::megolm::{GroupSession, InboundGroupSession, SessionConfig};
    use matrix_sdk_crypto::vodozemac::{Curve25519SecretKey, Ed25519SecretKey};
    let mut outbound = GroupSession::new(SessionConfig::version_1());
    let mut inbound = InboundGroupSession::new(&outbound.session_key(), SessionConfig::version_1());
    let sender_key = matrix_sdk_crypto::vodozemac::Curve25519PublicKey::from(&Curve25519SecretKey::new()).to_base64();
    let export = json!({
        "algorithm": "m.megolm.v1.aes-sha2",
        "room_id": room,
        "sender_key": sender_key,
        "session_id": outbound.session_id(),
        "session_key": inbound.export_at(0).unwrap().to_base64(),
        "sender_claimed_keys": { "ed25519": Ed25519SecretKey::new().public_key().to_base64() },
        "forwarding_curve25519_key_chain": []
    });
    let events = plaintexts
        .iter()
        .enumerate()
        .map(|(i, (id, plain))| {
            json!({
                "type": "m.room.encrypted",
                "event_id": id,
                "sender": "@ann:example.org",
                "origin_server_ts": 9_000 + i,
                "room_id": room,
                "content": {
                    "algorithm": "m.megolm.v1.aes-sha2",
                    "sender_key": sender_key,
                    "ciphertext": outbound.encrypt(plain.to_string()).to_base64(),
                    "session_id": outbound.session_id(),
                    "device_id": "ANNDEVICE"
                }
            })
        })
        .collect();
    (export, events)
}

#[tokio::test]
async fn a_locked_reaction_or_edit_applies_to_its_target_once_the_key_arrives() {
    home();
    let m = mock(Arc::new(|r: &Req| {
        if r.path.contains("/keys/upload") {
            return ok(json!({"one_time_key_counts": {"signed_curve25519": 50}}));
        }
        ok(json!({}))
    }))
    .await;
    let (ctx, store, _rx) = context("acct-lockrel");
    let room = "!lockrel:example.org";
    let (export, events) = megolm_events(
        room,
        &[
            ("$encreact", json!({"type": "m.reaction", "room_id": room, "content": {"m.relates_to": {"rel_type": "m.annotation", "event_id": "$t", "key": "👍"}}})),
            ("$encedit", json!({"type": "m.room.message", "room_id": room, "content": {"msgtype": "m.text", "body": "* better", "m.new_content": {"msgtype": "m.text", "body": "better"}, "m.relates_to": {"rel_type": "m.replace", "event_id": "$t"}}})),
        ],
    );
    secrets::set(&secrets::key("acct-lockrel", Purpose::MatrixToken), "tok").unwrap();
    let c = Arc::new(connector("acct-lockrel", &m.base));
    let _ = std::fs::remove_dir_all(c.crypto_directory());
    std::fs::create_dir_all(c.crypto_directory()).unwrap();
    std::fs::write(c.crypto_directory().join(keys::DEVICE_ID_FILE), "LOCKDEV").unwrap();
    ctx.set_cursor(keys::OLM_RESET, "1");
    run_until(&c, &ctx, || c.encryption_running()).await;
    assert!(c.encryption_running());

    let mut timeline = vec![text_event("$t", 100)];
    timeline.extend(events);
    c.process_sync(&ctx, &json!({"rooms": {"join": {room: {"timeline": {"events": timeline}}}}})).await;
    assert_eq!(store.pending_decryption_count("acct-lockrel").unwrap(), 2);
    assert_eq!(messages(&store, "acct-lockrel", room).len(), 3, "both locked events show as placeholders");

    let key: matrix_sdk_crypto::olm::ExportedRoomKey = serde_json::from_value(export).unwrap();
    let file = matrix_sdk_crypto::encrypt_room_key_export(&[key], "pw", 10).unwrap();
    c.import_room_keys(file, "pw".into()).await.unwrap();

    let stored = messages(&store, "acct-lockrel", room);
    assert_eq!(stored.len(), 1, "the placeholders go away: {stored:?}");
    assert_eq!(stored[0].external_id, "$t");
    assert_eq!(stored[0].body, "better");
    assert_eq!(stored[0].reactions, ["👍"]);
    assert_eq!(store.pending_decryption_count("acct-lockrel").unwrap(), 0);
    secrets::delete(&secrets::key("acct-lockrel", Purpose::MatrixToken));
}

fn beeper_msg(v: Value) -> beeper::BeeperMessage {
    beeper::BeeperMessage::from_json(&v).unwrap()
}

#[tokio::test]
async fn beeper_read_state_import_respects_marked_unread_late_messages_and_missing_activity() {
    let (ctx, store, _rx) = context("beeper-reads");
    let acct = beeper_account("beeper-reads");
    let chat = |extra: Value| {
        let mut v = json!({"id": "!r:beeper.local", "network": "signal", "title": "Quinn", "unreadCount": 0});
        v.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        beeper::BeeperChat::from_json(&v).unwrap()
    };
    let msg = |id: &str, minute: u32| beeper_msg(json!({"id": id, "senderID": "@q", "senderName": "Quinn", "timestamp": format!("2026-01-01T00:{minute:02}:00Z"), "text": id, "isUnread": true}));
    let page = [msg("m1", 1), msg("m2", 2), msg("m3", 3)];
    beeper::deliver_page(&ctx, &chat(json!({})), &page, &acct, false).unwrap();
    let unread = || -> Vec<String> {
        messages(&store, "beeper-reads", "!r:beeper.local").into_iter().filter(|m| !m.read).map(|m| m.external_id).collect()
    };

    beeper::import_read(&ctx, &chat(json!({})), None);
    assert_eq!(unread(), ["m1", "m2", "m3"], "no lastActivity means no read marker, not 'everything'");

    beeper::import_read(&ctx, &chat(json!({"lastActivity": "2026-01-01T00:59:00Z", "isMarkedUnread": true})), None);
    assert_eq!(unread(), ["m1", "m2", "m3"], "a chat marked unread by hand stays unread");

    // m3 came in after the chat list said "no unread", and Beeper still calls it unread.
    let first_unread = beeper::parse_time(Some("2026-01-01T00:03:00Z"));
    beeper::import_read(&ctx, &chat(json!({"lastActivity": "2026-01-01T00:59:00Z"})), first_unread);
    assert_eq!(unread(), ["m3"]);

    beeper::import_read(&ctx, &chat(json!({"lastActivity": "2026-01-01T00:02:30Z"})), None);
    assert_eq!(unread(), ["m3"], "nothing after the chat's last activity is marked read");
}

#[tokio::test]
async fn beeper_hidden_deleted_edited_and_reaction_messages() {
    let (ctx, store, _rx) = context("beeper-flags");
    let acct = beeper_account("beeper-flags");
    let chat = beeper::BeeperChat::from_json(&json!({"id": "!f:beeper.local", "network": "signal", "title": "Quinn"})).unwrap();
    let at = |minute: u32| format!("2026-01-01T00:{minute:02}:00Z");
    let first = [
        beeper_msg(json!({"id": "keep", "senderID": "@q", "timestamp": at(1), "text": "first draft"})),
        beeper_msg(json!({"id": "gone", "senderID": "@q", "timestamp": at(2), "text": "oops"})),
        beeper_msg(json!({"id": "hidden", "senderID": "@q", "timestamp": at(3), "text": "system noise", "isHidden": true})),
        beeper_msg(json!({"id": "react", "senderID": "@q", "timestamp": at(4), "text": "👍", "type": "REACTION"})),
    ];
    beeper::deliver_page(&ctx, &chat, &first, &acct, false).unwrap();
    let ids = || -> Vec<String> { messages(&store, "beeper-flags", "!f:beeper.local").into_iter().map(|m| m.external_id).collect() };
    assert_eq!(ids(), ["keep", "gone"], "hidden messages and reaction messages are not shown");

    let second = [
        beeper_msg(json!({"id": "keep", "senderID": "@q", "timestamp": at(1), "text": "final text", "editedTimestamp": at(5)})),
        beeper_msg(json!({"id": "gone", "senderID": "@q", "timestamp": at(2), "text": "", "isDeleted": true})),
    ];
    beeper::deliver_page(&ctx, &chat, &second, &acct, false).unwrap();
    let stored = messages(&store, "beeper-flags", "!f:beeper.local");
    assert_eq!(stored.len(), 1, "a deleted message is removed: {stored:?}");
    assert_eq!(stored[0].body, "final text", "an edit replaces the text");
}
