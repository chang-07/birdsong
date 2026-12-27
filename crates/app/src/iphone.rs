//! iPhone sync: runs the sync hub (`birdsong-sync`) inside the app and keeps what
//! Settings ▸ iPhone shows.
//!
//! The hub runs on the engine's Tokio runtime in a supervisor task. The UI talks to
//! it with [`Request`]s and reads a shared [`SyncView`]; the supervisor wakes the UI
//! after each change. Phone commands run through [`PhoneCommands`], which uses the
//! same engine calls as the Mac's own buttons (mark read with a read receipt,
//! archive, mute, approve and send a draft).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use birdsong_core::{Configuration, Engine, Millis, Store, SyncConfig, SyncMode, paths, secrets, storage};
use birdsong_sync::hub::{CommandHandler, DeviceInfo, Dispatcher, Hub, HubConfig, HubControl, HubEvent, HubState, StoreCommandHandler};
use birdsong_sync::protocol::{Command, CommandError, CommandOutcome};
use birdsong_sync::transport::relay::{DEFAULT_RELAY_URL, RelayConfig, RelayTransport};
use birdsong_sync::{ConnectionState, DeviceId, Identity, PairingOffer, Transport, TransportEvent};
use gpui_kit::{App, Global, Image, ImageFormat};
use parking_lot::Mutex;
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::task::JoinHandle;

/// How long a pairing QR code stays valid.
pub const PAIRING_TTL: Duration = Duration::from_secs(10 * 60);
/// How often the hub looks for store changes to push.
const POLL: Duration = Duration::from_secs(1);
/// How often the page's list of phones (last seen) is refreshed.
const DEVICE_REFRESH: Duration = Duration::from_secs(15);
/// The secrets-store key of the hub's identity and paired devices.
const HUB_STATE_KEY: &str = "sync-hub.json";
/// Which mode each phone was paired in. Not secret: device ids and a mode name.
const PHONES_FILE: &str = "sync-phones.json";

// ---------- settings ----------

/// The relay On-server sync uses: config.json `sync.relayUrl`, else the Birdsong relay.
pub fn relay_url(config: &SyncConfig) -> String {
    config.relay_url_or(DEFAULT_RELAY_URL).to_string()
}

pub fn mode_title(mode: SyncMode) -> &'static str {
    match mode {
        SyncMode::OnServer => "On-server sync",
        SyncMode::PeerToPeer => "Peer-to-peer",
    }
}

pub fn mode_help(mode: SyncMode) -> &'static str {
    match mode {
        SyncMode::OnServer => "The Birdsong relay passes encrypted data between this Mac and your iPhone, even when one of them is asleep. It cannot read the data.",
        SyncMode::PeerToPeer => "This Mac and your iPhone connect directly. Public relays may help them find each other, and they cannot read the data either.",
    }
}

fn short_mode(mode: SyncMode) -> &'static str {
    match mode {
        SyncMode::OnServer => "On-server",
        SyncMode::PeerToPeer => "Peer-to-peer",
    }
}

/// Reads config.json, changes its `sync` key and writes it back. Refuses to write
/// when the file cannot be read, so the accounts in it are never lost.
fn update_config(f: impl FnOnce(&mut SyncConfig)) -> anyhow::Result<SyncConfig> {
    let path = paths::config();
    let mut config = Configuration::load(&path)?;
    f(&mut config.sync);
    config.write(&path)?;
    Ok(config.sync)
}

// ---------- phone commands ----------

/// The Mac actions a phone command can cause. [`Engine`] implements it with the
/// calls the app's own buttons use; tests use a recorder.
#[async_trait]
pub trait MacActions: Send + Sync + 'static {
    /// Marks read or unread. Marking read also sends the read receipt.
    fn mark_read(&self, conversation_id: &str, read: bool);
    fn set_archived(&self, conversation_id: &str, archived: bool);
    fn set_muted(&self, conversation_id: &str, muted: bool);
    /// Tells the open windows that the store changed.
    fn changed(&self);
    /// Sends a pending outbox item: the Approve button's path.
    async fn approve(&self, outbox_id: &str, approver: &str) -> Result<(), String>;
}

#[async_trait]
impl MacActions for Engine {
    fn mark_read(&self, conversation_id: &str, read: bool) {
        Engine::mark_read(self, conversation_id, read);
    }

    fn set_archived(&self, conversation_id: &str, archived: bool) {
        Engine::set_archived(self, conversation_id, archived);
    }

    fn set_muted(&self, conversation_id: &str, muted: bool) {
        Engine::set_muted(self, conversation_id, muted);
    }

