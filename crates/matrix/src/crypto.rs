use std::collections::{BTreeMap, HashSet};
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use futures_util::FutureExt;
use matrix_sdk_crypto::backups::MegolmV1BackupKey;
use matrix_sdk_crypto::olm::ExportedRoomKey;
use matrix_sdk_crypto::store::CryptoStore;
use matrix_sdk_crypto::store::types::{BackupDecryptionKey, CrossSigningKeyExport};
use matrix_sdk_crypto::types::events::room::encrypted::EncryptedEvent;
use matrix_sdk_crypto::types::requests::{AnyOutgoingRequest, KeysBackupRequest, OutgoingRequest, ToDeviceRequest};
use matrix_sdk_crypto::{
    CollectStrategy, DecryptionSettings, EncryptionSettings, EncryptionSyncChanges, OlmMachine, OlmMachineBuilder,
    TrustRequirement,
};
use matrix_sdk_sqlite::SqliteCryptoStore;
use parking_lot::Mutex;
use reqwest::Method;
use ruma::api::IncomingResponseExt;
use ruma::api::client::backup::add_backup_keys::v3::Response as KeysBackupResponse;
use ruma::api::client::keys::claim_keys::v3::{Request as KeysClaimRequest, Response as KeysClaimResponse};
use ruma::api::client::keys::get_keys::v3::Response as KeysQueryResponse;
use ruma::api::client::keys::upload_keys::v3::Response as KeysUploadResponse;
use ruma::api::client::keys::upload_signatures::v3::Response as SignatureUploadResponse;
use ruma::api::client::message::send_message_event::v3::Response as RoomMessageResponse;
use ruma::api::client::sync::sync_events::DeviceLists;
use ruma::api::client::to_device::send_event_to_device::v3::Response as ToDeviceResponse;
use ruma::events::AnyMessageLikeEventContent;
use ruma::events::room::history_visibility::HistoryVisibility;
use ruma::serde::Raw;
use matrix_sdk_crypto::types::EventEncryptionAlgorithm;
use ruma::{OneTimeKeyAlgorithm, OwnedUserId, RoomId, TransactionId, UInt, UserId};
use serde_json::{Value, json};

use crate::cryptolog;
use crate::transport::{Http, escape};

pub const STORE_FILE: &str = "matrix-sdk-crypto.sqlite3";
/// Written (inside the crypto directory) when a store was created encrypted.
/// Its absence next to an existing store means the store is a legacy plaintext one.
pub const ENCRYPTED_MARKER: &str = "store-encrypted";
#[cfg(not(test))]
const KEYCHAIN_SERVICE: &str = "Birdsong crypto store";

#[cfg(not(test))]
mod keychain {
    pub fn get(account: &str) -> Option<String> {
        let data = security_framework::passwords::get_generic_password(super::KEYCHAIN_SERVICE, account).ok()?;
        String::from_utf8(data).ok().filter(|s| !s.is_empty())
    }

    pub fn set(account: &str, value: &str) -> bool {
        security_framework::passwords::set_generic_password(super::KEYCHAIN_SERVICE, account, value.as_bytes()).is_ok()
    }

    pub fn delete(account: &str) {
        let _ = security_framework::passwords::delete_generic_password(super::KEYCHAIN_SERVICE, account);
    }
}

/// Tests never touch the real login Keychain.
#[cfg(test)]
pub(crate) mod keychain {
    use std::collections::HashMap;
    use std::sync::LazyLock;

    use parking_lot::Mutex;

    pub static FAKE: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(Mutex::default);

    pub fn get(account: &str) -> Option<String> {
        FAKE.lock().get(account).cloned()
    }

    pub fn set(account: &str, value: &str) -> bool {
        FAKE.lock().insert(account.to_string(), value.to_string());
        true
    }

    pub fn delete(account: &str) {
        FAKE.lock().remove(account);
    }
}

fn keychain_account(dir: &Path) -> String {
    dir.to_string_lossy().into_owned()
}

/// The passphrase is filed under the store's absolute path, so renaming the data folder
/// (Omnibox to Birdsong) leaves it under the old path. Fall back to that and copy it under the
/// new one; the old item stays in place for older builds.
fn saved_passphrase(dir: &Path, account: &str) -> Option<String> {
    if let Some(pass) = keychain::get(account) {
        return Some(pass);
    }
    let renamed = birdsong_core::paths::swap_support_dir_name(dir)?;
    let pass = keychain::get(&renamed.to_string_lossy())?;
    if !keychain::set(account, &pass) {
        cryptolog::write("found the crypto store passphrase under the old folder name but could not copy it to the new one");
    }
    Some(pass)
}

