use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use birdsong_core::secrets::{self, Purpose};
use birdsong_core::{Account, Attachment, ConnectorState, Context, Conversation, IncomingMessage, MailEnvelope, Message};
use parking_lot::Mutex;
use reqwest::Method;
use serde_json::{Value, json};
use url::Url;

use crate::crypto::{self, Crypto, ImportResult, SyncSlice};
use crate::naming::{self, ENCRYPTED_PLACEHOLDER, INCREMENTAL_SYNC_FILTER, INITIAL_SYNC_FILTER, localpart, str_field};
use crate::transport::{Http, MatrixError, escape, is_not_found, matrix_error};
use crate::{avatars, cryptolog, media, readstate, ssss};

/// Most /messages pages fetched to close one room's gap per sync.
const MAX_GAP_PAGES: usize = 10;
/// Events per /messages page when closing a gap.
const GAP_PAGE: &str = "100";
/// Events read from a room Birdsong holds no history for (a room just joined).
/// Older history is not paged in, and what is read arrives already read.
const NEW_ROOM_PAGE: &str = "50";
/// Most kept relations applied per pass once their targets are stored.
const READY_RELATIONS: i64 = 500;
const GAP_FILTER: &str = r#"{"lazy_load_members":true}"#;

fn clear_olm_sessions(db: &Path) -> anyhow::Result<usize> {
    let c = rusqlite::Connection::open(db)?;
    c.busy_timeout(Duration::from_secs(5))?;
    let has_table: bool = c.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='session')", [], |r| r.get(0))?;
    if !has_table {
        anyhow::bail!("crypto store has no session table (schema changed)");
    }
    Ok(c.execute("DELETE FROM session", [])?)
}

pub mod keys {
    pub const SINCE: &str = "since";
    pub const OLM_RESET: &str = "olmreset1";
    pub const OLM_RESET_MARKER: &str = "olmreset1.done";
    pub const SELF_SIGNED: &str = "selfsigned1";
    pub const BACKUP_BODY_FIX: &str = "backupbodyfix1";
    pub const BACKUP_VERSION: &str = "backup_version";
    pub const BACKUP_CREDENTIALS_FILE: &str = "backup-credentials.json";
    pub const DEVICE_ID_FILE: &str = "device-id";
    pub const ROOM_NAME_BACKOFF: &str = "roomname.backoff";
    /// Rooms whose gap fill stopped at the page cap: room id to `/messages` tokens to resume from.
    pub const GAPS: &str = "gaps";
    /// Where the Swift app (bundle id com.omnibox.app) saved each Matrix account's device id. Read-only fallback;
    /// the Rust app keeps device ids in files, so this domain never follows the bundle id.
    pub const LEGACY_PREFS_DOMAIN: &str = "com.omnibox.app";

    pub fn encrypted(room_id: &str) -> String {
        format!("enc.{room_id}")
    }

    pub fn share_fix(room_id: &str) -> String {
        format!("sharefix1.{room_id}")
    }

    pub fn device_default(account_id: &str) -> String {
        format!("matrix.device.{account_id}")
    }
}

pub fn crypto_dir(account_id: &str) -> PathBuf {
    birdsong_core::paths::support_dir().join("crypto").join(account_id)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RoomState {
    pub name: Option<String>,
    pub canonical_alias: Option<String>,
    pub members: HashMap<String, String>,
    pub member_avatars: HashMap<String, String>,
    pub heroes: Vec<String>,
    pub is_encrypted: bool,
    pub last_event_id: Option<String>,
    pub title: Option<String>,
}

#[derive(Debug, Default)]
struct Directory {
    direct_rooms: HashSet<String>,
    direct_partners: HashMap<String, String>,
    resolved_profiles: HashMap<String, String>,
    profiles_fetched: HashSet<String>,
    unresolved: BTreeSet<String>,
}

#[derive(Debug, Clone)]
struct Reaction {
    event_id: Option<String>,
    key: String,
}

#[derive(Debug, Default)]
struct State {
    rooms: HashMap<String, RoomState>,
    dir: Directory,
    room_name_backoff: Option<HashMap<String, (u32, i64)>>,
    backup_fetch_attempted: HashMap<String, Instant>,
    reactions: HashMap<String, Vec<Reaction>>,
    reaction_targets: HashMap<String, (String, String)>,
    joined: HashMap<String, Vec<String>>,
    member_epoch: u64,
}

impl Directory {
    fn title(&mut self, me: &str, room_id: &str, room: &RoomState) -> String {
        if let Some(n) = room.name.as_deref().filter(|n| !n.is_empty()) {
            return n.to_string();
        }
        if let Some(a) = room.canonical_alias.as_deref().filter(|a| !a.is_empty()) {
            return a.to_string();
        }
        let mut others: Vec<String> = if room.heroes.is_empty() {
            room.members.keys().filter(|m| *m != me).cloned().collect()
        } else {
            room.heroes.iter().filter(|m| *m != me).cloned().collect()
        };
        others.sort();
        if others.is_empty()
            && let Some(p) = self.direct_partners.get(room_id)
        {
            others = vec![p.clone()];
        }
        if others.is_empty() {
            return if self.direct_rooms.contains(room_id) { "Empty conversation".into() } else { room_id.into() };
        }
        let mut names = HashMap::new();
        for u in &others {
            match room.members.get(u).or_else(|| self.resolved_profiles.get(u)) {
                Some(n) => {
                    names.insert(u.clone(), n.clone());
                }
                None if !self.profiles_fetched.contains(u) => {
                    self.unresolved.insert(u.clone());
                }
                None => {}
            }
        }
        naming::describe_members(&others, &names)
    }
}

enum Effect {
    Cursor(String, String),
    Avatar(String, String),
}

fn absorb(event: &Value, room: &mut RoomState, room_id: &str, effects: &mut Vec<Effect>) {
    let Some(kind) = str_field(event, "type") else { return };
    let empty = json!({});
    let content = event.get("content").filter(|c| c.is_object()).unwrap_or(&empty);
    match kind {
        "m.room.name" => {
            room.name = str_field(content, "name").filter(|n| !n.is_empty()).map(str::to_string);
        }
        "m.room.canonical_alias" => room.canonical_alias = str_field(content, "alias").map(str::to_string),
        "m.room.encryption" => {
            room.is_encrypted = true;
            effects.push(Effect::Cursor(keys::encrypted(room_id), "1".into()));
        }
        "m.room.avatar" => {
            if let Some(u) = str_field(content, "url") {
                effects.push(Effect::Avatar(room_id.to_string(), u.to_string()));
            }
        }
        "m.room.member" => {
            let Some(user) = str_field(event, "state_key") else { return };
            if str_field(content, "membership") == Some("join") {
                let name = str_field(content, "displayname").map_or_else(|| localpart(user).to_string(), str::to_string);
                room.members.insert(user.to_string(), name);
                if let Some(a) = str_field(content, "avatar_url") {
                    room.member_avatars.insert(user.to_string(), a.to_string());
                    effects.push(Effect::Avatar(user.to_string(), a.to_string()));
                }
            } else {
                room.members.remove(user);
            }
        }
        _ => {}
    }
}

struct Sink<'a> {
    ctx: &'a Context,
    batch: Vec<IncomingMessage>,
    /// First save failure. While set, the caller must not advance its sync cursor.
    error: Option<anyhow::Error>,
}

impl<'a> Sink<'a> {
    fn new(ctx: &'a Context) -> Self {
        Self { ctx, batch: Vec::new(), error: None }
    }