    fn changed(&self) {
        self.touch();
    }

    async fn approve(&self, outbox_id: &str, approver: &str) -> Result<(), String> {
        Engine::approve(self, outbox_id, approver).await.map(|_| ()).map_err(|e| e.to_string())
    }
}

/// The hub's [`Dispatcher`]: sends through [`MacActions::approve`].
pub struct ActionsDispatcher<A: MacActions>(pub Arc<A>);

#[async_trait]
impl<A: MacActions> Dispatcher for ActionsDispatcher<A> {
    async fn send_approved(&self, outbox_id: &str, approver: &str) -> Result<(), String> {
        self.0.approve(outbox_id, approver).await
    }
}

/// Runs phone commands like the Mac's own actions. Conversation flags go through
/// [`MacActions`] (so mark read sends receipts). Drafts use the hub's store handler
/// with an [`ActionsDispatcher`], so a phone send is queued as a draft by
/// `phone:<name>` and sent by the same code as the Approve button.
pub struct PhoneCommands<A: MacActions> {
    store: Arc<Store>,
    actions: Arc<A>,
    inner: StoreCommandHandler,
}

impl<A: MacActions> PhoneCommands<A> {
    pub fn new(store: Arc<Store>, actions: Arc<A>) -> Self {
        let dispatcher: Arc<dyn Dispatcher> = Arc::new(ActionsDispatcher(actions.clone()));
        let inner = StoreCommandHandler::new(store.clone(), Some(dispatcher));
        Self { store, actions, inner }
    }

    fn on_conversation(&self, id: &str, act: impl FnOnce(&A)) -> CommandOutcome {
        match self.store.conversation_meta(id) {
            Ok(Some(_)) => {
                act(&self.actions);
                CommandOutcome::Done { detail: None }
            }
            Ok(None) => CommandOutcome::Failed { code: CommandError::NotFound, message: "no such conversation".into() },
            Err(e) => CommandOutcome::Failed { code: CommandError::Internal, message: e.to_string() },
        }
    }
}

#[async_trait]
impl<A: MacActions> CommandHandler for PhoneCommands<A> {
    async fn handle(&self, device: &DeviceInfo, command: &Command) -> CommandOutcome {
        match command {
            Command::MarkRead { conversation_id, read } => self.on_conversation(conversation_id, |a| a.mark_read(conversation_id, *read)),
            Command::Archive { conversation_id, archived } => {
                self.on_conversation(conversation_id, |a| a.set_archived(conversation_id, *archived))
            }
            Command::Mute { conversation_id, muted } => self.on_conversation(conversation_id, |a| a.set_muted(conversation_id, *muted)),
            Command::DiscardDraft { .. } => {
                let outcome = self.inner.handle(device, command).await;
                if matches!(outcome, CommandOutcome::Done { .. }) {
                    self.actions.changed();
                }
                outcome
            }
            Command::SendMessage { .. } | Command::ApproveDraft { .. } | Command::Unknown => self.inner.handle(device, command).await,
        }
    }
}

// ---------- what the page shows ----------

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Off,
    Starting,
    Connecting,
    Connected,
    /// Lost the connection; the transport retries by itself.
    Offline,
    Failed(String),
}

impl Status {
    pub fn label(&self) -> String {
        match self {
            Status::Off => "Off".into(),
            Status::Starting => "Starting…".into(),
            Status::Connecting => "Connecting…".into(),
            Status::Connected => "Connected".into(),
            Status::Offline => "Offline, trying again".into(),
            Status::Failed(why) => format!("Not working: {why}"),
        }
    }