/// Deletes the crypto store passphrase for `dir` from the Keychain, including the copy
/// filed under the pre-rename folder name. Call it when the account is removed.
pub fn forget_store_passphrase(dir: &Path) {
    keychain::delete(&keychain_account(dir));
    if let Some(old) = birdsong_core::paths::swap_support_dir_name(dir) {
        keychain::delete(&old.to_string_lossy());
    }
}

/// Decides how to open the crypto store in `dir`. Never downgrades: a store
/// marked encrypted must open with its Keychain passphrase or fail, and an
/// existing unmarked store keeps opening unencrypted. Only a brand new store
/// gets a fresh random passphrase, saved to the Keychain before the marker is
/// written (and if the Keychain refuses, the store is created unencrypted).
pub(crate) fn store_passphrase(dir: &Path) -> anyhow::Result<Option<String>> {
    let marker = dir.join(ENCRYPTED_MARKER);
    let account = keychain_account(dir);
    if marker.exists() {
        return saved_passphrase(dir, &account)
            .map(Some)
            .ok_or_else(|| anyhow::anyhow!("the crypto store passphrase is missing from the Keychain; refusing to open the encrypted store"));
    }
    if dir.join(STORE_FILE).exists() {
        return Ok(None);
    }
    let pass = format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple());
    if !keychain::set(&account, &pass) || keychain::get(&account).as_deref() != Some(pass.as_str()) {
        cryptolog::write("could not save a crypto store passphrase to the Keychain; creating the store unencrypted");
        return Ok(None);
    }
    crate::matrix::write_private(&marker, b"1")?;
    Ok(Some(pass))
}

#[derive(Debug, Clone, Default)]
pub struct SyncSlice {
    pub to_device_events: Vec<Value>,
    pub changed_devices: Vec<String>,
    pub left_devices: Vec<String>,
    pub one_time_key_counts: BTreeMap<String, i64>,
    pub unused_fallback_keys: Option<Vec<String>>,
    pub next_batch: String,
}