    /// Flushes what is left and reports whether every batch was saved.
    fn finish(&mut self) -> anyhow::Result<()> {
        self.flush();
        match self.error.take() {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    fn deliver(&mut self, m: IncomingMessage) {
        self.batch.push(m);
        if self.batch.len() >= 200 {
            self.flush();
        }
    }

    fn flush(&mut self) {
        if !self.batch.is_empty() {
            if let Err(e) = self.ctx.try_deliver_batch(&self.batch)
                && self.error.is_none()
            {
                self.error = Some(e);
            }
            self.batch.clear();
        }
    }

    fn amend(&mut self, id: &str, body: &str) {
        self.flush();
        self.ctx.amend(id, body);
    }

    fn redact(&mut self, id: &str) {
        self.flush();
        self.ctx.redact(id);
    }

    fn stored_sender(&mut self, external_id: &str) -> Option<String> {
        self.flush();
        let id = birdsong_core::Store::identifier(&[&self.ctx.account_id, external_id]);
        let m = self.ctx.store.message(&id).ok().flatten()?;
        (m.account_id == self.ctx.account_id && m.external_id == external_id).then_some(m.sender_handle)
    }

    /// True when `external_id` is stored as a locked placeholder.
    fn is_locked(&self, external_id: &str) -> bool {
        let id = birdsong_core::Store::identifier(&[&self.ctx.account_id, external_id]);
        self.ctx.store.message(&id).ok().flatten().is_some_and(|m| m.body == ENCRYPTED_PLACEHOLDER)
    }

    fn react(&mut self, id: &str, keys: &[String]) {
        self.flush();
        self.ctx.react(id, keys);
    }

    fn rename(&mut self, room: &str, title: &str) {
        self.flush();
        self.ctx.rename(room, title);
    }
}

impl Drop for Sink<'_> {
    fn drop(&mut self) {
        self.flush();
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupCredentials {
    pub seed: String,
    pub version: String,
}

pub struct MatrixConnector {
    inner: Arc<Inner>,
}

struct Inner {
    account: Account,
    account_id: String,
    http: Arc<Http>,
    crypto_dir: PathBuf,
    state: Mutex<State>,
    crypto: Mutex<Option<Arc<Crypto>>>,
    ctx: Mutex<Option<Context>>,
    device_id: Mutex<Option<String>>,
    resyncs: AtomicU64,
    last_full_retry: Mutex<Option<Instant>>,
    retry_passes: AtomicU64,
}

impl MatrixConnector {
    pub fn new(account: Account, homeserver: Url, account_id: &str) -> Self {
        Self::with_crypto_dir(account, homeserver, account_id, crypto_dir(account_id))
    }

    pub fn with_crypto_dir(account: Account, homeserver: Url, account_id: &str, dir: PathBuf) -> Self {
        let token = secrets::get_for(account_id, Purpose::MatrixToken);
        Self {
            inner: Arc::new(Inner {
                account,
                account_id: account_id.to_string(),
                http: Arc::new(Http::new(homeserver, token)),
                crypto_dir: dir,
                state: Mutex::new(State::default()),
                crypto: Mutex::new(None),
                ctx: Mutex::new(None),
                device_id: Mutex::new(None),
                resyncs: AtomicU64::new(0),
                last_full_retry: Mutex::new(None),
                retry_passes: AtomicU64::new(0),
            }),
        }
    }

    #[cfg(test)]
    pub(crate) fn retry_passes(&self) -> u64 {
        self.inner.retry_passes.load(Ordering::SeqCst)
    }

    #[cfg(test)]
    pub(crate) async fn sync_for_tests(&self, ctx: &Context) -> anyhow::Result<()> {
        self.inner.set_ctx(ctx);
        self.inner.sync_once(ctx).await
    }

    #[cfg(test)]
    pub(crate) async fn unlock_or_resync_for_tests(&self, ctx: &Context) {
        self.inner.set_ctx(ctx);
        self.inner.unlock_or_resync().await;
    }

    #[cfg(test)]
    pub(crate) async fn resolve_room_names_for_tests(&self, ctx: &Context) {
        self.inner.set_ctx(ctx);
        self.inner.resolve_room_names(ctx).await;
    }

    #[cfg(test)]
    pub(crate) async fn reset_olm_sessions_once(&self, ctx: &Context) {
        self.inner.run_olm_reset(ctx).await;
    }

    pub fn homeserver(&self) -> &Url {
        &self.inner.http.homeserver
    }

    pub fn crypto_directory(&self) -> &Path {
        &self.inner.crypto_dir
    }

    pub fn encryption_running(&self) -> bool {
        self.inner.crypto.lock().is_some()
    }

    pub async fn import_room_keys(&self, file_contents: String, passphrase: String) -> anyhow::Result<ImportResult> {
        let crypto = self.inner.crypto().ok_or_else(|| MatrixError::new("encryption is not running for this account"))?;
        let r = crypto.import_room_keys(file_contents, passphrase).await?;
        cryptolog::write(&format!("imported {}/{} room keys", r.imported, r.total));
        self.inner.unlock_or_resync().await;
        Ok(r)
    }

    pub async fn restore_from_recovery(&self, input: &str) -> anyhow::Result<ImportResult> {
        self.inner.restore_from_recovery(input).await
    }

    pub async fn retry_pending_decryption(&self) -> usize {
        self.inner.retry_pending_decryption().await
    }

    pub async fn media_path(&self, attachment: &Attachment) -> anyhow::Result<PathBuf> {
        let token = self.inner.http.token();
        media::fetch_with(attachment, token.as_deref()).await
    }

    pub fn last_event_id(&self, room_id: &str) -> Option<String> {
        self.inner.state.lock().rooms.get(room_id).and_then(|r| r.last_event_id.clone())
    }

    pub fn room(&self, room_id: &str) -> Option<RoomState> {
        self.inner.state.lock().rooms.get(room_id).cloned()
    }

    pub async fn process_sync(&self, ctx: &Context, json: &Value) {
        self.inner.set_ctx(ctx);
        self.inner.absorb_account_data(json);
        self.inner.process(ctx, json).await;
    }
}

#[async_trait]
impl birdsong_core::Connector for MatrixConnector {
    fn account(&self) -> &Account {
        &self.inner.account
    }

    async fn run(&self, ctx: Context) -> anyhow::Result<()> {
        self.inner.set_ctx(&ctx);
        let mut attempt: u32 = 0;
        loop {
            let Err(e) = self.inner.session(&ctx, &mut attempt).await else { continue };
            if let Some(wait) = matrix_error(&e).and_then(|m| m.retry_after_ms) {
                tokio::time::sleep(Duration::from_millis(wait.min(300_000))).await;
                continue;
            }
            ctx.status(ConnectorState::Error, Some(describe(&e)));
            attempt = attempt.saturating_add(1);
            if matrix_error(&e).is_some_and(MatrixError::is_auth_failure) && self.inner.stored_password().is_some() {
                secrets::delete(&secrets::key(&self.inner.account_id, Purpose::MatrixToken));
                self.inner.http.set_token(None);
            }
            let delay = 2u64.pow(attempt.min(6)).min(60);
            tokio::time::sleep(Duration::from_secs(delay)).await;
        }
    }

    async fn send(&self, conversation: &Conversation, body: &str, _envelope: Option<&MailEnvelope>) -> anyhow::Result<()> {
        self.inner.send(&conversation.external_id, body, None).await
    }

    async fn reply(&self, conversation: &Conversation, body: &str, to: &Message) -> anyhow::Result<()> {
        self.inner.send(&conversation.external_id, body, Some(&to.external_id)).await
    }

    fn threads_replies(&self) -> bool {
        true
    }

    async fn mark_read(&self, conversation: &Conversation) -> anyhow::Result<()> {
        let room = &conversation.external_id;
        let Some(event) = self.last_event_id(room) else { return Ok(()) };
        let path = format!("/_matrix/client/v3/rooms/{}/receipt/m.read/{}", escape(room), escape(&event));
        self.inner.http.request(Method::POST, &path, &[], Some(&json!({}))).await?;
        Ok(())
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

fn describe(e: &anyhow::Error) -> String {
    matrix_error(e).map_or_else(|| format!("{e:#}"), |m| m.message.clone())
}

fn read_prefs_device(account_id: &str) -> Option<String> {
    let path = dirs::home_dir()?.join("Library/Preferences").join(format!("{}.plist", keys::LEGACY_PREFS_DOMAIN));
    let value = plist::Value::from_file(path).ok()?;
    value
        .as_dictionary()?
        .get(&keys::device_default(account_id))?
        .as_string()
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub fn load_backup_credentials_file(dir: &Path) -> Option<BackupCredentials> {
    let path = dir.join(keys::BACKUP_CREDENTIALS_FILE);
    let data = std::fs::read(&path).ok()?;
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    let v: Value = serde_json::from_slice(&data).ok()?;
    Some(BackupCredentials { seed: str_field(&v, "seed")?.to_string(), version: str_field(&v, "version")?.to_string() })
}

pub fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("tmp");
    {
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
    }
    std::fs::rename(tmp, path)
}

impl Inner {
    fn me(&self) -> &str {
        &self.account.self_handle
    }

    fn set_ctx(&self, ctx: &Context) {
        *self.ctx.lock() = Some(ctx.clone());
    }

    fn ctx(&self) -> Option<Context> {
        self.ctx.lock().clone()
    }

    fn crypto(&self) -> Option<Arc<Crypto>> {
        self.crypto.lock().clone()
    }

    fn cursor(&self, key: &str) -> Option<String> {
        self.ctx().and_then(|c| c.cursor(key))
    }

    fn set_cursor(&self, key: &str, value: &str) {
        if let Some(c) = self.ctx() {
            c.set_cursor(key, value);
        }
    }

    fn stored_password(&self) -> Option<String> {
        secrets::get_for(&self.account_id, Purpose::Matrix)
    }

    fn register_avatar(&self, handle: &str, mxc: &str) {
        if let Some(u) = crate::transport::thumbnail_url(mxc, &self.http.homeserver) {
            avatars::register(handle, u.as_str(), self.http.token().as_deref());
        }
    }

    fn apply(&self, effects: Vec<Effect>) {
        for e in effects {
            match e {
                Effect::Cursor(k, v) => self.set_cursor(&k, &v),
                Effect::Avatar(h, m) => self.register_avatar(&h, &m),
            }
        }
    }

    async fn session(&self, ctx: &Context, attempt: &mut u32) -> anyhow::Result<()> {
        ctx.status(ConnectorState::Connecting, None);
        self.ensure_device().await;
        if self.http.token().is_none() || self.device_id.lock().is_none() {
            self.login().await?;
        }
        self.start_crypto(ctx).await?;
        if let (Some(token), Some(host)) = (self.http.token(), self.http.homeserver.host_str()) {
            media::set_token(host, &token);
        }
        ctx.status(ConnectorState::Live, None);
        loop {
            self.sync_once(ctx).await?;
            *attempt = 0;
        }
    }

    async fn ensure_device(&self) {
        if self.device_id.lock().is_some() {
            return;
        }
        let file = self.crypto_dir.join(keys::DEVICE_ID_FILE);
        let mut found = std::fs::read_to_string(&file).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        if found.is_none() {
            found = read_prefs_device(&self.account_id);
        }
        if found.is_none() {
            found = crypto::store_device_id(&self.crypto_dir).await;
        }
        if found.is_none() && self.http.token().is_some() {
            found = self
                .http
                .get("/_matrix/client/v3/account/whoami", &[])
                .await
                .ok()
                .and_then(|m| m.get("device_id").and_then(Value::as_str).map(str::to_string));
        }
        if let Some(d) = found {
            self.remember_device(&d);
        }
    }

    fn remember_device(&self, device: &str) {
        *self.device_id.lock() = Some(device.to_string());
        let file = self.crypto_dir.join(keys::DEVICE_ID_FILE);
        if std::fs::read_to_string(&file).ok().as_deref().map(str::trim) != Some(device) {
            let _ = write_private(&file, device.as_bytes());
        }
    }

    async fn login(&self) -> anyhow::Result<()> {
        let password = self.stored_password().ok_or_else(|| {
            MatrixError::new(format!("{} is not signed in — open Accounts and reconnect", self.account.label))
        })?;
        let device = self.device_id.lock().clone();
        let body = crate::setup::login_body(self.me(), &password, device.as_deref());
        let json = self.http.request(Method::POST, "/_matrix/client/v3/login", &[], Some(&body)).await?;
        let token = json
            .get("access_token")
            .and_then(Value::as_str)
            .ok_or_else(|| MatrixError::new("login response had no access token"))?;
        self.http.set_token(Some(token.to_string()));
        let _ = secrets::set(&secrets::key(&self.account_id, Purpose::MatrixToken), token);
        if let Some(d) = json.get("device_id").and_then(Value::as_str) {
            if device.as_deref().is_some_and(|old| old != d) {
                cryptolog::write(&format!("login moved to a new device {d}"));
                *self.crypto.lock() = None;
            }
            self.remember_device(d);
        }
        Ok(())
    }

    async fn start_crypto(&self, ctx: &Context) -> anyhow::Result<()> {
        if self.crypto.lock().is_some() {
            return Ok(());
        }
        let Some(device) = self.device_id.lock().clone() else {
            cryptolog::write("NO DEVICE ID — encryption cannot start");
            return Ok(());
        };
        self.run_olm_reset(ctx).await;
        let crypto = Arc::new(Crypto::open(self.me(), &device, &self.crypto_dir, self.http.clone()).await?);
        *self.crypto.lock() = Some(crypto.clone());
        if let Some(creds) = self.load_backup_credentials() {
            let needs_signature = ctx.cursor(keys::SELF_SIGNED).is_none();
            let reset_first = ctx.cursor(keys::BACKUP_BODY_FIX).is_none();
            let ctx = ctx.clone();
            tokio::spawn(async move {
                if crypto.enable_backup_uploads(&creds.seed, &creds.version, reset_first).await && reset_first {
                    ctx.set_cursor(keys::BACKUP_BODY_FIX, "1");
                }
                if needs_signature && crypto.self_sign_device().await {
                    ctx.set_cursor(keys::SELF_SIGNED, "1");
                }
                crypto.upload_pending_backup().await;
            });
        } else {
            cryptolog::write("no backup credentials on hand — run recovery to enable uploads");
        }
        Ok(())
    }

    /// One-time clear of Olm sessions created by the old broken to-device path
    /// (see commit 127a4a6). The SDK has no API to delete Olm sessions, so this
    /// edits its table directly, but only once per crypto store: the marker lives
    /// inside the crypto directory so removing and re-adding the account (which
    /// drops sync_state) cannot wipe healthy sessions again. A store that
    /// already ran it under the old `olmreset1` cursor just gets the marker.
    async fn run_olm_reset(&self, ctx: &Context) {
        let marker = self.crypto_dir.join(keys::OLM_RESET_MARKER);
        if marker.exists() {
            return;
        }
        let db = self.crypto_dir.join(crypto::STORE_FILE);
        if ctx.cursor(keys::OLM_RESET).is_none() && db.is_file() {
            let cleared = tokio::task::spawn_blocking(move || clear_olm_sessions(&db)).await;
            match cleared {
                Ok(Ok(n)) => cryptolog::write(&format!("cleared {n} stale Olm sessions for re-establishment")),
                Ok(Err(e)) => cryptolog::write(&format!("skipped Olm session reset: {e}")),
                Err(e) => cryptolog::write(&format!("skipped Olm session reset: {e}")),
            }
        }
        if std::fs::create_dir_all(&self.crypto_dir).is_ok() && write_private(&marker, b"1").is_ok() {
            ctx.set_cursor(keys::OLM_RESET, "1");
        }
    }

    fn save_backup_credentials(&self, seed: &str, version: &str) {
        self.set_cursor(keys::BACKUP_VERSION, version);
        if let Ok(data) = serde_json::to_vec(&json!({ "seed": seed, "version": version })) {
            let _ = write_private(&self.crypto_dir.join(keys::BACKUP_CREDENTIALS_FILE), &data);
        }
        let _ = secrets::set(&secrets::key(&self.account_id, Purpose::BackupKey), seed);
    }

    fn load_backup_credentials(&self) -> Option<BackupCredentials> {
        if let Some(c) = load_backup_credentials_file(&self.crypto_dir) {
            return Some(c);
        }
        let seed = secrets::get_for(&self.account_id, Purpose::BackupKey)?;
        let version = self.cursor(keys::BACKUP_VERSION)?;
        self.save_backup_credentials(&seed, &version);
        Some(BackupCredentials { seed, version })
    }

    async fn sync_once(&self, ctx: &Context) -> anyhow::Result<()> {
        let generation = self.resyncs.load(Ordering::SeqCst);
        let since = ctx.cursor(keys::SINCE).filter(|s| !s.is_empty());
        let query: Vec<(&str, &str)> = match &since {
            Some(s) => vec![("timeout", "30000"), ("since", s.as_str()), ("filter", INCREMENTAL_SYNC_FILTER)],
            None => vec![("timeout", "30000"), ("filter", INITIAL_SYNC_FILTER)],
        };
        let json = Value::Object(self.http.get("/_matrix/client/v3/sync", &query).await?);
        self.absorb_account_data(&json);
        if let Some(crypto) = self.crypto() {
            let slice = SyncSlice::from_sync(&json);
            let to_device = slice.to_device_events.len();
            let keys = crypto.receive(slice).await;
            if !keys.is_empty() {
                self.retry_pending(Some(&keys)).await;
            } else if to_device > 0 && self.full_retry_due() {
                self.retry_pending(None).await;
            }
        }
        // Gaps left open by an earlier sync go first; one this sync opens waits for the next.
        self.resume_gaps(ctx).await;
        self.process_inner(ctx, &json, since.is_some()).await?;
        if let Some(next) = str_field(&json, "next_batch")
            && self.resyncs.load(Ordering::SeqCst) == generation
        {
            ctx.set_cursor(keys::SINCE, next);
        }
        self.resolve_sender_names(ctx).await;
        self.resolve_room_names(ctx).await;
        Ok(())
    }

    fn absorb_account_data(&self, json: &Value) {
        let Some(events) = json.get("account_data").and_then(|a| a.get("events")).and_then(Value::as_array) else {
            return;
        };
        let mut st = self.state.lock();
        for event in events {
            if str_field(event, "type") != Some("m.direct") {
                continue;
            }
            let Some(content) = event.get("content").and_then(Value::as_object) else { continue };
            st.dir.direct_rooms.clear();
            st.dir.direct_partners.clear();
            for (user, rooms) in content {
                for room in rooms.as_array().into_iter().flatten().filter_map(Value::as_str) {
                    st.dir.direct_rooms.insert(room.to_string());
                    st.dir.direct_partners.insert(room.to_string(), user.clone());
                }
            }
        }
    }

    async fn process(&self, ctx: &Context, json: &Value) {
        let _ = self.process_inner(ctx, json, false).await;
    }

    /// Handles one sync response. With `backfill`, rooms whose timeline was cut
    /// short (`limited`) are back-filled first. Errors mean something was not
    /// saved and the caller must keep its `since` token.
    async fn process_inner(&self, ctx: &Context, json: &Value, backfill: bool) -> anyhow::Result<()> {
        let Some(rooms) = json.get("rooms") else { return Ok(()) };
        let mut sink = Sink::new(ctx);
        let mut failure = None;
        if let Some(join) = rooms.get("join").and_then(Value::as_object) {
            for (room_id, room) in join {
                if room.is_object()
                    && let Err(e) = self.process_joined(&mut sink, room_id, room, backfill).await
                {
                    failure.get_or_insert(e);
                }
            }
        }
        self.apply_ready_relations(&mut sink);
        sink.finish()?;
        if let Some(e) = failure {
            return Err(e);
        }
        if let Some(leave) = rooms.get("leave").and_then(Value::as_object) {
            let mut st = self.state.lock();
            for room_id in leave.keys() {
                st.rooms.remove(room_id);
                st.joined.remove(room_id);
            }
        }
        Ok(())
    }

    /// Pages backwards from `prev_batch` until it reaches a message we already
    /// hold, the room start, or `MAX_GAP_PAGES`. Returns events oldest first, and
    /// the token to go on from when the page cap cut the fill short.
    async fn fetch_gap(&self, ctx: &Context, room_id: &str, prev_batch: &str) -> anyhow::Result<(Vec<Value>, Option<String>)> {
        self.fetch_pages(ctx, room_id, prev_batch, MAX_GAP_PAGES, GAP_PAGE).await
    }

    /// `fetch_gap` with the page count and page size spelled out. The token to go
    /// on from is returned only when `max_pages` cut the read short.
    async fn fetch_pages(
        &self,
        ctx: &Context,
        room_id: &str,
        prev_batch: &str,
        max_pages: usize,
        limit: &str,
    ) -> anyhow::Result<(Vec<Value>, Option<String>)> {
        let path = format!("/_matrix/client/v3/rooms/{}/messages", escape(room_id));
        let mut token = prev_batch.to_string();
        let mut newest_first: Vec<Value> = Vec::new();
        let mut resume = None;
        'pages: for page_no in 0..max_pages {
            let query = [("dir", "b"), ("from", token.as_str()), ("limit", limit), ("filter", GAP_FILTER)];
            let page = Value::Object(self.http.get(&path, &query).await?);
            let chunk = page.get("chunk").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
            for event in chunk {
                let known = str_field(event, "event_id").is_some_and(|id| {
                    let key = birdsong_core::Store::identifier(&[&self.account_id, id]);
                    ctx.store.message(&key).ok().flatten().is_some()
                });
                if known {
                    break 'pages;
                }
                newest_first.push(event.clone());
            }
            match str_field(&page, "end") {
                Some(end) if !chunk.is_empty() && end != token => {
                    token = end.to_string();
                    if page_no + 1 == max_pages {
                        resume = Some(token.clone());
                    }
                }
                _ => break,
            }
        }
        newest_first.reverse();
        Ok((newest_first, resume))
    }

    fn load_gaps(ctx: &Context) -> HashMap<String, Vec<String>> {
        ctx.cursor(keys::GAPS).and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default()
    }

    fn save_gaps(ctx: &Context, gaps: &HashMap<String, Vec<String>>) {
        ctx.set_cursor(keys::GAPS, &serde_json::to_string(gaps).unwrap_or_default());
    }

    fn remember_gap(ctx: &Context, room_id: &str, token: String) {
        let mut gaps = Self::load_gaps(ctx);
        let tokens = gaps.entry(room_id.to_string()).or_default();
        if !tokens.contains(&token) {
            tokens.push(token);
        }
        Self::save_gaps(ctx, &gaps);
    }

    /// Continues gap fills that stopped at the page cap, so a long gap closes over
    /// several syncs instead of losing its middle.
    async fn resume_gaps(&self, ctx: &Context) {
        let gaps = Self::load_gaps(ctx);
        if gaps.is_empty() {
            return;
        }
        let mut left: HashMap<String, Vec<String>> = HashMap::new();
        let mut sink = Sink::new(ctx);
        for (room_id, tokens) in gaps {
            for token in tokens {
                match self.fetch_gap(ctx, &room_id, &token).await {
                    Ok((events, resume)) => {
                        for event in &events {
                            self.handle(&mut sink, event, &room_id).await;
                        }
                        left.entry(room_id.clone()).or_default().extend(resume);
                    }
                    Err(e) if matrix_error(&e).is_some_and(|m| matches!(m.status, 403 | 404)) => {}
                    Err(_) => left.entry(room_id.clone()).or_default().push(token),
                }
            }
        }
        self.apply_ready_relations(&mut sink);
        // A failed save keeps the old tokens, so the same pages are read again.
        if sink.finish().is_ok() {
            left.retain(|_, t| !t.is_empty());
            Self::save_gaps(ctx, &left);
        }
    }

    /// When the user last read this room on any device, from their own read
    /// receipt or `m.fully_read` marker in this sync response.
    fn read_marker(&self, ctx: &Context, room: &Value) -> Option<birdsong_core::Millis> {
        let me = self.me();
        let sent_at = |event_id: &str| {
            let id = birdsong_core::Store::identifier(&[&self.account_id, event_id]);
            ctx.store.message(&id).ok().flatten().map(|m| m.sent_at)
        };
        let mut best: Option<birdsong_core::Millis> = None;
        for e in naming::arr(room.get("ephemeral").unwrap_or(&Value::Null), "events") {
            if str_field(e, "type") != Some("m.receipt") {
                continue;
            }
            let Some(content) = e.get("content").and_then(Value::as_object) else { continue };
            for (event_id, kinds) in content {
                for kind in ["m.read", "m.read.private"] {
                    let Some(r) = kinds.get(kind).and_then(|k| k.get(me)) else { continue };
                    // A receipt on an event we do not store (a reaction, an edit) still dates the read.
                    let at = sent_at(event_id).or_else(|| r.get("ts").and_then(Value::as_i64));
                    best = best.max(at);
                }
            }
        }
        for e in naming::arr(room.get("account_data").unwrap_or(&Value::Null), "events") {
            if str_field(e, "type") == Some("m.fully_read")
                && let Some(event_id) = e.get("content").and_then(|c| str_field(c, "event_id"))
            {
                best = best.max(sent_at(event_id));
            }
        }
        best
    }

    async fn process_joined(&self, sink: &mut Sink<'_>, room_id: &str, room: &Value, backfill: bool) -> anyhow::Result<()> {
        let limited = room.get("timeline").and_then(|t| t.get("limited")).and_then(Value::as_bool).unwrap_or(false);
        let prev_batch = room.get("timeline").and_then(|t| str_field(t, "prev_batch"));
        // A room with no stored history (just joined) gets one short page, not its
        // whole past: gap fills only close gaps after events we already hold.
        let new_room = backfill
            && limited
            && prev_batch.is_some()
            && matches!(sink.ctx.store.conversation_by_external(&self.account_id, room_id), Ok(None));
        let (gap, resume) = match prev_batch {
            Some(prev) if new_room => match self.fetch_pages(sink.ctx, room_id, prev, 1, NEW_ROOM_PAGE).await {
                Ok((events, _)) => (events, None),
                Err(e) if matrix_error(&e).is_some_and(|m| matches!(m.status, 403 | 404)) => (Vec::new(), None),
                Err(e) => return Err(e),
            },
            Some(prev) if backfill && limited => match self.fetch_gap(sink.ctx, room_id, prev).await {
                Ok(g) => g,
                // A room we cannot read history for must not stall every other room.
                Err(e) if matrix_error(&e).is_some_and(|m| matches!(m.status, 403 | 404)) => (Vec::new(), None),
                Err(e) => return Err(e),
            },
            _ => (Vec::new(), None),
        };
        let timeline = naming::arr(room.get("timeline").unwrap_or(&Value::Null), "events");
        let state_events = naming::arr(room.get("state").unwrap_or(&Value::Null), "events");
        let mut effects = Vec::new();
        let rename = {
            let mut st = self.state.lock();
            let mut rs = st.rooms.remove(room_id).unwrap_or_default();
            if let Some(h) = room.get("summary").and_then(|s| s.get("m.heroes")).and_then(Value::as_array) {
                rs.heroes = h.iter().filter_map(Value::as_str).map(str::to_string).collect();
            }
            for e in state_events.iter().chain(timeline) {
                absorb(e, &mut rs, room_id, &mut effects);
            }
            if state_events.iter().chain(timeline).any(|e| str_field(e, "type") == Some("m.room.member")) {
                st.joined.remove(room_id);
                st.member_epoch = st.member_epoch.wrapping_add(1);
            }
            let previous = rs.title.clone();
            let title = st.dir.title(self.me(), room_id, &rs);
            rs.title = Some(title.clone());
            st.rooms.insert(room_id.to_string(), rs);
            previous.filter(|p| *p != title).map(|_| title)
        };
        self.apply(effects);
        if let Some(t) = rename {
            sink.rename(room_id, &t);
        }
        for event in gap.iter().chain(timeline) {
            self.handle(sink, event, room_id).await;
        }
        // History read in for a new room is old news: it arrives read.
        if new_room && let Some(newest) = gap.iter().map(naming::timestamp).max() {
            sink.flush();
            readstate::mark_read_until(sink.ctx, room_id, newest);
        }
        if let Some(token) = resume {
            Self::remember_gap(sink.ctx, room_id, token);
        }
        if let Some(until) = self.read_marker(sink.ctx, room) {
            sink.flush();
            readstate::mark_read_until(sink.ctx, room_id, until);
        }
        Ok(())
    }

    async fn handle(&self, sink: &mut Sink<'_>, event: &Value, room_id: &str) {
        match str_field(event, "type") {
            Some("m.room.redaction") => {
                let target = str_field(event, "redacts")
                    .or_else(|| event.get("content").and_then(|c| str_field(c, "redacts")))
                    .map(str::to_string);
                if let (Some(t), Some(redacter)) = (target, str_field(event, "sender")) {
                    self.redact_reaction(sink, &t, redacter);
                    if sink.stored_sender(&t).as_deref() == Some(redacter) {
                        sink.redact(&t);
                    }
                }
            }
            Some("m.room.encrypted") => self.handle_encrypted(sink, event, room_id).await,
            Some("m.room.message") => self.handle_message(sink, event, room_id),
            Some("m.reaction") => self.handle_reaction(sink, event, room_id),
            _ => {}
        }
    }

    fn placeholder(&self, event: &Value, room_id: &str) -> Option<IncomingMessage> {
        let event_id = str_field(event, "event_id")?;
        let sender = str_field(event, "sender")?;
        let st = self.state.lock();
        let rs = st.rooms.get(room_id);
        let mut participants: Vec<String> = rs.map(|r| r.members.keys().cloned().collect()).unwrap_or_default();
        participants.sort();
        Some(IncomingMessage {
            external_id: event_id.to_string(),
            thread_key: room_id.to_string(),
            thread_title: rs.and_then(|r| r.title.clone()).unwrap_or_else(|| room_id.to_string()),
            participants,
            sender_name: rs.and_then(|r| r.members.get(sender).cloned()).unwrap_or_else(|| localpart(sender).to_string()),
            sender_handle: sender.to_string(),
            sent_at: naming::timestamp(event),
            subject: None,
            body: ENCRYPTED_PLACEHOLDER.to_string(),
            outbound: sender == self.me(),
            read: false,
            attachments: Vec::new(),
            html: None,
        })
    }

    async fn handle_encrypted(&self, sink: &mut Sink<'_>, event: &Value, room_id: &str) {
        let Some(crypto) = self.crypto() else {
            if let Some(p) = self.placeholder(event, room_id) {
                sink.deliver(p);
            }
            return;
        };
        let mut clear = crypto.decrypt(event, room_id).await;
        if clear.is_none() && self.fetch_session_from_backup(event, room_id).await == Some(true) {
            clear = crypto.decrypt(event, room_id).await;
        }
        let Some(mut decrypted) = clear else {
            if let Some(p) = self.placeholder(event, room_id) {
                sink.deliver(p);
                if let (Some(ctx), Some(id)) = (self.ctx(), str_field(event, "event_id")) {
                    let _ = ctx.store.remember_undecrypted(&self.account_id, id, room_id, &event.to_string());
                }
            }
            return;
        };
        with_envelope(&mut decrypted, event);
        // A re-sync delivers events stored earlier as locked placeholders; fill those in.
        if self.apply_decrypted(sink, &decrypted, room_id)
            && let Some(id) = str_field(event, "event_id")
        {
            let _ = sink.ctx.store.clear_pending_decryption(&self.account_id, id);
        }
    }

    /// Applies a decrypted event the way a clear one is applied: a message is
    /// stored, an edit changes its target, a reaction joins its target's list.
    /// When the event was stored earlier as a locked placeholder, the placeholder
    /// takes the text (a plain message) or goes away (a reaction, an edit or any
    /// other event, which are not messages of their own). Returns whether a
    /// placeholder was resolved.
    fn apply_decrypted(&self, sink: &mut Sink<'_>, clear: &Value, room_id: &str) -> bool {
        let event_id = str_field(clear, "event_id");
        let locked = event_id.is_some_and(|id| sink.is_locked(id));
        let kind = str_field(clear, "type");
        let is_edit = clear
            .get("content")
            .and_then(|c| c.get("m.relates_to"))
            .is_some_and(|r| str_field(r, "rel_type") == Some("m.replace"));
        match (kind, event_id) {
            (Some("m.room.message"), Some(id)) if locked && !is_edit => {
                if let Some(body) = self.render_clear(clear, str_field(clear, "sender"), room_id) {
                    sink.amend(id, &body);
                }
                return true;
            }
            (_, Some(id)) if locked => sink.redact(id),
            _ => {}
        }
        match kind {
            Some("m.room.message") => self.handle_message(sink, clear, room_id),
            Some("m.reaction") => self.handle_reaction(sink, clear, room_id),
            _ => {}
        }
        locked
    }

    /// Keeps a reaction or edit whose target is not stored yet; it is applied
    /// once the target arrives (see `apply_ready_relations`).
    fn defer_relation(&self, sink: &Sink<'_>, event: &Value, target: &str, room_id: &str) {
        let Some(id) = str_field(event, "event_id") else { return };
        if let Err(e) = sink.ctx.store.remember_relation(&self.account_id, id, target, room_id, &event.to_string()) {
            tracing::warn!("could not keep a relation for later: {e}");
        }
    }

    /// Applies kept relations whose targets are now stored.
    fn apply_ready_relations(&self, sink: &mut Sink<'_>) {
        sink.flush();
        let Ok(ready) = sink.ctx.store.ready_relations(&self.account_id, READY_RELATIONS) else { return };
        for (id, room_id, json) in ready {
            let _ = sink.ctx.store.clear_relation(&self.account_id, &id);
            let Ok(event) = serde_json::from_str::<Value>(&json) else { continue };
            match str_field(&event, "type") {
                Some("m.room.message") => self.handle_message(sink, &event, &room_id),
                Some("m.reaction") => self.handle_reaction(sink, &event, &room_id),
                _ => {}
            }
        }
    }

    fn handle_message(&self, sink: &mut Sink<'_>, event: &Value, room_id: &str) {
        let Some(content) = event.get("content").filter(|c| c.is_object()) else { return };
        if let Some(rel) = content.get("m.relates_to")
            && str_field(rel, "rel_type") == Some("m.replace")
            && let Some(target) = str_field(rel, "event_id")
        {
            let replacement = content.get("m.new_content");
            let original = sink.stored_sender(target);
            if original.is_none() {
                self.defer_relation(sink, event, target, room_id);
                return;
            }
            if let Some(body) = replacement.and_then(|r| str_field(r, "body"))
                && let Some(editor) = str_field(event, "sender")
                && original.as_deref() == Some(editor)
            {
                let rendered = {
                    let st = self.state.lock();
                    naming::render(
                        replacement.and_then(|r| str_field(r, "msgtype")),
                        body,
                        str_field(event, "sender"),
                        st.rooms.get(room_id).map(|r| &r.members),
                    )
                };
                sink.amend(target, &rendered);
            }
            return;
        }
        if let Some(m) = self.convert(event, room_id) {
            sink.deliver(m);
        }
    }

    fn convert(&self, event: &Value, room_id: &str) -> Option<IncomingMessage> {
        let event_id = str_field(event, "event_id")?;
        let sender = str_field(event, "sender")?;
        let content = event.get("content").filter(|c| c.is_object())?;
        if event.get("unsigned").and_then(|u| u.get("redacted_because")).is_some() {
            return None;
        }
        let raw_body = str_field(content, "body").filter(|b| !b.is_empty())?;
        let msgtype = str_field(content, "msgtype");
        let body = if content.get("m.relates_to").and_then(|r| r.get("m.in_reply_to")).is_some() {
            naming::strip_reply_fallback(raw_body)
        } else {
            raw_body.to_string()
        };
        let attachments = attachments(content, msgtype, raw_body, &self.http.homeserver);
        let me = self.me().to_string();
        let mut st = self.state.lock();
        let st = &mut *st;
        let rs = st.rooms.entry(room_id.to_string()).or_default();
        let known = rs.members.get(sender).cloned().or_else(|| st.dir.resolved_profiles.get(sender).cloned());
        if known.is_none() && !st.dir.profiles_fetched.contains(sender) {
            st.dir.unresolved.insert(sender.to_string());
        }
        let title = match rs.title.clone() {
            Some(t) => t,
            None => st.dir.title(&me, room_id, rs),
        };
        let mut participants: Vec<String> = rs.members.keys().cloned().collect();
        participants.sort();
        let rendered = naming::render(msgtype, &body, Some(sender), Some(&rs.members));
        rs.last_event_id = Some(event_id.to_string());
        Some(IncomingMessage {
            external_id: event_id.to_string(),
            thread_key: room_id.to_string(),
            thread_title: title,
            participants,
            sender_name: known.unwrap_or_else(|| localpart(sender).to_string()),
            sender_handle: sender.to_string(),
            sent_at: naming::timestamp(event),
            subject: None,
            body: rendered,
            outbound: sender == me,
            read: false,
            attachments,
            html: None,
        })
    }

    fn stored_reactions(&self, target: &str) -> Vec<Reaction> {
        let Some(ctx) = self.ctx() else { return Vec::new() };
        let Ok(Some(m)) = ctx.store.message(&birdsong_core::Store::identifier(&[&self.account_id, target])) else {
            return Vec::new();
        };
        m.reactions.into_iter().map(|key| Reaction { event_id: None, key }).collect()
    }

    fn handle_reaction(&self, sink: &mut Sink<'_>, event: &Value, room_id: &str) {
        if event.get("unsigned").and_then(|u| u.get("redacted_because")).is_some() {
            return;
        }
        let Some(rel) = event.get("content").and_then(|c| c.get("m.relates_to")) else { return };
        if str_field(rel, "rel_type") != Some("m.annotation") {
            return;
        }
        let (Some(target), Some(key)) = (str_field(rel, "event_id"), str_field(rel, "key")) else { return };
        if key.is_empty() || key.len() > 256 {
            return;
        }
        if sink.stored_sender(target).is_none() {
            self.defer_relation(sink, event, target, room_id);
            return;
        }
        let reaction_id = str_field(event, "event_id").map(str::to_string);
        let sender = str_field(event, "sender").unwrap_or_default().to_string();
        let seeded = !self.state.lock().reactions.contains_key(target);
        let seed = if seeded { self.stored_reactions(target) } else { Vec::new() };
        let keys = {
            let mut st = self.state.lock();
            let list = st.reactions.entry(target.to_string()).or_insert(seed);
            if reaction_id.as_ref().is_some_and(|r| list.iter().any(|x| x.event_id.as_ref() == Some(r))) {
                return;
            }
            if let Some(pos) = list.iter().position(|x| x.event_id.is_none() && x.key == key) {
                list.remove(pos);
            }
            list.push(Reaction { event_id: reaction_id.clone(), key: key.to_string() });
            let keys = reaction_keys(list);
            if let Some(r) = reaction_id {
                st.reaction_targets.insert(r, (target.to_string(), sender));
            }
            keys
        };
        sink.react(target, &keys);
    }

    fn redact_reaction(&self, sink: &mut Sink<'_>, reaction_id: &str, redacter: &str) {
        let update = {
            let mut st = self.state.lock();
            if st.reaction_targets.get(reaction_id).is_none_or(|(_, sender)| sender != redacter) {
                return;
            }
            let Some((target, _)) = st.reaction_targets.remove(reaction_id) else { return };
            let Some(list) = st.reactions.get_mut(&target) else { return };
            list.retain(|r| r.event_id.as_deref() != Some(reaction_id));
            (target, reaction_keys(list))
        };
        sink.react(&update.0, &update.1);
    }

    async fn fetch_joined_members(&self, room_id: &str) -> Option<Vec<String>> {
        let epoch = self.state.lock().member_epoch;
        let path = format!("/_matrix/client/v3/rooms/{}/joined_members", escape(room_id));
        let resp = self.http.get(&path, &[]).await.ok()?;
        let joined = resp.get("joined").and_then(Value::as_object)?;
        let mut avatars_seen = Vec::new();
        let mut members: Vec<String> = joined.keys().cloned().collect();
        members.sort();
        {
            let mut st = self.state.lock();
            let rs = st.rooms.entry(room_id.to_string()).or_default();
            for (user, profile) in joined {
                let name = str_field(profile, "display_name").map_or_else(|| localpart(user).to_string(), str::to_string);
                rs.members.insert(user.clone(), name);
                if let Some(a) = str_field(profile, "avatar_url") {
                    avatars_seen.push((user.clone(), a.to_string()));
                }
            }
            if st.member_epoch == epoch && !members.is_empty() {
                st.joined.insert(room_id.to_string(), members.clone());
            }
        }
        for (u, a) in avatars_seen {
            self.register_avatar(&u, &a);
        }
        Some(members)
    }

    async fn encryption_members(&self, room_id: &str) -> Vec<String> {
        if let Some(cached) = self.state.lock().joined.get(room_id).cloned() {
            return cached;
        }
        if let Some(full) = self.fetch_joined_members(room_id).await.filter(|m| !m.is_empty()) {
            return full;
        }
        let mut known: Vec<String> =
            self.state.lock().rooms.get(room_id).map(|r| r.members.keys().cloned().collect()).unwrap_or_default();
        known.sort();
        known
    }

    async fn resolve_sender_names(&self, ctx: &Context) {
        let batch: Vec<String> = self.state.lock().dir.unresolved.iter().take(30).cloned().collect();
        if batch.is_empty() {
            return;
        }
        let mut changed = false;
        for user in batch {
            self.state.lock().dir.unresolved.remove(&user);
            let path = format!("/_matrix/client/v3/profile/{}", escape(&user));
            let profile = match self.http.get(&path, &[]).await {
                Ok(p) => p,
                Err(e) if is_not_found(&e) => {
                    self.state.lock().dir.profiles_fetched.insert(user);
                    continue;
                }
                Err(_) => {
                    self.state.lock().dir.unresolved.insert(user);
                    continue;
                }
            };
            self.state.lock().dir.profiles_fetched.insert(user.clone());
            if let Some(a) = profile.get("avatar_url").and_then(Value::as_str) {
                self.register_avatar(&user, a);
            }
            let Some(name) = profile.get("displayname").and_then(Value::as_str).filter(|n| !n.is_empty()) else {
                continue;
            };
            let _ = ctx.store.update_sender_name(&self.account_id, &user, name);
            changed = true;
            let renames = {
                let mut st = self.state.lock();
                let st = &mut *st;
                st.dir.resolved_profiles.insert(user.clone(), name.to_string());
                let mut renames = Vec::new();
                for (room_id, rs) in st.rooms.iter_mut() {
                    let involved = rs.members.contains_key(&user)
                        || rs.heroes.contains(&user)
                        || st.dir.direct_partners.get(room_id) == Some(&user);
                    if !involved {
                        continue;
                    }
                    rs.members.insert(user.clone(), name.to_string());
                    let previous = rs.title.clone();
                    let title = st.dir.title(&self.account.self_handle, room_id, rs);
                    rs.title = Some(title.clone());
                    if previous.as_deref() != Some(title.as_str()) {
                        renames.push((room_id.clone(), title));
                    }
                }
                renames
            };
            for (room, title) in renames {
                ctx.rename(&room, &title);
            }
        }
        if changed {
            ctx.poke();
        }
    }

    async fn resolve_room_names(&self, ctx: &Context) {
        let Ok(rooms) = ctx.store.conversations_needing_title(&self.account_id, 500) else { return };
        let now = birdsong_core::now_millis();
        let mut dirty = {
            let mut st = self.state.lock();
            let backoff = st.room_name_backoff.get_or_insert_with(|| {
                ctx.cursor(keys::ROOM_NAME_BACKOFF).and_then(|v| serde_json::from_str(&v).ok()).unwrap_or_default()
            });
            let before = backoff.len();
            let live: HashSet<&str> = rooms.iter().map(|(r, _)| r.as_str()).collect();
            backoff.retain(|r, _| live.contains(r.as_str()));
            before != backoff.len()
        };
        let mut attempted = 0;
        for (room_id, current) in rooms {
            if attempted >= 12 {
                break;
            }
            {
                let mut st = self.state.lock();
                let backoff = st.room_name_backoff.get_or_insert_with(HashMap::new);
                let tries = match backoff.get(&room_id) {
                    Some((_, next)) if *next > now => continue,
                    Some((tries, _)) => *tries,
                    None => 0,
                };
                backoff.insert(room_id.clone(), (tries.saturating_add(1), now.saturating_add(room_name_delay(tries))));
                dirty = true;
            }
            attempted += 1;
            let path = format!("/_matrix/client/v3/rooms/{}/state/m.room.name", escape(&room_id));
            if let Ok(state) = self.http.get(&path, &[]).await
                && let Some(name) = state.get("name").and_then(Value::as_str).filter(|n| !n.is_empty())
            {
                if name != current {
                    self.state.lock().rooms.entry(room_id.clone()).or_default().name = Some(name.to_string());
                    ctx.rename(&room_id, name);
                }
                continue;
            }
            let unresolved = current.is_empty() || current == room_id || current.starts_with('!');
            if !unresolved {
                continue;
            }
            self.fetch_joined_members(&room_id).await;
            let title = {
                let mut st = self.state.lock();
                let st = &mut *st;
                let rs = st.rooms.get(&room_id).cloned().unwrap_or_default();
                st.dir.title(&self.account.self_handle, &room_id, &rs)
            };
            if title != room_id && !title.is_empty() {
                ctx.rename(&room_id, &title);
            }
        }
        if dirty {
            let saved = self.state.lock().room_name_backoff.as_ref().and_then(|b| serde_json::to_string(b).ok());
            if let Some(v) = saved {
                ctx.set_cursor(keys::ROOM_NAME_BACKOFF, &v);
            }
        }
    }

    async fn is_room_encrypted(&self, room_id: &str) -> bool {
        if self.state.lock().rooms.get(room_id).is_some_and(|r| r.is_encrypted) {
            return true;
        }
        if let Some(v) = self.cursor(&keys::encrypted(room_id)) {
            return v == "1";
        }
        let path = format!("/_matrix/client/v3/rooms/{}/state/m.room.encryption", escape(room_id));
        let encrypted = match self.http.get(&path, &[]).await {
            Ok(_) => true,
            Err(e) if is_not_found(&e) => false,
            Err(_) => return true,
        };
        self.set_cursor(&keys::encrypted(room_id), if encrypted { "1" } else { "0" });
        if encrypted {
            self.state.lock().rooms.entry(room_id.to_string()).or_default().is_encrypted = true;
        }
        encrypted
    }

    async fn send(&self, room_id: &str, body: &str, reply_to: Option<&str>) -> anyhow::Result<()> {
        let txn = format!("omnibox-{}", uuid::Uuid::new_v4().to_string().to_uppercase());
        let mut content = json!({ "msgtype": "m.text", "body": body });
        if let (Some(event), Some(o)) = (reply_to, content.as_object_mut()) {
            o.insert("m.relates_to".into(), json!({ "m.in_reply_to": { "event_id": event } }));
        }
        if self.is_room_encrypted(room_id).await {
            let crypto = self
                .crypto()
                .ok_or_else(|| MatrixError::new("this room is encrypted and encryption is not running yet"))?;
            let members = self.encryption_members(room_id).await;
            if members.is_empty() {
                return Err(MatrixError::new("could not load this room's members to encrypt for").into());
            }
            if self.cursor(&keys::share_fix(room_id)).is_none() {
                crypto.discard_outbound_session(room_id).await;
                self.set_cursor(&keys::share_fix(room_id), "1");
            }
            let encrypted = crypto.encrypt(room_id, "m.room.message", &content, &members).await?;
            if !encrypted.is_object() {
                return Err(MatrixError::new("could not encrypt the message").into());
            }
            let path = format!("/_matrix/client/v3/rooms/{}/send/m.room.encrypted/{txn}", escape(room_id));
            self.http.request(Method::PUT, &path, &[], Some(&encrypted)).await?;
            return Ok(());
        }
        let path = format!("/_matrix/client/v3/rooms/{}/send/m.room.message/{txn}", escape(room_id));
        self.http.request(Method::PUT, &path, &[], Some(&content)).await?;
        Ok(())
    }

    async fn fetch_session_from_backup(&self, event: &Value, room_id: &str) -> Option<bool> {
        let crypto = self.crypto()?;
        let session = event.get("content").and_then(|c| str_field(c, "session_id"))?.to_string();
        let creds = self.load_backup_credentials()?;
        {
            let mut st = self.state.lock();
            if st.backup_fetch_attempted.get(&session).is_some_and(|t| t.elapsed() < BACKUP_RETRY) {
                return None;
            }
            // Only entries inside the retry window matter; drop the rest so the map
            // doesn't grow with every undecryptable session over a long run.
            st.backup_fetch_attempted.retain(|_, t| t.elapsed() < BACKUP_RETRY);
            st.backup_fetch_attempted.insert(session.clone(), Instant::now());
        }
        let path = format!("/_matrix/client/v3/room_keys/keys/{}/{}", escape(room_id), escape(&session));
        let data = match self.http.get(&path, &[("version", creds.version.as_str())]).await {
            Ok(r) => r.get("session_data").filter(|d| d.is_object()).cloned(),
            Err(_) => None,
        };
        let Some(data) = data else {
            cryptolog::write(&format!("session {session} not in backup yet"));
            return Some(false);
        };
        Some(crypto.import_backup_session(room_id, &session, &data, &creds.seed).await)
    }

    async fn account_data(&self, kind: &str) -> anyhow::Result<Option<Value>> {
        let path = format!("/_matrix/client/v3/user/{}/account_data/{}", escape(self.me()), escape(kind));
        match self.http.get(&path, &[]).await {
            Ok(m) => Ok(Some(Value::Object(m))),
            Err(e) if is_not_found(&e) => Ok(None),
            Err(e) => Err(e),
        }
    }

    async fn optional_secret(&self, name: &str, key_id: &str, storage_key: &[u8]) -> Option<String> {
        let json = self.account_data(name).await.ok().flatten()?;
        decrypt_secret(&json, name, key_id, storage_key).ok()
    }

    async fn restore_from_recovery(&self, input: &str) -> anyhow::Result<ImportResult> {
        let crypto = self.crypto().ok_or_else(|| MatrixError::new("encryption is not running for this account"))?;
        let key_id = self
            .account_data("m.secret_storage.default_key")
            .await?
            .and_then(|v| str_field(&v, "key").map(str::to_string))
            .ok_or_else(|| MatrixError::new("this account has no secret storage — there is no backup to restore from"))?;
        let key_info = self
            .account_data(&format!("m.secret_storage.key.{key_id}"))
            .await?
            .ok_or_else(|| MatrixError::new("the secret storage key description is missing"))?;
        cryptolog::write(&format!("secret storage key id {key_id}"));

        let storage_key = match ssss::decode_recovery_key(input) {
            Ok(k) => k,
            Err(e) => {
                let pass = key_info.get("passphrase");
                let Some(salt) = pass.and_then(|p| str_field(p, "salt")).map(str::to_string) else { return Err(e.into()) };
                let iterations = pass
                    .and_then(|p| p.get("iterations"))
                    .and_then(Value::as_u64)
                    .map_or(500_000, |i| u32::try_from(i).unwrap_or(u32::MAX));
                let input = input.to_string();
                let k = tokio::task::spawn_blocking(move || ssss::key_from_passphrase(&input, &salt, iterations)).await?;
                cryptolog::write("derived storage key from passphrase");
                k
            }
        };
        if let (Some(iv), Some(mac)) = (str_field(&key_info, "iv"), str_field(&key_info, "mac")) {
            if !ssss::verify_key(&storage_key, iv, mac) {
                return Err(MatrixError::new("that recovery key does not match this account's secret storage").into());
            }
            cryptolog::write("recovery key verified against key-check");
        }
        let backup_secret = self
            .account_data("m.megolm_backup.v1")
            .await?
            .ok_or_else(|| MatrixError::new("this account has no megolm key backup secret"))?;
        let seed = decrypt_secret(&backup_secret, "m.megolm_backup.v1", &key_id, &storage_key)?;

        let (master, self_signing, user_signing) = tokio::join!(
            self.optional_secret("m.cross_signing.master", &key_id, &storage_key),
            self.optional_secret("m.cross_signing.self_signing", &key_id, &storage_key),
            self.optional_secret("m.cross_signing.user_signing", &key_id, &storage_key),
        );
        crypto.import_cross_signing(master, self_signing, user_signing).await;

        let version = self.http.get("/_matrix/client/v3/room_keys/version", &[]).await?;
        let version_id = version
            .get("version")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| MatrixError::new("the server reports no key backup"))?;
        if let Some(server_key) = version.get("auth_data").and_then(|a| str_field(a, "public_key"))
            && let Some(ours) = crypto::backup_public_key(&seed)
            && server_key != ours
        {
            return Err(MatrixError::new(
                "the recovered backup key does not match the server's backup — the backup may have been reset since this recovery code was issued",
            )
            .into());
        }
        cryptolog::write(&format!("restoring backup version {version_id}"));
        self.save_backup_credentials(&seed, &version_id);

        let backup = self.http.get("/_matrix/client/v3/room_keys/keys", &[("version", version_id.as_str())]).await?;
        let result = crypto.restore_from_backup(seed.clone(), Value::Object(backup)).await?;

        if crypto.enable_backup_uploads(&seed, &version_id, true).await {
            self.set_cursor(keys::BACKUP_BODY_FIX, "1");
        }
        if self.cursor(keys::SELF_SIGNED).is_none() && crypto.self_sign_device().await {
            self.set_cursor(keys::SELF_SIGNED, "1");
        }
        crypto.upload_pending_backup().await;
        self.unlock_or_resync().await;
        Ok(result)
    }

    /// Retries locked messages after new keys arrive. Only when locked messages
    /// exist and none of them opens does it start a fresh sync. Stored history is
    /// kept: events the fresh sync can now decrypt replace their placeholders.
    async fn unlock_or_resync(&self) {
        let Some(ctx) = self.ctx() else { return };
        let locked = ctx.store.pending_decryption_count(&self.account_id).unwrap_or(0);
        let unlocked = self.retry_pending_decryption().await;
        cryptolog::write(&format!("unlocked {unlocked} of {locked} previously locked messages"));
        if locked > 0 && unlocked == 0 {
            cryptolog::write("no locked message opened; re-syncing this account, history kept");
            self.resyncs.fetch_add(1, Ordering::SeqCst);
            ctx.set_cursor(keys::SINCE, "");
            self.state.lock().rooms.clear();
            ctx.poke();
        }
    }

    /// The text a decrypted `m.room.message` shows in the feed.
    fn render_clear(&self, clear: &Value, sender: Option<&str>, room_id: &str) -> Option<String> {
        if str_field(clear, "type") != Some("m.room.message") {
            return None;
        }
        let content = clear.get("content")?;
        let raw = str_field(content, "body")?;
        let body = if content.get("m.relates_to").and_then(|r| r.get("m.in_reply_to")).is_some() {
            naming::strip_reply_fallback(raw)
        } else {
            raw.to_string()
        };
        let st = self.state.lock();
        Some(naming::render(str_field(content, "msgtype"), &body, sender, st.rooms.get(room_id).map(|r| &r.members)))
    }

    fn full_retry_due(&self) -> bool {
        let mut last = self.last_full_retry.lock();
        if last.is_some_and(|t| t.elapsed() < FULL_RETRY_EVERY) {
            return false;
        }
        *last = Some(Instant::now());
        true
    }

    async fn retry_pending_decryption(&self) -> usize {
        self.retry_pending(None).await
    }

    async fn retry_pending(&self, only: Option<&HashSet<crypto::RoomKey>>) -> usize {
        let (Some(crypto), Some(ctx)) = (self.crypto(), self.ctx()) else { return 0 };
        let Ok(mut pending) = ctx.store.pending_decryption(&self.account_id, 2_000) else { return 0 };
        if let Some(keys) = only {
            pending.retain(|(_, room_id, json)| unlocked_by(keys, room_id, json));
        }
        if pending.is_empty() {
            return 0;
        }
        self.retry_passes.fetch_add(1, Ordering::SeqCst);
        cryptolog::write(&format!("retrying {} locked messages", pending.len()));
        let mut unlocked = 0;
        let mut sink = Sink::new(&ctx);
        for (external_id, room_id, event_json) in &pending {
            let Ok(event) = serde_json::from_str::<Value>(event_json) else {
                let _ = ctx.store.clear_pending_decryption(&self.account_id, external_id);
                continue;
            };
            let mut attempt = crypto.decrypt_logged(&event, room_id, false).await;
            if attempt.is_none() && self.fetch_session_from_backup(&event, room_id).await == Some(true) {
                attempt = crypto.decrypt_logged(&event, room_id, false).await;
            }
            let Some(mut clear) = attempt else { continue };
            with_envelope(&mut clear, &event);
            if let Some(obj) = clear.as_object_mut() {
                obj.entry("event_id").or_insert_with(|| Value::String(external_id.clone()));
            }
            // A reaction or an edit is applied to its target, as when it arrives in the clear.
            self.apply_decrypted(&mut sink, &clear, room_id);
            let _ = ctx.store.clear_pending_decryption(&self.account_id, external_id);
            unlocked += 1;
        }
        self.apply_ready_relations(&mut sink);
        drop(sink);
        cryptolog::write(&format!("unlocked {unlocked} of {}", pending.len()));
        unlocked
    }
}

const BACKUP_RETRY: Duration = Duration::from_secs(90);
const FULL_RETRY_EVERY: Duration = Duration::from_secs(10 * 60);

pub(crate) fn unlocked_by(keys: &HashSet<crypto::RoomKey>, room_id: &str, event_json: &str) -> bool {
    let Ok(event) = serde_json::from_str::<Value>(event_json) else { return true };
    let Some(session_id) = event.get("content").and_then(|c| str_field(c, "session_id")) else { return true };
    keys.iter().any(|k| k.session_id == session_id && k.room_id == room_id)
}

/// Copies the encrypted event's id, sender, time and unsigned data onto its
/// decrypted payload, which carries only `type` and `content`.
fn with_envelope(clear: &mut Value, event: &Value) {
    if let Some(obj) = clear.as_object_mut() {
        for k in ["event_id", "sender", "origin_server_ts", "unsigned"] {
            if let Some(v) = event.get(k) {
                obj.insert(k.to_string(), v.clone());
            }
        }
    }
}

fn room_name_delay(tries: u32) -> i64 {
    ((10 * 60 * 1000_i64) << tries.min(7)).min(24 * 3600 * 1000)
}

fn reaction_keys(list: &[Reaction]) -> Vec<String> {
    let mut seen = HashSet::new();
    list.iter().filter(|r| seen.insert(r.key.clone())).map(|r| r.key.clone()).collect()
}

pub fn decrypt_secret(json: &Value, name: &str, key_id: &str, storage_key: &[u8]) -> anyhow::Result<String> {
    let secret = json
        .get("encrypted")
        .and_then(|e| e.get(key_id))
        .and_then(ssss::EncryptedSecret::from_json)
        .ok_or_else(|| MatrixError::new(format!("the secret {name} is not encrypted with key {key_id}")))?;
    let plain = ssss::decrypt_secret(&secret, name, storage_key)?;
    Ok(String::from_utf8_lossy(&plain).trim().to_string())
}

pub fn attachments(content: &Value, msgtype: Option<&str>, body: &str, homeserver: &Url) -> Vec<Attachment> {
    let Some(mt) = msgtype else { return Vec::new() };
    if matches!(mt, "m.text" | "m.notice" | "m.emote") {
        return Vec::new();
    }
    let info = content.get("info");
    let mime = info.and_then(|i| str_field(i, "mimetype")).unwrap_or("application/octet-stream").to_string();
    let size = info
        .and_then(|i| i.get("size"))
        .and_then(|s| s.as_i64().or_else(|| s.as_f64().filter(|f| f.is_finite()).map(|f| f as i64)))
        .unwrap_or(0);
    let file = content.get("file");
    let encrypted = file.and_then(|f| {
        let mxc = str_field(f, "url")?;
        let k = f.get("key").and_then(|j| str_field(j, "k"))?;
        let iv = str_field(f, "iv")?;
        Some((mxc, k, iv))
    });
    if let Some((mxc, k, iv)) = encrypted {
        return vec![Attachment {
            filename: body.to_string(),
            mime_type: mime,
            size,
            url: crate::transport::download_url(mxc, homeserver).map(|u| u.to_string()),
            key: Some(k.to_string()),
            iv: Some(iv.to_string()),
        }];
    }
    if let Some(mxc) = str_field(content, "url") {
        return vec![Attachment {
            filename: body.to_string(),
            mime_type: mime,
            size,
            url: crate::transport::download_url(mxc, homeserver).map(|u| u.to_string()),
            key: None,
            iv: None,
        }];
    }
    Vec::new()
}