    fn from_transport(s: ConnectionState) -> Self {
        match s {
            ConnectionState::Connecting => Status::Connecting,
            ConnectionState::Connected => Status::Connected,
            ConnectionState::Disconnected => Status::Offline,
            ConnectionState::Closed => Status::Off,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Phone {
    pub id: DeviceId,
    pub name: String,
    pub last_seen: Option<Millis>,
    pub mode: SyncMode,
}

/// The code a phone shows after it scanned the QR code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Confirmation {
    pub phone: String,
    /// `123 456`
    pub code: String,
}

#[derive(Clone)]
pub struct Pairing {
    pub qr: Arc<Image>,
    pub expires_at: Millis,
    pub confirmed: Option<Confirmation>,
}

#[derive(Clone)]
pub struct SyncView {
    pub enabled: bool,
    pub mode: SyncMode,
    pub status: Status,
    pub phones: Vec<Phone>,
    pub pairing: Option<Pairing>,
    /// The last thing that went wrong with a button press (pairing, removing).
    pub error: Option<String>,
}

impl Default for SyncView {
    fn default() -> Self {
        Self { enabled: false, mode: SyncMode::OnServer, status: Status::Off, phones: Vec::new(), pairing: None, error: None }
    }
}

/// "Last seen" for a phone at time `now`.
pub fn last_seen_label(now: Millis, seen: Option<Millis>) -> String {
    let Some(seen) = seen else { return "Not seen yet".into() };
    let ago = now.saturating_sub(seen).max(0) / 1000;
    match ago {
        0..60 => "Seen just now".into(),
        60..3600 => format!("Seen {} min ago", ago / 60),
        3600..86_400 => format!("Seen {} h ago", ago / 3600),
        _ => format!("Seen {}", crate::format::inbox_label(seen)),
    }
}

/// The line under a phone's name.
pub fn phone_detail(now: Millis, p: &Phone) -> String {
    format!("{} · {}", last_seen_label(now, p.last_seen), short_mode(p.mode))
}

pub fn expiry_label(now: Millis, expires_at: Millis) -> String {
    if now >= expires_at {
        "This code has expired. Make a new one.".into()
    } else {
        format!("The code works until {}.", crate::format::time(expires_at))
    }
}

/// The QR code for `text` as a PNG: black modules on white, 8 pixels per module,
/// with the standard 4-module quiet zone.
pub fn qr_png(text: &str) -> Option<Vec<u8>> {
    const SCALE: u32 = 8;
    const QUIET: u32 = 4;
    let code = qrcode::QrCode::with_error_correction_level(text.as_bytes(), qrcode::EcLevel::M).ok()?;
    let modules = u32::try_from(code.width()).ok()?;
    let colors = code.to_colors();
    let side = (modules + 2 * QUIET) * SCALE;
    let img = image::GrayImage::from_fn(side, side, |x, y| {
        let (mx, my) = ((x / SCALE).checked_sub(QUIET), (y / SCALE).checked_sub(QUIET));
        let dark = match (mx, my) {
            (Some(mx), Some(my)) if mx < modules && my < modules => {
                let i = usize::try_from(my * modules + mx).unwrap_or(usize::MAX);
                colors.get(i).is_some_and(|c| *c == qrcode::Color::Dark)
            }
            _ => false,
        };
        image::Luma([if dark { 0 } else { 255 }])
    });
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageLuma8(img).write_to(&mut out, image::ImageFormat::Png).ok()?;
    Some(out.into_inner())
}

fn pairing_for(offer: &PairingOffer) -> Option<Pairing> {
    let png = qr_png(&offer.encode())?;
    let expires_at = i64::try_from(offer.expires_at).unwrap_or(i64::MAX).saturating_mul(1000);
    Some(Pairing { qr: Arc::new(Image::from_bytes(ImageFormat::Png, png)), expires_at, confirmed: None })
}

// ---------- which mode each phone uses ----------

type PhoneModes = BTreeMap<String, SyncMode>;

fn load_modes(path: &Path) -> PhoneModes {
    std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn save_modes(path: &Path, modes: &PhoneModes) {
    let written = serde_json::to_vec_pretty(modes).map_err(std::io::Error::other).and_then(|b| storage::write_private(path, &b));
    if let Err(e) = written {
        tracing::warn!("could not save which mode each phone uses: {e}");
    }
}

fn phones_from(devices: Vec<DeviceInfo>, modes: &PhoneModes, current: SyncMode) -> Vec<Phone> {
    devices
        .into_iter()
        .map(|d| Phone { mode: modes.get(&d.id.to_hex()).copied().unwrap_or(current), id: d.id, name: d.name, last_seen: d.last_seen })
        .collect()
}

// ---------- the transport ----------

/// Makes the transport for `mode`. Peer-to-peer comes from `birdsong-sync`'s P2P
/// transport once it is in the build; this is the one place to plug it in.
fn make_transport(mode: SyncMode, identity: &Identity, relay_url: &str) -> Result<Arc<dyn Transport>, String> {
    match mode {
        SyncMode::OnServer => Ok(Arc::new(RelayTransport::start(identity, RelayConfig::new(relay_url)))),
        SyncMode::PeerToPeer => Err("Peer-to-peer is not in this version of Birdsong yet. Use On-server sync for now.".into()),
    }
}

/// The hint a P2P transport puts in the QR code (for example an iroh ticket).
fn p2p_hint(_mode: SyncMode) -> Option<String> {
    None
}

// ---------- the supervisor ----------

pub enum Request {
    Pair,
    Revoke(DeviceId),
    /// Stop the hub. `forget_changes` also turns off the store's change log.
    Stop { forget_changes: bool },
}

struct Start {
    engine: Arc<Engine>,
    mode: SyncMode,
    relay_url: String,
    state_path: PathBuf,
    phones_path: PathBuf,
}

type Notify = mpsc::UnboundedSender<()>;

fn set_view(view: &Mutex<SyncView>, notify: &Notify, f: impl FnOnce(&mut SyncView)) {
    f(&mut view.lock());
    let _ = notify.send(());
}

/// The Mac's name, shown on the phone while pairing.
fn computer_name() -> String {
    std::process::Command::new("scutil")
        .args(["--get", "ComputerName"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Mac".into())
}

async fn refresh_phones(ctl: &mpsc::Sender<HubControl>, modes: &PhoneModes, mode: SyncMode, view: &Mutex<SyncView>, notify: &Notify) {
    let (reply, rx) = oneshot::channel();
    if ctl.send(HubControl::Devices { reply }).await.is_err() {
        return;
    }
    if let Ok(devices) = rx.await {
        let phones = phones_from(devices, modes, mode);
        set_view(view, notify, |v| v.phones = phones);
    }
}

async fn supervise(start: Start, mut requests: mpsc::Receiver<Request>, view: Arc<Mutex<SyncView>>, notify: Notify, previous: Option<JoinHandle<()>>) {
    // A hub that is still shutting down holds the same identity; wait for it.
    if let Some(p) = previous {
        let _ = p.await;
    }
    set_view(&view, &notify, |v| v.status = Status::Starting);
    let store = start.engine.store.clone();
    let path = start.state_path.clone();
    let loaded = tokio::task::spawn_blocking(move || (HubState::load_or_create(&path), computer_name())).await;
    let (state, name) = match loaded {
        Ok((Ok(state), name)) => (state, name),
        Ok((Err(e), _)) => return fail(&view, &notify, format!("could not read the sync keys ({e})")),
        Err(e) => return fail(&view, &notify, e.to_string()),
    };
    let transport = match make_transport(start.mode, &state.identity, &start.relay_url) {
        Ok(t) => t,
        Err(why) => return fail(&view, &notify, why),
    };
    let mut transport_events = transport.subscribe();
    let handler: Arc<dyn CommandHandler> = Arc::new(PhoneCommands::new(store.clone(), start.engine.clone()));
    let config = HubConfig { name, ..Default::default() };
    let hub = match Hub::new(store.clone(), Arc::new(transport.clone()), handler, state, Some(start.state_path.clone()), config) {
        Ok(h) => h,
        Err(e) => {
            transport.close().await;
            return fail(&view, &notify, e.to_string());
        }
    };
    let mut hub_events = hub.subscribe();
    let (ctl, ctl_rx) = mpsc::channel(16);
    let hub_task = tokio::spawn(hub.run(ctl_rx, POLL));
    let mut modes = load_modes(&start.phones_path);
    let status = Status::from_transport(transport.state());
    set_view(&view, &notify, |v| v.status = status);
    refresh_phones(&ctl, &modes, start.mode, &view, &notify).await;

    let mut tick = tokio::time::interval(DEVICE_REFRESH);
    let mut forget_changes = false;
    loop {
        tokio::select! {
            req = requests.recv() => match req {
                None => break,
                Some(Request::Stop { forget_changes: f }) => {
                    forget_changes = f;
                    break;
                }
                Some(Request::Pair) => {
                    let relay = (start.mode == SyncMode::OnServer).then(|| start.relay_url.clone());
                    let (reply, rx) = oneshot::channel();
                    let asked = ctl.send(HubControl::StartPairing { relay_url: relay, p2p_hint: p2p_hint(start.mode), ttl: PAIRING_TTL, reply }).await;
                    let result = match (asked, rx.await) {
                        (Ok(()), Ok(Ok(offer))) => pairing_for(&offer).ok_or_else(|| "could not draw the QR code".to_string()),
                        (Ok(()), Ok(Err(e))) => Err(e.to_string()),
                        _ => Err("sync stopped".into()),
                    };
                    set_view(&view, &notify, |v| match result {
                        Ok(p) => {
                            v.pairing = Some(p);
                            v.error = None;
                        }
                        Err(e) => v.error = Some(format!("Couldn't start pairing: {e}")),
                    });
                }
                Some(Request::Revoke(id)) => {
                    let (reply, rx) = oneshot::channel();
                    let asked = ctl.send(HubControl::Revoke { device: id, reply }).await;
                    match (asked, rx.await) {
                        (Ok(()), Ok(Ok(_))) => {
                            if modes.remove(&id.to_hex()).is_some() {
                                save_modes(&start.phones_path, &modes);
                            }
                        }
                        (Ok(()), Ok(Err(e))) => set_view(&view, &notify, |v| v.error = Some(format!("Couldn't remove the iPhone: {e}"))),
                        _ => set_view(&view, &notify, |v| v.error = Some("Couldn't remove the iPhone: sync stopped".into())),
                    }
                    refresh_phones(&ctl, &modes, start.mode, &view, &notify).await;
                }
            },
            ev = transport_events.recv() => match ev {
                Ok(TransportEvent::State(s)) => {
                    let status = Status::from_transport(s);
                    set_view(&view, &notify, |v| v.status = status);
                }
                Ok(TransportEvent::Rejected { reason, .. }) => tracing::debug!("sync transport refused a frame: {reason}"),
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => break,
            },
            ev = hub_events.recv() => match ev {
                Ok(HubEvent::DevicePaired { device, sas }) => {
                    modes.insert(device.id.to_hex(), start.mode);
                    save_modes(&start.phones_path, &modes);
                    let code = birdsong_sync::pairing::format_sas(&sas);
                    set_view(&view, &notify, |v| {
                        if let Some(p) = &mut v.pairing {
                            p.confirmed = Some(Confirmation { phone: device.name.clone(), code });
                        }
                    });
                    refresh_phones(&ctl, &modes, start.mode, &view, &notify).await;
                }
                Ok(HubEvent::DeviceRevoked(_) | HubEvent::CommandHandled { .. }) => {
                    refresh_phones(&ctl, &modes, start.mode, &view, &notify).await;
                }
                Ok(HubEvent::FrameRejected { .. }) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => break,
            },
            _ = tick.tick() => refresh_phones(&ctl, &modes, start.mode, &view, &notify).await,
        }
    }
    drop(ctl);
    let _ = hub_task.await;
    transport.close().await;
    if forget_changes {
        let s = store.clone();
        let off = tokio::task::spawn_blocking(move || s.disable_change_log()).await;
        if let Ok(Err(e)) = off {
            tracing::warn!("could not turn off the change log: {e}");
        }
    }
    set_view(&view, &notify, |v| {
        v.status = Status::Off;
        v.pairing = None;
    });
}

fn fail(view: &Mutex<SyncView>, notify: &Notify, why: String) {
    tracing::warn!("iPhone sync could not start: {why}");
    set_view(view, notify, |v| v.status = Status::Failed(why));
}

// ---------- the app side ----------

/// The app's handle on iPhone sync.
pub struct IPhoneSync {
    view: Arc<Mutex<SyncView>>,
    engine: Arc<Engine>,
    notify: Notify,
    requests: Option<mpsc::Sender<Request>>,
    task: Option<JoinHandle<()>>,
    config: SyncConfig,
    /// Snapshot runs never start a hub.
    inert: bool,
}

impl Global for IPhoneSync {}

/// Sets up iPhone sync at launch and starts the hub if it was on.
pub fn install(engine: Arc<Engine>, config: SyncConfig, cx: &mut App) {
    let (notify, mut woken) = mpsc::unbounded_channel();
    let view = Arc::new(Mutex::new(SyncView { enabled: config.enabled, mode: config.mode, ..Default::default() }));
    let inert = std::env::var_os("BIRDSONG_SNAPSHOT_DIR").is_some();
    cx.set_global(IPhoneSync { view, engine, notify, requests: None, task: None, config, inert });
    cx.spawn(async move |cx| {
        while woken.recv().await.is_some() {
            while woken.try_recv().is_ok() {}
            cx.update(|cx| cx.refresh_windows());
        }
    })
    .detach();
    start(cx);
}

/// What the page shows now.
pub fn view(cx: &App) -> SyncView {
    cx.try_global::<IPhoneSync>().map(|s| s.view.lock().clone()).unwrap_or_default()
}

fn start(cx: &mut App) {
    if !cx.has_global::<IPhoneSync>() {
        return;
    }
    let s = cx.global_mut::<IPhoneSync>();
    if !s.config.enabled || s.inert || s.requests.is_some() {
        return;
    }
    let (tx, rx) = mpsc::channel(8);
    let start = Start {
        engine: s.engine.clone(),
        mode: s.config.mode,
        relay_url: relay_url(&s.config),
        state_path: secrets::path(HUB_STATE_KEY),
        phones_path: paths::support_dir().join(PHONES_FILE),
    };
    let previous = s.task.take();
    let task = s.engine.runtime().spawn(supervise(start, rx, s.view.clone(), s.notify.clone(), previous));
    s.requests = Some(tx);
    s.task = Some(task);
}

fn stop(cx: &mut App, forget_changes: bool) {
    if !cx.has_global::<IPhoneSync>() {
        return;
    }
    let s = cx.global_mut::<IPhoneSync>();
    if let Some(tx) = s.requests.take() {
        // The supervisor stops when the channel closes, even if this does not fit.
        let _ = tx.try_send(Request::Stop { forget_changes });
    }
}

fn send(cx: &App, request: Request) {
    if let Some(tx) = cx.try_global::<IPhoneSync>().and_then(|s| s.requests.as_ref())
        && tx.try_send(request).is_err()
    {
        tracing::warn!("iPhone sync is busy; the request was dropped");
    }
}

fn save(cx: &mut App, f: impl FnOnce(&mut SyncConfig)) -> bool {
    match update_config(f) {
        Ok(config) => {
            if cx.has_global::<IPhoneSync>() {
                let s = cx.global_mut::<IPhoneSync>();
                {
                    let mut v = s.view.lock();
                    v.enabled = config.enabled;
                    v.mode = config.mode;
                    v.error = None;
                }
                s.config = config;
            }
            true
        }
        Err(e) => {
            tracing::warn!("could not save the iPhone sync settings: {e:#}");
            if let Some(s) = cx.try_global::<IPhoneSync>() {
                s.view.lock().error = Some(format!("Couldn't save the setting: {e:#}"));
            }
            false
        }
    }
}

/// Turns iPhone sync on (starts the hub) or off (stops it and its change log).
/// Paired phones stay paired.
pub fn set_enabled(on: bool, cx: &mut App) {
    if !save(cx, |c| c.enabled = on) {
        return;
    }
    if on {
        start(cx);
    } else {
        stop(cx, true);
    }
}

pub fn set_mode(mode: SyncMode, cx: &mut App) {
    let running = cx.try_global::<IPhoneSync>().is_some_and(|s| s.requests.is_some());
    if !save(cx, |c| c.mode = mode) {
        return;
    }
    if running {
        stop(cx, false);
        start(cx);
    }
}

pub fn pair(cx: &mut App) {
    send(cx, Request::Pair);
}

/// Hides the QR code. The code stops working when it expires.
pub fn close_pairing(cx: &mut App) {
    if let Some(s) = cx.try_global::<IPhoneSync>() {
        s.view.lock().pairing = None;
    }
}

pub fn remove(id: DeviceId, cx: &mut App) {
    send(cx, Request::Revoke(id));
}

/// Snapshot scenes: shows the page in a fixed state without a hub.
#[cfg(feature = "snapshot")]
pub fn preview(scene: &str, cx: &mut App) {
    let Some(s) = cx.try_global::<IPhoneSync>() else { return };
    let now = birdsong_core::now_millis();
    let mut v = SyncView::default();
    if scene != "off" {
        v.enabled = true;
        v.status = Status::Connected;
        v.phones = vec![Phone { id: DeviceId([7; 16]), name: "Sam's iPhone".into(), last_seen: Some(now - 4 * 60_000), mode: SyncMode::OnServer }];
    }
    if scene == "pairing" {
        let text = "BIRDSONG1:AEAQCAIBAEAQCAIBAEAQCAIBAEAQCAIBAEAQCAIBAEAQCAIBAEAQCAIBAEAQCAIBAEAQCAIBAEAQCAIB";
        v.pairing = qr_png(text).map(|png| Pairing {
            qr: Arc::new(Image::from_bytes(ImageFormat::Png, png)),
            expires_at: now + 9 * 60_000,
            confirmed: Some(Confirmation { phone: "Sam's iPhone".into(), code: "482 913".into() }),
        });
    }
    *s.view.lock() = v;
    cx.refresh_windows();
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing, clippy::panic)]
    use super::*;
    use ::core::prelude::v1::test;
    use birdsong_core::{Account, AccountKind, Draft, IncomingMessage, OutboxStatus, now_millis};

    #[derive(Default)]
    struct Recorder {
        calls: Mutex<Vec<String>>,
        fail_send: bool,
        store: Mutex<Option<Arc<Store>>>,
    }

    #[async_trait]
    impl MacActions for Recorder {
        fn mark_read(&self, id: &str, read: bool) {
            self.calls.lock().push(format!("read {id} {read}"));
        }
        fn set_archived(&self, id: &str, archived: bool) {
            self.calls.lock().push(format!("archive {id} {archived}"));
        }
        fn set_muted(&self, id: &str, muted: bool) {
            self.calls.lock().push(format!("mute {id} {muted}"));
        }
        fn changed(&self) {
            self.calls.lock().push("changed".into());
        }
        async fn approve(&self, id: &str, approver: &str) -> Result<(), String> {
            self.calls.lock().push(format!("approve {id} {approver}"));
            if self.fail_send {
                return Err("no connector".into());
            }
            let store = self.store.lock().clone().unwrap();
            store.set_outbox_status(id, OutboxStatus::Sent, None).map_err(|e| e.to_string())
        }
    }

    fn store() -> (Arc<Store>, String) {
        let s = Store::in_memory().unwrap();
        s.upsert_account(&Account {
            id: "mail".into(),
            kind: AccountKind::Email,
            label: "Mail".into(),
            self_handle: "me@x.test".into(),
            color_hex: "#123456".into(),
        })
        .unwrap();
        let m = IncomingMessage {
            external_id: "m1".into(),
            thread_key: "t1".into(),
            thread_title: "Thread".into(),
            participants: vec!["sam@x.test".into()],
            sender_name: "Sam".into(),
            sender_handle: "sam@x.test".into(),
            sent_at: now_millis(),
            body: "hi".into(),
            ..Default::default()
        };
        s.ingest("mail", AccountKind::Email, &m).unwrap();
        let s = Arc::new(s);
        let conv = s.recent_conversation_ids(0, 10).unwrap()[0].clone();
        (s, conv)
    }

    fn device() -> DeviceInfo {
        DeviceInfo { id: DeviceId([1; 16]), name: "Sam's iPhone".into(), platform: "ios".into(), paired_at: 0, last_seen: None }
    }

    fn setup(fail_send: bool) -> (Arc<Store>, String, Arc<Recorder>, PhoneCommands<Recorder>) {
        let (store, conv) = store();
        let rec = Arc::new(Recorder { fail_send, ..Default::default() });
        *rec.store.lock() = Some(store.clone());
        let cmds = PhoneCommands::new(store.clone(), rec.clone());
        (store, conv, rec, cmds)
    }

    fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap()
    }

    #[test]
    fn conversation_commands_use_the_mac_actions() {
        let (_, conv, rec, cmds) = setup(false);
        let rt = rt();
        for c in [
            Command::MarkRead { conversation_id: conv.clone(), read: true },
            Command::Archive { conversation_id: conv.clone(), archived: true },
            Command::Mute { conversation_id: conv.clone(), muted: false },
        ] {
            assert_eq!(rt.block_on(cmds.handle(&device(), &c)), CommandOutcome::Done { detail: None });
        }
        assert_eq!(*rec.calls.lock(), vec![format!("read {conv} true"), format!("archive {conv} true"), format!("mute {conv} false")]);
    }

    #[test]
    fn unknown_conversation_fails_without_acting() {
        let (_, _, rec, cmds) = setup(false);
        let out = rt().block_on(cmds.handle(&device(), &Command::MarkRead { conversation_id: "nope".into(), read: true }));
        assert!(matches!(out, CommandOutcome::Failed { code: CommandError::NotFound, .. }));
        assert!(rec.calls.lock().is_empty());
    }

    #[test]
    fn send_message_queues_a_phone_draft_and_sends_it_like_approve() {
        let (store, conv, rec, cmds) = setup(false);
        let out = rt().block_on(cmds.handle(&device(), &Command::SendMessage { conversation_id: conv, body: "on my way".into() }));
        let CommandOutcome::Done { detail: Some(id) } = out else { panic!("unexpected {out:?}") };
        let item = store.outbox_item(&id).unwrap().unwrap();
        assert_eq!((item.status, item.body.as_str(), item.created_by.as_str()), (OutboxStatus::Sent, "on my way", "phone:Sam's iPhone"));
        assert_eq!(*rec.calls.lock(), vec![format!("approve {id} phone:Sam's iPhone")]);
    }

    #[test]
    fn failed_send_is_reported() {
        let (_, conv, _, cmds) = setup(true);
        let out = rt().block_on(cmds.handle(&device(), &Command::SendMessage { conversation_id: conv, body: "x".into() }));
        assert!(matches!(out, CommandOutcome::Failed { code: CommandError::SendFailed, .. }));
    }

    #[test]
    fn drafts_approve_with_edits_and_discard() {
        let (store, conv, rec, cmds) = setup(false);
        let mk = |body: &str| {
            store.enqueue_draft(&Draft { account_id: "mail".into(), conversation_id: conv.clone(), body: body.into(), ..Default::default() }).unwrap()
        };
        let (a, b) = (mk("one"), mk("two"));
        let rt = rt();
        let out = rt.block_on(cmds.handle(&device(), &Command::ApproveDraft { draft_id: a.id.clone(), edited_body: Some("one!".into()) }));
        assert!(matches!(out, CommandOutcome::Done { .. }));
        let a2 = store.outbox_item(&a.id).unwrap().unwrap();
        assert_eq!((a2.status, a2.body.as_str()), (OutboxStatus::Sent, "one!"));
        let out = rt.block_on(cmds.handle(&device(), &Command::DiscardDraft { draft_id: b.id.clone() }));
        assert!(matches!(out, CommandOutcome::Done { .. }));
        assert_eq!(store.outbox_item(&b.id).unwrap().unwrap().status, OutboxStatus::Rejected);
        assert_eq!(rec.calls.lock().last().map(String::as_str), Some("changed"));
        let out = rt.block_on(cmds.handle(&device(), &Command::Unknown));
        assert!(matches!(out, CommandOutcome::Failed { code: CommandError::Unsupported, .. }));
    }

    #[test]
    fn relay_url_comes_from_config_or_the_default() {
        assert_eq!(relay_url(&SyncConfig::default()), DEFAULT_RELAY_URL);
        let own = SyncConfig { relay_url: Some("wss://relay.example.org".into()), ..Default::default() };
        assert_eq!(relay_url(&own), "wss://relay.example.org");
        let bad = SyncConfig { relay_url: Some("relay.example.org".into()), ..Default::default() };
        assert_eq!(relay_url(&bad), DEFAULT_RELAY_URL);
    }

    #[test]
    fn labels() {
        let now = 1_000_000_000_000;
        assert_eq!(last_seen_label(now, None), "Not seen yet");
        assert_eq!(last_seen_label(now, Some(now - 5_000)), "Seen just now");
        assert_eq!(last_seen_label(now, Some(now - 5 * 60_000)), "Seen 5 min ago");
        assert_eq!(last_seen_label(now, Some(now - 3 * 3_600_000)), "Seen 3 h ago");
        let p = Phone { id: DeviceId([0; 16]), name: "x".into(), last_seen: None, mode: SyncMode::PeerToPeer };
        assert_eq!(phone_detail(now, &p), "Not seen yet · Peer-to-peer");
        assert!(expiry_label(now, now - 1).contains("expired"));
        assert!(expiry_label(now, now + 60_000).starts_with("The code works until"));
        assert_eq!(Status::from_transport(ConnectionState::Disconnected), Status::Offline);
        assert!(Status::Failed("no network".into()).label().contains("no network"));
    }

    #[test]
    fn phone_modes_round_trip_and_default_to_the_current_mode() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(PHONES_FILE);
        assert!(load_modes(&path).is_empty());
        let mut modes = PhoneModes::new();
        modes.insert(DeviceId([1; 16]).to_hex(), SyncMode::PeerToPeer);
        save_modes(&path, &modes);
        let back = load_modes(&path);
        let devs = vec![device(), DeviceInfo { id: DeviceId([2; 16]), ..device() }];
        let phones = phones_from(devs, &back, SyncMode::OnServer);
        assert_eq!(phones[0].mode, SyncMode::PeerToPeer);
        assert_eq!(phones[1].mode, SyncMode::OnServer);
    }

    #[test]
    fn qr_code_is_a_png_with_a_quiet_zone() {
        let png = qr_png("BIRDSONG1:ABCDEFGHIJKLMNOPQRSTUVWXYZ234567").unwrap();
        let img = image::load_from_memory(&png).unwrap().to_luma8();
        assert_eq!(img.width(), img.height());
        assert_eq!(img.width() % 8, 0);
        // Corners are the white quiet zone; the finder pattern starts 4 modules in.
        assert_eq!(img.get_pixel(0, 0).0, [255]);
        assert_eq!(img.get_pixel(4 * 8, 4 * 8).0, [0]);
    }

    #[test]
    fn peer_to_peer_without_a_transport_says_so() {
        let id = Identity::generate().unwrap();
        let err = make_transport(SyncMode::PeerToPeer, &id, DEFAULT_RELAY_URL).err().unwrap();
        assert!(err.contains("On-server"));
    }
}