impl SyncSlice {
    pub fn from_sync(json: &Value) -> Self {
        let lists = json.get("device_lists");
        Self {
            to_device_events: json
                .get("to_device")
                .and_then(|t| t.get("events"))
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
            changed_devices: crate::naming::strings(lists.and_then(|l| l.get("changed"))),
            left_devices: crate::naming::strings(lists.and_then(|l| l.get("left"))),
            one_time_key_counts: json
                .get("device_one_time_keys_count")
                .and_then(Value::as_object)
                .map(|m| m.iter().filter_map(|(k, v)| Some((k.clone(), v.as_i64()?))).collect())
                .unwrap_or_default(),
            unused_fallback_keys: json
                .get("device_unused_fallback_key_types")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect()),
            next_batch: json.get("next_batch").and_then(Value::as_str).unwrap_or_default().to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RoomKey {
    pub room_id: String,
    pub session_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ImportResult {
    pub imported: usize,
    pub total: usize,
}

pub(crate) async fn guarded<T>(what: &str, fut: impl Future<Output = anyhow::Result<T>>) -> anyhow::Result<T> {
    match AssertUnwindSafe(fut).catch_unwind().await {
        Ok(r) => r,
        Err(p) => {
            let msg = p
                .downcast_ref::<&str>()
                .map(|s| (*s).to_string())
                .or_else(|| p.downcast_ref::<String>().cloned())
                .unwrap_or_default();
            cryptolog::write(&format!("PANIC in {what}: {msg}"));
            Err(anyhow::anyhow!("the encryption layer failed during {what}"))
        }
    }
}

fn settings() -> DecryptionSettings {
    DecryptionSettings { sender_device_trust_requirement: TrustRequirement::Untrusted }
}

fn parse_users(users: &[String]) -> Vec<OwnedUserId> {
    users.iter().filter_map(|u| UserId::parse(u.as_str()).ok()).collect()
}

fn response<R: IncomingResponseExt>(body: &[u8]) -> anyhow::Result<R>
where
    R::EndpointError: std::fmt::Debug,
{
    let http = http::Response::builder().status(200).body(body)?;
    R::try_from_http_response(http).map_err(|e| anyhow::anyhow!("unexpected response: {e:?}"))
}

/// The crypto store with the crate's low-memory settings: by default it allows a
/// pool of four connections per physical core (72 on an 18-core Mac), each with a
/// 2 MB page cache and a 10 MB WAL limit. This is one account's E2EE keys, read and
/// written by one sync loop, so one connection per core, a 500 KB cache and a 2 MB
/// WAL limit are plenty.
async fn open_store(dir: &Path, passphrase: Option<&str>) -> Result<SqliteCryptoStore, matrix_sdk_sqlite::OpenStoreError> {
    SqliteCryptoStore::open_with_config(&matrix_sdk_sqlite::SqliteStoreConfig::with_low_memory_config(dir).passphrase(passphrase)).await
}

pub async fn store_device_id(dir: &Path) -> Option<String> {
    let path = dir.join(STORE_FILE);
    if !path.is_file() {
        return None;
    }
    let dir = dir.to_path_buf();
    let opened = guarded("open store", async move {
        let pass = store_passphrase(&dir)?;
        Ok(open_store(&dir, pass.as_deref()).await?)
    })
    .await
    .ok()?;
    let account = opened.load_account().await.ok()??;
    Some(account.device_id().to_string())
}

pub struct Crypto {
    machine: OlmMachine,
    user_id: OwnedUserId,
    http: Arc<Http>,
    requested_sessions: Mutex<HashSet<String>>,
    outgoing: tokio::sync::Mutex<()>,
    dir: PathBuf,
}

impl Crypto {
    pub(crate) async fn open(user_id: &str, device_id: &str, dir: &Path, http: Arc<Http>) -> anyhow::Result<Self> {
        let user = UserId::parse(user_id).map_err(|e| anyhow::anyhow!("invalid Matrix user id {user_id}: {e}"))?;
        tokio::fs::create_dir_all(dir).await?;
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = tokio::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).await;
        }
        let d = dir.to_path_buf();
        let u = user.clone();
        let device = device_id.to_string();
        let machine: OlmMachine = guarded("open", async move {
            let pass = store_passphrase(&d)?;
            let store = open_store(&d, pass.as_deref()).await?;
            Ok(OlmMachineBuilder::new(&u, device.as_str().into()).with_crypto_store(store).build().await?)
        })
        .await?;
        cryptolog::write(&format!("machine ready for {user_id} device={device_id}"));
        let keys = machine.identity_keys();
        cryptolog::write(&format!("identity keys: ed25519={} curve25519={}", keys.ed25519.to_base64(), keys.curve25519.to_base64()));
        Ok(Self {
            machine,
            user_id: user,
            http,
            requested_sessions: Mutex::new(HashSet::new()),
            outgoing: tokio::sync::Mutex::new(()),
            dir: dir.to_path_buf(),
        })
    }

    pub fn directory(&self) -> &Path {
        &self.dir
    }

    pub fn device_id(&self) -> String {
        self.machine.device_id().to_string()
    }

    pub async fn receive(&self, slice: SyncSlice) -> HashSet<RoomKey> {
        let count = slice.to_device_events.len();
        // An empty long-poll returns every 30 s; logging those filled crypto.log
        // (about 1 MB a day) with nothing.
        if count > 0 || !slice.changed_devices.is_empty() {
            cryptolog::write(&format!(
                "sync: toDevice={count} changed={} otk={:?}",
                slice.changed_devices.len(),
                slice.one_time_key_counts
            ));
        }
        let mut keys = HashSet::new();
        match self.receive_events(&slice, slice.to_device_events.clone(), true).await {
            Ok(k) => keys.extend(k),
            Err(e) => {
                cryptolog::write(&format!("receiveSyncChanges failed: {e:#}"));
                let mut salvaged = 0;
                for (i, event) in slice.to_device_events.iter().enumerate() {
                    match self.receive_events(&slice, vec![event.clone()], i == 0).await {
                        Ok(k) => {
                            salvaged += 1;
                            keys.extend(k);
                        }
                        Err(e) => {
                            let kind = event.get("type").and_then(Value::as_str).unwrap_or("?");
                            cryptolog::write(&format!("POISON event type={kind}: {e:#}"));
                        }
                    }
                }
                cryptolog::write(&format!("salvaged {salvaged} of {count} to-device events"));
            }
        }
        self.drain_outgoing().await;
        keys
    }

    async fn receive_events(&self, slice: &SyncSlice, events: Vec<Value>, with_state: bool) -> anyhow::Result<Vec<RoomKey>> {
        let mut raw = Vec::with_capacity(events.len());
        for e in events {
            raw.push(Raw::from_json(serde_json::value::to_raw_value(&e)?));
        }
        let mut lists = DeviceLists::new();
        if with_state {
            lists.changed = parse_users(&slice.changed_devices);
            lists.left = parse_users(&slice.left_devices);
        }
        let counts: BTreeMap<OneTimeKeyAlgorithm, UInt> = if with_state {
            slice
                .one_time_key_counts
                .iter()
                .map(|(k, v)| (OneTimeKeyAlgorithm::from(k.as_str()), UInt::new_saturating((*v).max(0).unsigned_abs())))
                .collect()
        } else {
            BTreeMap::new()
        };
        let fallback: Option<Vec<OneTimeKeyAlgorithm>> = if with_state {
            slice.unused_fallback_keys.as_ref().map(|v| v.iter().map(|k| OneTimeKeyAlgorithm::from(k.as_str())).collect())
        } else {
            None
        };
        let changes = EncryptionSyncChanges {
            to_device_events: raw,
            changed_devices: &lists,
            one_time_keys_counts: &counts,
            unused_fallback_keys: fallback.as_deref(),
            next_batch_token: Some(slice.next_batch.clone()),
        };
        guarded("receive", async {
            let (_, keys) = self.machine.receive_sync_changes(changes, &settings()).await?;
            Ok(keys.into_iter().map(|k| RoomKey { room_id: k.room_id.to_string(), session_id: k.session_id }).collect())
        })
        .await
    }

    pub async fn decrypt(&self, event: &Value, room_id: &str) -> Option<Value> {
        self.decrypt_logged(event, room_id, true).await
    }

    pub async fn decrypt_logged(&self, event: &Value, room_id: &str, log: bool) -> Option<Value> {
        let attempt = guarded("decrypt", async {
            let raw: Raw<EncryptedEvent> = Raw::from_json(serde_json::value::to_raw_value(event)?);
            let room = RoomId::parse(room_id)?;
            let decrypted = self.machine.decrypt_room_event(&raw, &room, &settings()).await?;
            let clear: Value = serde_json::from_str(decrypted.event.json().get())?;
            let mut out = serde_json::Map::new();
            if let Some(t) = clear.get("type") {
                out.insert("type".into(), t.clone());
            }
            out.insert("content".into(), clear.get("content").cloned().unwrap_or_else(|| json!({})));
            Ok(Value::Object(out))
        })
        .await;
        match attempt {
            Ok(v) => Some(v),
            Err(e) => {
                if log {
                    cryptolog::write(&format!("decrypt failed in {room_id}: {e:#}"));
                }
                let session = event
                    .get("content")
                    .and_then(|c| c.get("session_id"))
                    .and_then(Value::as_str)
                    .map_or_else(|| event.to_string(), str::to_string);
                if self.requested_sessions.lock().insert(session) {
                    self.request_room_key(event, room_id).await;
                }
                None
            }
        }
    }

    async fn request_room_key(&self, event: &Value, room_id: &str) {
        let pair = guarded("requestRoomKey", async {
            let raw: Raw<EncryptedEvent> = Raw::from_json(serde_json::value::to_raw_value(event)?);
            let room = RoomId::parse(room_id)?;
            Ok(self.machine.request_room_key(&raw, &room).await?)
        })
        .await;
        match pair {
            Ok((cancel, request)) => {
                if let Some(c) = cancel {
                    self.send(&c).await;
                }
                self.send(&request).await;
            }
            Err(e) => cryptolog::write(&format!("requestRoomKey failed: {e:#}")),
        }
    }

    pub async fn drain_outgoing(&self) {
        let _g = self.outgoing.lock().await;
        match guarded("outgoingRequests", async { Ok(self.machine.outgoing_requests().await?) }).await {
            Ok(requests) => {
                if !requests.is_empty() {
                    cryptolog::write(&format!("outgoing requests: {}", requests.len()));
                }
                for r in &requests {
                    self.send(r).await;
                }
            }
            Err(e) => cryptolog::write(&format!("outgoingRequests failed: {e:#}")),
        }
    }

    async fn perform(&self, method: Method, path: &str, query: &[(&str, &str)], body: &Value) -> anyhow::Result<Vec<u8>> {
        self.http.raw(method, path, query, Some(serde_json::to_vec(body)?)).await
    }

    async fn send(&self, request: &OutgoingRequest) {
        let id = request.request_id();
        let outcome: anyhow::Result<()> = async {
            match request.request() {
                AnyOutgoingRequest::KeysUpload(u) => {
                    let body = json!({
                        "device_keys": u.device_keys,
                        "one_time_keys": u.one_time_keys,
                        "fallback_keys": u.fallback_keys,
                    });
                    let data = self.perform(Method::POST, "/_matrix/client/v3/keys/upload", &[], &body).await?;
                    let r: KeysUploadResponse = response(&data)?;
                    self.mark(id, &r).await
                }
                AnyOutgoingRequest::KeysQuery(k) => {
                    let users: serde_json::Map<String, Value> =
                        k.device_keys.keys().map(|u| (u.to_string(), json!([]))).collect();
                    let body = json!({ "device_keys": users });
                    let data = self.perform(Method::POST, "/_matrix/client/v3/keys/query", &[], &body).await?;
                    let r: KeysQueryResponse = response(&data)?;
                    self.mark(id, &r).await
                }
                AnyOutgoingRequest::KeysClaim(c) => self.claim(id, c).await,
                AnyOutgoingRequest::ToDeviceRequest(t) => self.to_device(t).await,
                AnyOutgoingRequest::SignatureUpload(s) => {
                    let body = serde_json::to_value(&s.signed_keys)?;
                    let data =
                        self.perform(Method::POST, "/_matrix/client/v3/keys/signatures/upload", &[], &body).await?;
                    let r: SignatureUploadResponse = response(&data)?;
                    self.mark(id, &r).await
                }
                AnyOutgoingRequest::RoomMessage(m) => {
                    let event_type = ruma::events::MessageLikeEventContent::event_type(m.content.as_ref()).to_string();
                    let path = format!(
                        "/_matrix/client/v3/rooms/{}/send/{}/{}",
                        escape(m.room_id.as_str()),
                        escape(&event_type),
                        escape(m.txn_id.as_str())
                    );
                    let body = serde_json::to_value(m.content.as_ref())?;
                    let data = self.perform(Method::PUT, &path, &[], &body).await?;
                    let r: RoomMessageResponse = response(&data)?;
                    self.mark(id, &r).await
                }
            }
        }
        .await;
        match outcome {
            Ok(()) => cryptolog::write(&format!("sent {} ok", describe(request.request()))),
            Err(e) => cryptolog::write(&format!("FAILED {}: {e:#}", describe(request.request()))),
        }
    }

    async fn mark<'a, R>(&self, id: &TransactionId, r: &'a R) -> anyhow::Result<()>
    where
        &'a R: Into<matrix_sdk_crypto::types::requests::AnyIncomingResponse<'a>>,
    {
        guarded("markRequestAsSent", async { Ok(self.machine.mark_request_as_sent(id, r).await?) }).await
    }

    async fn claim(&self, id: &TransactionId, c: &KeysClaimRequest) -> anyhow::Result<()> {
        let body = json!({ "one_time_keys": c.one_time_keys });
        let data = self.perform(Method::POST, "/_matrix/client/v3/keys/claim", &[], &body).await?;
        let r: KeysClaimResponse = response(&data)?;
        self.mark(id, &r).await
    }

    async fn to_device(&self, t: &ToDeviceRequest) -> anyhow::Result<()> {
        let path = format!(
            "/_matrix/client/v3/sendToDevice/{}/{}",
            escape(&t.event_type.to_string()),
            escape(t.txn_id.as_str())
        );
        let body = json!({ "messages": t.messages });
        let data = self.perform(Method::PUT, &path, &[], &body).await?;
        let r: ToDeviceResponse = response(&data)?;
        self.mark(&t.txn_id, &r).await
    }

    async fn backup_request(&self, id: &TransactionId, b: &KeysBackupRequest) -> anyhow::Result<()> {
        let body = json!({ "rooms": b.rooms });
        let data = self
            .perform(Method::PUT, "/_matrix/client/v3/room_keys/keys", &[("version", b.version.as_str())], &body)
            .await?;
        let r: KeysBackupResponse = response(&data)?;
        self.mark(id, &r).await
    }

    pub async fn encrypt(&self, room_id: &str, event_type: &str, content: &Value, members: &[String]) -> anyhow::Result<Value> {
        let room = RoomId::parse(room_id).map_err(|e| anyhow::anyhow!("invalid room id: {e}"))?;
        let users = parse_users(members);
        self.track_users(members).await;
        let missing = guarded("getMissingSessions", async {
            Ok(self.machine.get_missing_sessions(users.iter().map(std::ops::Deref::deref)).await?)
        })
        .await;
        match missing {
            Ok(Some((id, req))) => {
                if let Err(e) = self.claim(&id, &req).await {
                    cryptolog::write(&format!("FAILED keysClaim: {e:#}"));
                }
            }
            Ok(None) => {}
            Err(e) => cryptolog::write(&format!("getMissingSessions failed: {e:#}")),
        }
        #[allow(clippy::needless_update)]
        let settings = EncryptionSettings {
            algorithm: EventEncryptionAlgorithm::MegolmV1AesSha2,
            rotation_period: Duration::from_secs(604_800),
            rotation_period_msgs: 100,
            history_visibility: HistoryVisibility::Shared,
            sharing_strategy: CollectStrategy::AllDevices,
            ..EncryptionSettings::default()
        };
        let shares = guarded("shareRoomKey", async {
            Ok(self.machine.share_room_key(&room, users.iter().map(std::ops::Deref::deref), settings).await?)
        })
        .await?;
        for s in &shares {
            if let Err(e) = self.to_device(s).await {
                cryptolog::write(&format!("FAILED toDevice({}): {e:#}", s.event_type));
            }
        }
        let raw: Raw<AnyMessageLikeEventContent> = Raw::from_json(serde_json::value::to_raw_value(content)?);
        let encrypted = guarded("encrypt", async {
            let result = self.machine.encrypt_room_event_raw(&room, event_type, &raw).await?;
            Ok(serde_json::from_str::<Value>(result.content.json().get())?)
        })
        .await?;
        self.upload_pending_backup().await;
        Ok(encrypted)
    }

    pub async fn track_users(&self, users: &[String]) {
        let parsed = parse_users(users);
        if let Err(e) = guarded("updateTrackedUsers", async {
            Ok(self.machine.update_tracked_users(parsed.iter().map(std::ops::Deref::deref)).await?)
        })
        .await
        {
            cryptolog::write(&format!("updateTrackedUsers failed: {e:#}"));
        }
        self.drain_outgoing().await;
    }

    pub async fn discard_outbound_session(&self, room_id: &str) {
        let r = guarded("discardRoomKey", async {
            let room = RoomId::parse(room_id)?;
            Ok(self.machine.discard_room_key(&room).await?)
        })
        .await;
        match r {
            Ok(_) => cryptolog::write(&format!("discarded outbound session for {room_id}")),
            Err(e) => cryptolog::write(&format!("discardRoomKey failed: {e:#}")),
        }
    }

    pub async fn enable_backup_uploads(&self, seed: &str, version: &str, reset_first: bool) -> bool {
        let r = guarded("enableBackup", async {
            let backup = self.machine.backup_machine();
            if reset_first {
                let _ = backup.disable_backup().await;
                cryptolog::write("cleared backup state to re-queue every session");
            }
            let key = BackupDecryptionKey::from_base64(seed)?;
            let public: MegolmV1BackupKey = key.megolm_v1_public_key();
            public.set_version(version.to_string());
            backup.enable_backup_v1(public).await?;
            let counts = backup.room_key_counts().await.ok();
            let (total, backed_up) = counts.map_or((-1, -1), |c| (c.total as i64, c.backed_up as i64));
            cryptolog::write(&format!(
                "backup uploads enabled for version {version}; enabled={} total={} backedUp={}",
                backup.enabled().await,
                total,
                backed_up
            ));
            Ok(())
        })
        .await;
        if let Err(e) = &r {
            cryptolog::write(&format!("enableBackup failed: {e:#}"));
        }
        r.is_ok()
    }

    pub async fn self_sign_device(&self) -> bool {
        let r = guarded("selfSignDevice", async {
            let device = self
                .machine
                .get_device(&self.user_id, self.machine.device_id(), None)
                .await?
                .ok_or_else(|| anyhow::anyhow!("own device is unknown"))?;
            let request = device.verify().await?;
            let body = serde_json::to_value(&request.signed_keys)?;
            self.perform(Method::POST, "/_matrix/client/v3/keys/signatures/upload", &[], &body).await?;
            Ok(())
        })
        .await;
        match r {
            Ok(()) => {
                cryptolog::write(&format!("self-signed device {} and uploaded the signature", self.device_id()));
                true
            }
            Err(e) => {
                cryptolog::write(&format!("selfSignDevice failed: {e:#}"));
                false
            }
        }
    }

    pub async fn backup_enabled(&self) -> bool {
        guarded("backupEnabled", async { Ok(self.machine.backup_machine().enabled().await) }).await.unwrap_or(false)
    }

    pub async fn upload_pending_backup(&self) {
        if !self.backup_enabled().await {
            cryptolog::write("backup upload skipped: not enabled on the machine");
            return;
        }
        let mut batches = 0;
        while batches < 400 {
            match guarded("backupRoomKeys", async { Ok(self.machine.backup_machine().backup().await?) }).await {
                Ok(Some((id, req))) => {
                    if let Err(e) = self.backup_request(&id, &req).await {
                        cryptolog::write(&format!("FAILED keysBackup: {e:#}"));
                        break;
                    }
                    batches += 1;
                }
                Ok(None) => break,
                Err(e) => {
                    cryptolog::write(&format!("backupRoomKeys failed: {e:#}"));
                    break;
                }
            }
        }
        if batches > 0
            && let Ok(c) = self.machine.backup_machine().room_key_counts().await
        {
            cryptolog::write(&format!("backup drained {batches} batch(es); now backedUp={}/{}", c.backed_up, c.total));
        }
    }

    pub async fn import_room_keys(&self, file_contents: String, passphrase: String) -> anyhow::Result<ImportResult> {
        let head: String = file_contents.chars().take(60).collect::<String>().replace('\n', "\\n");
        cryptolog::write(&format!("import attempt: {} bytes, starts \"{head}\"", file_contents.len()));
        let keys = tokio::task::spawn_blocking(move || {
            matrix_sdk_crypto::decrypt_room_key_export(std::io::Cursor::new(file_contents), &passphrase)
        })
        .await
        .map_err(|e| anyhow::anyhow!("key import crashed: {e}"))?;
        let keys = match keys {
            Ok(k) => k,
            Err(e) => {
                cryptolog::write(&format!("IMPORT FAILED: {e}"));
                return Err(anyhow::anyhow!("could not read that key export: {e}"));
            }
        };
        let result = guarded("importRoomKeys", async {
            Ok(self.machine.store().import_exported_room_keys(keys, |_, _| {}).await?)
        })
        .await?;
        cryptolog::write(&format!("import succeeded: {}/{}", result.imported_count, result.total_count));
        Ok(ImportResult { imported: result.imported_count, total: result.total_count })
    }

    async fn import_decrypted(&self, keys: Vec<ExportedRoomKey>) -> anyhow::Result<ImportResult> {
        let version = self.machine.backup_machine().backup_version().await;
        let result = guarded("importDecryptedRoomKeys", async {
            Ok(self.machine.store().import_room_keys(keys, version.as_deref(), |_, _| {}).await?)
        })
        .await?;
        Ok(ImportResult { imported: result.imported_count, total: result.total_count })
    }

    pub async fn restore_from_backup(&self, seed: String, backup: Value) -> anyhow::Result<ImportResult> {
        let (keys, total) = tokio::task::spawn_blocking(move || decrypt_backup(&seed, &backup))
            .await
            .map_err(|e| anyhow::anyhow!("backup restore crashed: {e}"))??;
        cryptolog::write(&format!("backup: decrypted {} of {total} sessions", keys.len()));
        if keys.is_empty() {
            return Ok(ImportResult { imported: 0, total });
        }
        let r = self.import_decrypted(keys).await?;
        cryptolog::write(&format!("backup import: {}/{}", r.imported, r.total));
        Ok(ImportResult { imported: r.imported, total })
    }

    pub async fn import_backup_session(
        &self,
        room_id: &str,
        session_id: &str,
        session_data: &Value,
        seed: &str,
    ) -> bool {
        let key = match backup_session_key(seed, room_id, session_id, session_data) {
            Ok(k) => k,
            Err(e) => {
                cryptolog::write(&format!("backup fetch failed for {session_id}: {e:#}"));
                return false;
            }
        };
        match self.import_decrypted(vec![key]).await {
            Ok(_) => {
                cryptolog::write(&format!("backup fetch imported session {session_id}"));
                true
            }
            Err(e) => {
                cryptolog::write(&format!("backup fetch failed for {session_id}: {e:#}"));
                false
            }
        }
    }

    pub async fn import_cross_signing(&self, master: Option<String>, self_signing: Option<String>, user_signing: Option<String>) {
        let (m, s) = (master.is_some(), self_signing.is_some());
        let export = CrossSigningKeyExport { master_key: master, self_signing_key: self_signing, user_signing_key: user_signing };
        match guarded("importCrossSigning", async { Ok(self.machine.import_cross_signing_keys(export).await?) }).await {
            Ok(_) => cryptolog::write(&format!("cross-signing keys imported (master={m} self={s})")),
            Err(e) => cryptolog::write(&format!("cross-signing import failed: {e:#}")),
        }
        self.drain_outgoing().await;
    }

    pub async fn room_key_count(&self) -> Option<usize> {
        self.machine.backup_machine().room_key_counts().await.ok().map(|c| c.total)
    }
}

pub fn backup_public_key(seed: &str) -> Option<String> {
    BackupDecryptionKey::from_base64(seed).ok().map(|k| k.megolm_v1_public_key().to_base64())
}

fn backup_session_key(seed: &str, room_id: &str, session_id: &str, data: &Value) -> anyhow::Result<ExportedRoomKey> {
    let field = |k: &str| data.get(k).and_then(Value::as_str).ok_or_else(|| anyhow::anyhow!("session_data lacks {k}"));
    let key = BackupDecryptionKey::from_base64(seed)?;
    let clear = key.decrypt_v1(field("ephemeral")?, field("mac")?, field("ciphertext")?)?;
    let mut v: Value = serde_json::from_str(&clear)?;
    let obj = v.as_object_mut().ok_or_else(|| anyhow::anyhow!("backed-up key is not an object"))?;
    obj.insert("room_id".into(), json!(room_id));
    obj.insert("session_id".into(), json!(session_id));
    Ok(serde_json::from_value(v)?)
}

pub(crate) fn decrypt_backup(seed: &str, backup: &Value) -> anyhow::Result<(Vec<ExportedRoomKey>, usize)> {
    if let Err(e) = BackupDecryptionKey::from_base64(seed) {
        cryptolog::write(&format!("backup seed rejected: {e}"));
        return Err(e.into());
    }
    let Some(rooms) = backup.get("rooms").and_then(Value::as_object) else {
        cryptolog::write("backup download had no rooms object");
        return Ok((Vec::new(), 0));
    };
    let mut out = Vec::new();
    let mut total = 0;
    for (room_id, room) in rooms {
        let Some(sessions) = room.get("sessions").and_then(Value::as_object) else { continue };
        for (session_id, session) in sessions {
            total += 1;
            let Some(data) = session.get("session_data") else { continue };
            match backup_session_key(seed, room_id, session_id, data) {
                Ok(k) => out.push(k),
                Err(e) => cryptolog::write(&format!("backup session {session_id} failed to decrypt: {e:#}")),
            }
        }
    }
    Ok((out, total))
}

fn describe(r: &AnyOutgoingRequest) -> String {
    match r {
        AnyOutgoingRequest::ToDeviceRequest(t) => format!("toDevice({})", t.event_type),
        AnyOutgoingRequest::KeysUpload(_) => "keysUpload".into(),
        AnyOutgoingRequest::KeysQuery(k) => format!("keysQuery({} users)", k.device_keys.len()),
        AnyOutgoingRequest::KeysClaim(_) => "keysClaim".into(),
        AnyOutgoingRequest::SignatureUpload(_) => "signatureUpload".into(),
        AnyOutgoingRequest::RoomMessage(m) => {
            format!("roomMessage({})", ruma::events::MessageLikeEventContent::event_type(m.content.as_ref()))
        }
    }
}


#[cfg(test)]
mod removal_tests {
    use ::core::prelude::v1::test;

    use super::{forget_store_passphrase, keychain};

    #[test]
    fn forgetting_removes_the_passphrase_under_both_folder_names() {
        let tmp = std::env::temp_dir().join(format!("birdsong-forget-{}", uuid::Uuid::new_v4().simple()));
        let new = tmp.join("Birdsong/crypto/acct");
        let old = tmp.join("Omnibox/crypto/acct");
        let (new_key, old_key) = (new.to_string_lossy().into_owned(), old.to_string_lossy().into_owned());
        assert!(keychain::set(&new_key, "p1"));
        assert!(keychain::set(&old_key, "p1"));
        forget_store_passphrase(&new);
        assert!(keychain::get(&new_key).is_none());
        assert!(keychain::get(&old_key).is_none());
    }
}
