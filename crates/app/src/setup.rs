use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use birdsong_core::{AccountConfig, ConfigKind};
use birdsong_mail::{AppCredentials, PasswordOutcome, ServerOverrides, UrlOpener};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::*;

#[allow(unused_imports)]
use crate::zoom::px;
use tokio::runtime::Handle;

use crate::accounts::{Kind, button, card, field, note, status_banner, step_row, suggested_color, wide};
use crate::theme::{Theme, hex};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Choice {
    Gmail,
    Outlook,
    Icloud,
    Fastmail,
    OtherEmail,
    AppleMail,
    Beeper,
    Imessage,
    Matrix,
    WhatsApp,
    Telegram,
    Slack,
    Teams,
    GoogleChat,
}

impl Choice {
    pub const ALL: [Choice; 14] = [
        Choice::Gmail,
        Choice::Outlook,
        Choice::Icloud,
        Choice::Fastmail,
        Choice::OtherEmail,
        Choice::AppleMail,
        Choice::Imessage,
        Choice::WhatsApp,
        Choice::Telegram,
        Choice::Slack,
        Choice::Teams,
        Choice::GoogleChat,
        Choice::Beeper,
        Choice::Matrix,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Self::Gmail => "gmail",
            Self::Outlook => "outlook",
            Self::Icloud => "icloud",
            Self::Fastmail => "fastmail",
            Self::OtherEmail => "other",
            Self::AppleMail => "applemail",
            Self::Beeper => "beeper",
            Self::Imessage => "imessage",
            Self::Matrix => "matrix",
            Self::WhatsApp => "whatsapp",
            Self::Telegram => "telegram",
            Self::Slack => "slack",
            Self::Teams => "teams",
            Self::GoogleChat => "googlechat",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Gmail => "Gmail",
            Self::Icloud => "iCloud Mail",
            Self::Fastmail => "Fastmail",
            Self::Outlook => "Outlook",
            Self::OtherEmail => "Other email",
            Self::AppleMail => "Apple Mail",
            Self::Matrix => "Matrix",
            Self::Beeper => "Beeper",
            Self::Imessage => "iMessage",
            Self::WhatsApp => "WhatsApp",
            Self::Telegram => "Telegram",
            Self::Slack => "Slack",
            Self::Teams => "Microsoft Teams",
            Self::GoogleChat => "Google Chat",
        }
    }

    pub fn subtitle(self) -> &'static str {
        match self {
            Self::Gmail => "Google Workspace or personal",
            Self::Icloud => "Needs an app-specific password",
            Self::Fastmail => "Send and receive",
            Self::Outlook => "Outlook.com, Hotmail, Microsoft 365",
            Self::OtherEmail => "Any IMAP provider, found automatically",
            Self::AppleMail => "Every account in Mail on this Mac, no sign-in",
            Self::Matrix => "matrix.org or your own homeserver",
            Self::Beeper => "More apps: Instagram, Messenger, Discord, Signal, LinkedIn…",
            Self::Imessage => "Messages on this Mac",
            Self::WhatsApp => "WhatsApp for Mac on this Mac, no sign-in",
            Self::Telegram => "Sign in with your phone number",
            Self::Slack => "Your workspaces, DMs and channels",
            Self::Teams => "Work or school Microsoft account",
            Self::GoogleChat => "Google Workspace accounts",
        }
    }

    /// Chat platforms built in Birdsong that have only been tested against sample data.
    pub fn is_beta(self) -> bool {
        matches!(self, Self::Telegram | Self::Slack | Self::Teams | Self::GoogleChat)
    }

    pub fn glyph(self) -> &'static str {
        match self {
            Self::Gmail | Self::Outlook | Self::Fastmail | Self::OtherEmail => "@",
            Self::Icloud => "☁",
            Self::Matrix => "[m]",
            Self::Beeper => "B",
            Self::Imessage => "i",
            Self::AppleMail => "✉",
            Self::WhatsApp => "W",
            Self::Telegram => "T",
            Self::Slack => "#",
            Self::Teams => "T",
            Self::GoogleChat => "G",
        }
    }

    pub fn color_hex(self) -> &'static str {
        match self {
            Self::Gmail => "#E16259",
            Self::Icloud => "#529CCA",
            Self::Fastmail => "#2383E2",
            Self::Outlook => "#9A6DD7",
            Self::OtherEmail => "#787774",
            Self::Matrix => "#4DAB6D",
            Self::Beeper => "#7B61FF",
            Self::Imessage => "#34C759",
            Self::AppleMail => "#3B82F6",
            Self::WhatsApp => "#25D366",
            Self::Telegram => "#2AABEE",
            Self::Slack => "#611F69",
            Self::Teams => "#5059C9",
            Self::GoogleChat => "#00897B",
        }
    }

    pub fn placeholder(self) -> &'static str {
        match self {
            Self::Gmail => "you@gmail.com",
            Self::Icloud => "you@icloud.com",
            Self::Fastmail => "you@fastmail.com",
            Self::Outlook => "you@outlook.com",
            Self::OtherEmail => "you@example.com",
            Self::Matrix => "@you:matrix.org",
            Self::Beeper | Self::Imessage | Self::AppleMail | Self::WhatsApp | Self::Telegram | Self::Slack | Self::Teams | Self::GoogleChat => "",
        }
    }

    pub fn app_password_url(self) -> Option<&'static str> {
        match self {
            Self::Gmail => Some("https://myaccount.google.com/apppasswords"),
            Self::Icloud => Some("https://account.apple.com"),
            Self::Fastmail => Some("https://app.fastmail.com/settings/security/apppasswords"),
            Self::Outlook => Some("https://account.microsoft.com/security"),
            Self::OtherEmail
            | Self::Matrix
            | Self::Beeper
            | Self::Imessage
            | Self::AppleMail
            | Self::WhatsApp
            | Self::Telegram
            | Self::Slack
            | Self::Teams
            | Self::GoogleChat => None,
        }
    }

    pub fn password_label(self) -> &'static str {
        if self.app_password_url().is_some() { "App password" } else { "Password" }
    }

    pub fn default_domain(self) -> &'static str {
        match self {
            Self::Gmail => "gmail.com",
            Self::Icloud => "icloud.com",
            Self::Fastmail => "fastmail.com",
            Self::Outlook => "outlook.com",
            Self::OtherEmail
            | Self::Matrix
            | Self::Beeper
            | Self::Imessage
            | Self::AppleMail
            | Self::WhatsApp
            | Self::Telegram
            | Self::Slack
            | Self::Teams
            | Self::GoogleChat => "example.com",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Working(String),
    Success(String),
    Failure(String),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Flow {
    Google,
    Microsoft,
    Password,
    Beeper,
    Imessage,
    AppleMail,
    WhatsApp,
    /// A chat platform with its own setup panel in `chat_setup`.
    Chat,
}

/// Shown next to the "Beta" label of Telegram, Slack, Microsoft Teams and Google Chat.
pub const BETA_NOTE: &str = "Tested with sample data only. Report problems.";

/// Account kinds that get the "Beta" label in the account list.
pub fn is_beta_kind(kind: ConfigKind) -> bool {
    matches!(kind, ConfigKind::Telegram | ConfigKind::Slack | ConfigKind::Teams | ConfigKind::Googlechat)
}

/// Whether a provider opens on its app-password form. Gmail does: an app password takes
/// three short steps, while Google sign-in needs your own Google Cloud client. Outlook
/// opens on Microsoft sign-in, which personal Outlook.com accounts may need.
pub fn app_password_first(choice: Choice) -> bool {
    choice == Choice::Gmail
}

pub fn flow(choice: Choice, use_app_password: bool) -> Flow {
    match choice {
        Choice::Gmail if !use_app_password => Flow::Google,
        Choice::Outlook if !use_app_password => Flow::Microsoft,
        Choice::Beeper => Flow::Beeper,
        Choice::Imessage => Flow::Imessage,
        Choice::AppleMail => Flow::AppleMail,
        Choice::WhatsApp => Flow::WhatsApp,
        Choice::Telegram | Choice::Slack | Choice::Teams | Choice::GoogleChat => Flow::Chat,
        _ => Flow::Password,
    }
}

pub fn can_connect(address: &str, password: &str, connecting: bool) -> bool {
    !address.trim().is_empty() && !password.is_empty() && !connecting
}

pub fn clean_password(password: &str) -> String {
    password.chars().filter(|c| !c.is_whitespace()).collect()
}

pub fn matrix_user_id(address: &str) -> String {
    let a = address.trim();
    if a.starts_with('@') { a.to_string() } else { format!("@{a}") }
}

pub fn parse_port(value: &str, default: u16) -> u16 {
    value.trim().parse().ok().filter(|p| *p != 0).unwrap_or(default)
}

pub fn overrides(imap_host: &str, imap_port: &str, username: &str, smtp_host: &str, smtp_port: &str) -> ServerOverrides {
    let text = |s: &str| Some(s.trim().to_string()).filter(|s| !s.is_empty());
    ServerOverrides {
        imap_host: text(imap_host),
        imap_port: Some(parse_port(imap_port, 993)),
        username: text(username),
        smtp_host: Some(smtp_host.trim().to_string()),
        smtp_port: Some(parse_port(smtp_port, 465)),
    }
}

pub fn homeserver_edited(value: &str, last_auto: &str) -> bool {
    let v = value.trim();
    !v.is_empty() && v != last_auto.trim()
}

pub fn host_of(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let host = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    host.rsplit_once(':').filter(|(_, p)| p.chars().all(|c| c.is_ascii_digit())).map_or(host, |(h, _)| h).to_string()
}

pub fn mail_label(choice: Choice) -> Option<&'static str> {
    (choice != Choice::OtherEmail).then(|| choice.title())
}

pub fn beeper_message(networks: &[String]) -> String {
    let mut list: Vec<&str> = networks.iter().map(String::as_str).filter(|n| !n.is_empty()).collect();
    list.sort_unstable();
    list.dedup();
    if list.is_empty() { "Connected. Syncing your chats.".into() } else { format!("Connected. Syncing {}.", list.join(", ")) }
}

/// A plain sentence for a failed sign-in, with the server's own text after it on a
/// "Details:" line.
pub fn explain(choice: Choice, error: &str) -> String {
    let lowered = error.to_lowercase();
    let has = |keys: &[&str]| keys.iter().any(|k| lowered.contains(k));
    let plain = if has(&["authenticationfailed", "invalid credentials", "authentication failed", "forbidden", "login failed", "auth failed"]) {
        match choice {
            Choice::Gmail => "Gmail rejected that password. Your normal Google password does not work here. Use the 16-character app password from the steps above.",
            Choice::Icloud => "iCloud rejected that password. It needs an app-specific password, not your Apple ID password.",
            Choice::Outlook => "Outlook rejected that password. Outlook.com accounts often need Sign in with Microsoft instead.",
            Choice::Matrix => "The homeserver rejected that user ID or password.",
            _ => "The server rejected that email address or password.",
        }
    } else if has(&["connection refused", "refused"]) {
        "The server refused the connection. Check the server name and port in Server settings."
    } else if has(&["tls", "ssl", "certificate", "handshake"]) {
        "Could not make a secure connection to the server. Check the server name and port in Server settings."
    } else if has(&["timed out", "not find", "hostname", "dns", "lookup", "unreachable"]) {
        "Could not reach the server. Check the address, or open Server settings to correct it."
    } else {
        "Could not connect to this account."
    };
    let details = error.trim();
    if details.is_empty() { plain.into() } else { format!("{plain}\nDetails: {details}") }
}

pub fn local_config(id: &str, kind: ConfigKind, label: &str, address: &str) -> AccountConfig {
    AccountConfig {
        id: id.into(),
        kind,
        label: label.into(),
        color: None,
        address: address.into(),
        display_name: None,
        auth: None,
        imap: None,
        smtp: None,
        mailbox: None,
        backfill: None,
        oauth_client_id: None,
        oauth_provider: None,
        homeserver: None,
        presents_as: None,
        live_interval: None,
    }
}

pub fn beeper_config() -> AccountConfig {
    local_config("beeper", ConfigKind::Beeper, "Beeper", "beeper")
}

pub fn imessage_config() -> AccountConfig {
    local_config("imessage", ConfigKind::Imessage, "iMessage", "me")
}

pub fn whatsapp_config() -> AccountConfig {
    let mut c = local_config("whatsapp", ConfigKind::Whatsapp, "WhatsApp", "me");
    c.color = Some(Choice::WhatsApp.color_hex().into());
    c
}

pub fn applemail_config() -> AccountConfig {
    local_config("applemail", ConfigKind::Applemail, "Apple Mail", "me")
}

pub fn applemail_access() -> bool {
    birdsong_mail::applemail::Reader::new(birdsong_mail::applemail::default_root()).open().is_ok()
}

pub fn matrix_config(user_id: &str, homeserver: &str) -> AccountConfig {
    let host = host_of(homeserver);
    let mut c = local_config(
        &AccountConfig::make_id("matrix", user_id),
        ConfigKind::Matrix,
        if host.is_empty() { "Matrix" } else { &host },
        user_id,
    );
    c.homeserver = Some(homeserver.into());
    c.color = Some(Choice::Matrix.color_hex().into());
    c
}

pub fn system_opener() -> UrlOpener {
    Arc::new(|url: &str| {
        let status = std::process::Command::new("/usr/bin/open").arg(url).status()?;
        if !status.success() {
            anyhow::bail!("could not open the browser ({status})");
        }
        Ok(())
    })
}

enum MatrixOutcome {
    Connected(Box<AccountConfig>),
    NeedHomeserver { discovered: Option<String>, error: String },
    Failed(String),
}

async fn connect_matrix(user_id: String, password: String, homeserver: Option<String>) -> MatrixOutcome {
    use birdsong_matrix::setup;
    let hs = match homeserver {
        Some(h) => h,
        None => match setup::discover_homeserver(&user_id).await {
            Some(h) => h,
            None => {
                return MatrixOutcome::NeedHomeserver {
                    discovered: None,
                    error: "Could not work out which homeserver to use. Open Homeserver and set it.".into(),
                };
            }
        },
    };
    if !setup::probe_homeserver(&hs).await {
        let error = format!("{} did not answer a Matrix API request. Open Homeserver to set it manually.", host_of(&hs));
        return MatrixOutcome::NeedHomeserver { discovered: Some(hs), error };
    }
    let login = match setup::login(&hs, &user_id, &password).await {
        Ok(l) => l,
        Err(e) => return MatrixOutcome::Failed(e),
    };
    let config = matrix_config(&user_id, &hs);
    if let Err(e) = setup::save_login(&config.id, &login, &password) {
        return MatrixOutcome::Failed(format!("Signed in, but the token could not be saved: {e}"));
    }
    MatrixOutcome::Connected(Box::new(config))
}

pub enum SetupEvent {
    Added(Box<AccountConfig>),
    Close,
}

impl EventEmitter<SetupEvent> for Setup {}

struct Fields {
    address: Entity<InputState>,
    password: Entity<InputState>,
    homeserver: Entity<InputState>,
    imap_host: Entity<InputState>,
    imap_port: Entity<InputState>,
    smtp_host: Entity<InputState>,
    smtp_port: Entity<InputState>,
    username: Entity<InputState>,
    client_id: Entity<InputState>,
    client_secret: Entity<InputState>,
    ms_client: Entity<InputState>,
    ms_address: Entity<InputState>,
    beeper_token: Entity<InputState>,
}

pub struct Setup {
    rt: Handle,
    choice: Option<Choice>,
    f: Fields,
    apps: AppCredentials,
    account_count: usize,
    homeserver_auto: String,
    show_server_fields: bool,
    use_app_password: bool,
    editing_google: bool,
    editing_microsoft: bool,
    imessage_access: bool,
    whatsapp_access: bool,
    mail_access: bool,
    connecting: bool,
    job: u64,
    status: Option<Status>,
    chat_panel: Option<crate::chat_setup::Panel>,
    _chat_sub: Option<Subscription>,
    _subs: Vec<Subscription>,
}

const MATRIX_DEFAULT: &str = "https://matrix.org";

/// The Gmail app-password path, the default for Gmail.
const GMAIL_STEPS: [&str; 3] = [
    "Turn on 2-Step Verification for your Google account.",
    "Create an app password at myaccount.google.com/apppasswords.",
    "Paste it below with your Gmail address.",
];

impl Setup {
    pub fn new(rt: Handle, initial: Option<Choice>, account_count: usize, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let apps = AppCredentials::load(&AppCredentials::default_path());
        let input = |placeholder: &str, value: &str, masked: bool, window: &mut Window, cx: &mut Context<Self>| {
            let placeholder = placeholder.to_string();
            let value = value.to_string();
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder).masked(masked).default_value(value))
        };
        let f = Fields {
            address: input("", "", false, window, cx),
            password: input("", "", true, window, cx),
            homeserver: input("found automatically", MATRIX_DEFAULT, false, window, cx),
            imap_host: input("", "", false, window, cx),
            imap_port: input("", "993", false, window, cx),
            smtp_host: input("", "", false, window, cx),
            smtp_port: input("", "465", false, window, cx),
            username: input("", "", false, window, cx),
            client_id: input("…apps.googleusercontent.com", apps.google_client_id.as_deref().unwrap_or(""), false, window, cx),
            client_secret: input("", apps.google_client_secret.as_deref().unwrap_or(""), true, window, cx),
            ms_client: input("Application (client) ID", apps.microsoft_client_id.as_deref().unwrap_or(""), false, window, cx),
            ms_address: input("you@outlook.com", "", false, window, cx),
            beeper_token: input("Beeper access token", "", true, window, cx),
        };
        let all = [
            &f.address, &f.password, &f.homeserver, &f.imap_host, &f.imap_port, &f.smtp_host, &f.smtp_port, &f.username,
            &f.client_id, &f.client_secret, &f.ms_client, &f.ms_address, &f.beeper_token,
        ];
        let subs = all
            .into_iter()
            .map(|i| {
                cx.subscribe_in(i, window, |this, _, ev: &InputEvent, window, cx| match ev {
                    InputEvent::PressEnter { .. } => this.submit(window, cx),
                    InputEvent::Change => cx.notify(),
                    _ => {}
                })
            })
            .collect();
        let mut s = Self {
            rt,
            choice: None,
            editing_google: !apps.google_configured(),
            editing_microsoft: apps.microsoft_client_id.as_deref().is_none_or(str::is_empty),
            apps,
            f,
            account_count,
            homeserver_auto: MATRIX_DEFAULT.into(),
            show_server_fields: false,
            use_app_password: false,
            imessage_access: false,
            whatsapp_access: false,
            mail_access: false,
            connecting: false,
            job: 0,
            status: None,
            chat_panel: None,
            _chat_sub: None,
            _subs: subs,
        };
        if let Some(c) = initial {
            s.select(c, window, cx);
        }
        s
    }

    fn value(&self, input: &Entity<InputState>, cx: &App) -> String {
        input.read(cx).value().to_string()
    }

    fn set(&self, input: &Entity<InputState>, value: &str, window: &mut Window, cx: &mut Context<Self>) {
        let v = value.to_string();
        input.update(cx, |s, cx| s.set_value(v, window, cx));
    }

    pub fn select(&mut self, choice: Choice, window: &mut Window, cx: &mut Context<Self>) {
        self.job += 1;
        self.choice = Some(choice);
        self.status = None;
        self.connecting = false;
        self.show_server_fields = false;
        self.use_app_password = app_password_first(choice);
        self.set(&self.f.address, "", window, cx);
        self.set(&self.f.password, "", window, cx);
        self.f.address.update(cx, |s, cx| s.set_placeholder(choice.placeholder(), window, cx));
        if let Some(known) = birdsong_mail::autodiscovery::built_in(&format!("x@{}", choice.default_domain())) {
            self.set(&self.f.imap_host, &known.imap_host, window, cx);
            self.set(&self.f.imap_port, &known.imap_port.to_string(), window, cx);
            self.set(&self.f.smtp_host, known.smtp_host.as_deref().unwrap_or(""), window, cx);
            self.set(&self.f.smtp_port, &known.smtp_port.unwrap_or(465).to_string(), window, cx);
        }
        if choice == Choice::Imessage {
            self.imessage_access = birdsong_local::imessage::has_access();
        }
        if choice == Choice::AppleMail {
            self.mail_access = applemail_access();
        }
        if choice == Choice::WhatsApp {
            self.whatsapp_access = birdsong_local::whatsapp::has_access();
        }
        if matches!(choice, Choice::Imessage | Choice::AppleMail | Choice::WhatsApp) {
            self.watch_access(choice, cx);
        }
        self.chat_panel = None;
        self._chat_sub = None;
        if let Some(panel) = crate::chat_setup::Panel::new(choice, self.rt.clone(), window, cx) {
            self._chat_sub = Some(panel.subscribe(window, cx, move |this, ev, cx| match ev {
                crate::chat_setup::ChatSetupEvent::Connected(config, message) => {
                    let mut config = (**config).clone();
                    if config.color.is_none() {
                        config.color = Some(choice.color_hex().into());
                    }
                    this.succeed(config, message.clone(), cx);
                }
            }));
            self.chat_panel = Some(panel);
        }
        let focus = match flow(choice, self.use_app_password) {
            Flow::Password => Some(self.f.address.clone()),
            Flow::Microsoft if !self.editing_microsoft => Some(self.f.ms_address.clone()),
            Flow::Beeper => Some(self.f.beeper_token.clone()),
            _ => None,
        };
        if let Some(i) = focus {
            i.update(cx, |s, cx| s.focus(window, cx));
        }
        cx.notify();
    }

    /// Re-checks access once a second while the iMessage or Apple Mail form is
    /// open, so it turns green as soon as Full Disk Access is on.
    fn watch_access(&mut self, choice: Choice, cx: &mut Context<Self>) {
        let job = self.job;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let ok = cx
                    .background_executor()
                    .spawn(async move {
                        match choice {
                            Choice::Imessage => birdsong_local::imessage::has_access(),
                            Choice::WhatsApp => birdsong_local::whatsapp::has_access(),
                            _ => applemail_access(),
                        }
                    })
                    .await;
                let live = this
                    .update(cx, |this, cx| {
                        if this.job != job {
                            return false;
                        }
                        let slot = match choice {
                            Choice::Imessage => &mut this.imessage_access,
                            Choice::WhatsApp => &mut this.whatsapp_access,
                            _ => &mut this.mail_access,
                        };
                        if *slot != ok {
                            *slot = ok;
                            cx.notify();
                        }
                        true
                    })
                    .unwrap_or(false);
                if !live {
                    break;
                }
            }
        })
        .detach();
    }

    fn back(&mut self, cx: &mut Context<Self>) {
        self.job += 1;
        self.choice = None;
        self.status = None;
        self.connecting = false;
        self.show_server_fields = false;
        cx.notify();
    }

    fn current_flow(&self) -> Option<Flow> {
        self.choice.map(|c| flow(c, self.use_app_password))
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.current_flow() {
            Some(Flow::Password) => self.connect_password(window, cx),
            Some(Flow::Google) if self.editing_google => self.save_google(cx),
            Some(Flow::Microsoft) if self.editing_microsoft => self.save_microsoft(cx),
            Some(Flow::Microsoft) => self.connect_microsoft(window, cx),
            Some(Flow::Beeper) => self.connect_beeper(window, cx),
            _ => {}
        }
    }

    fn run<T: Send + 'static>(
        &mut self,
        working: String,
        fut: impl Future<Output = T> + Send + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
    ) {
        self.connecting = true;
        self.status = Some(Status::Working(working));
        let job = self.job;
        let rt = self.rt.clone();
        let task = cx.background_executor().spawn(async move { rt.spawn(fut).await });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.job != job {
                    return;
                }
                this.connecting = false;
                match result {
                    Ok(v) => done(this, v, window, cx),
                    Err(e) => this.status = Some(Status::Failure(format!("Setup stopped unexpectedly: {e}"))),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn succeed(&mut self, config: AccountConfig, message: String, cx: &mut Context<Self>) {
        self.status = Some(Status::Success(message));
        cx.emit(SetupEvent::Added(Box::new(config)));
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(1100)).await;
            let _ = this.update(cx, |_, cx| cx.emit(SetupEvent::Close));
        })
        .detach();
    }

    fn fail(&mut self, message: String) {
        self.status = Some(Status::Failure(message));
    }

    fn connect_password(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(choice) = self.choice else { return };
        let address = self.value(&self.f.address, cx).trim().to_string();
        let raw = self.value(&self.f.password, cx);
        if !can_connect(&address, &raw, self.connecting) {
            return;
        }
        let password = clean_password(&raw);
        if password != raw {
            self.set(&self.f.password, &password, window, cx);
        }
        if choice == Choice::Matrix {
            return self.connect_matrix(address, password, window, cx);
        }
        if !address.contains('@') {
            self.fail("That does not look like an email address.".into());
            cx.notify();
            return;
        }
        let manual = self.show_server_fields.then(|| {
            overrides(
                &self.value(&self.f.imap_host, cx),
                &self.value(&self.f.imap_port, cx),
                &self.value(&self.f.username, cx),
                &self.value(&self.f.smtp_host, cx),
                &self.value(&self.f.smtp_port, cx),
            )
        });
        let label = mail_label(choice);
        let secrets = birdsong_mail::credentials::core_secrets();
        let color = if choice == Choice::OtherEmail { suggested_color(self.account_count) } else { choice.color_hex() };
        let working = format!("Signing in to {}…", birdsong_mail::autodiscovery::domain(&address));
        let fut = async move { birdsong_mail::setup::connect_password(&address, &password, label, manual.as_ref(), &secrets).await };
        self.run(working, fut, window, cx, move |this, result, window, cx| match result {
            Ok(PasswordOutcome::Connected(c)) => {
                let message = c.status_line();
                let mut config = c.config;
                config.color = Some(color.into());
                this.succeed(config, message, cx);
            }
            Ok(PasswordOutcome::Failed { error, guess }) => {
                if !this.show_server_fields {
                    let f = &this.f;
                    let (ih, ip, u, sh, sp) = (&f.imap_host, &f.imap_port, &f.username, &f.smtp_host, &f.smtp_port);
                    this.set(ih, guess.imap_host.as_deref().unwrap_or(""), window, cx);
                    this.set(ip, &guess.imap_port.unwrap_or(993).to_string(), window, cx);
                    this.set(u, guess.username.as_deref().unwrap_or(""), window, cx);
                    this.set(sh, guess.smtp_host.as_deref().unwrap_or(""), window, cx);
                    this.set(sp, &guess.smtp_port.unwrap_or(465).to_string(), window, cx);
                    this.show_server_fields = true;
                }
                this.fail(explain(choice, &error));
            }
            Err(e) => this.fail(explain(choice, &format!("{e:#}"))),
        });
    }

    fn connect_matrix(&mut self, address: String, password: String, window: &mut Window, cx: &mut Context<Self>) {
        let user_id = matrix_user_id(&address);
        let current = self.value(&self.f.homeserver, cx).trim().to_string();
        let manual = homeserver_edited(&current, &self.homeserver_auto).then_some(current);
        let working = if manual.is_some() { "Signing in…".to_string() } else { format!("Finding the homeserver for {user_id}…") };
        let fut = connect_matrix(user_id, password, manual);
        self.run(working, fut, window, cx, |this, outcome, window, cx| match outcome {
            MatrixOutcome::Connected(config) => {
                let hs = config.homeserver.clone().unwrap_or_default();
                this.homeserver_auto = hs.clone();
                let hf = this.f.homeserver.clone();
                this.set(&hf, &hs, window, cx);
                this.succeed(*config, format!("Connected to {}.", host_of(&hs)), cx);
            }
            MatrixOutcome::NeedHomeserver { discovered, error } => {
                if let Some(hs) = discovered {
                    this.homeserver_auto = hs.clone();
                    let hf = this.f.homeserver.clone();
                    this.set(&hf, &hs, window, cx);
                }
                this.show_server_fields = true;
                this.fail(error);
            }
            MatrixOutcome::Failed(e) => this.fail(explain(Choice::Matrix, &e)),
        });
    }

    fn save_google(&mut self, cx: &mut Context<Self>) {
        let (id, secret) = (self.value(&self.f.client_id, cx), self.value(&self.f.client_secret, cx));
        let mut apps = self.apps.clone();
        let result = apps.set_google(&id, &secret).and_then(|_| apps.save(&AppCredentials::default_path()));
        match result {
            Ok(()) => {
                self.apps = apps;
                self.editing_google = false;
                self.status = Some(Status::Success("Google client saved. Sign in below.".into()));
            }
            Err(e) => self.fail(format!("{e:#}")),
        }
        cx.notify();
    }

    fn connect_google(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.connecting {
            return;
        }
        if !self.apps.google_configured() {
            self.editing_google = true;
            cx.notify();
            return;
        }
        let apps = self.apps.clone();
        let secrets = birdsong_mail::credentials::core_secrets();
        let fut = async move { birdsong_mail::setup::connect_google(&apps, &system_opener(), &secrets).await };
        self.run("Waiting for Google in your browser…".into(), fut, window, cx, |this, result, _, cx| match result {
            Ok(c) => {
                let message = c.status_line();
                let mut config = c.config;
                config.color = Some(Choice::Gmail.color_hex().into());
                this.succeed(config, message, cx);
            }
            Err(e) => this.fail(format!("{e:#}")),
        });
    }

    fn save_microsoft(&mut self, cx: &mut Context<Self>) {
        let id = self.value(&self.f.ms_client, cx);
        if id.trim().is_empty() {
            return;
        }
        let mut apps = self.apps.clone();
        apps.set_microsoft(&id);
        match apps.save(&AppCredentials::default_path()) {
            Ok(()) => {
                self.apps = apps;
                self.editing_microsoft = false;
                self.status = None;
            }
            Err(e) => self.fail(format!("Could not save the app registration: {e:#}")),
        }
        cx.notify();
    }

    fn connect_microsoft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let address = self.value(&self.f.ms_address, cx).trim().to_lowercase();
        if !address.contains('@') || self.connecting {
            return;
        }
        let apps = self.apps.clone();
        let secrets = birdsong_mail::credentials::core_secrets();
        let fut = async move { birdsong_mail::setup::connect_microsoft(&apps, &address, &system_opener(), &secrets).await };
        self.run("Waiting for Microsoft in your browser…".into(), fut, window, cx, |this, result, _, cx| match result {
            Ok(c) => {
                let message = c.status_line();
                this.succeed(c.config, message, cx);
            }
            Err(e) => this.fail(format!("{e:#}")),
        });
    }

    fn connect_beeper(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let token = self.value(&self.f.beeper_token, cx).trim().to_string();
        if token.is_empty() || self.connecting {
            return;
        }
        let fut = async move {
            let networks = birdsong_matrix::BeeperClient::probe(&token).await?;
            birdsong_matrix::beeper::save_token(&token)?;
            anyhow::Ok(networks)
        };
        self.run("Checking…".into(), fut, window, cx, |this, result, _, cx| match result {
            Ok(networks) => this.succeed(beeper_config(), beeper_message(&networks), cx),
            Err(e) => this.fail(format!(
                "Couldn't reach Beeper Desktop: {e:#}. Make sure Beeper is open and the Desktop API is on."
            )),
        });
    }

    fn connect_applemail(&mut self, cx: &mut Context<Self>) {
        self.mail_access = applemail_access();
        if !self.mail_access {
            cx.notify();
            return;
        }
        self.succeed(applemail_config(), "Connected. Recent mail from Apple Mail is loading.".into(), cx);
    }

    fn connect_imessage(&mut self, cx: &mut Context<Self>) {
        self.imessage_access = birdsong_local::imessage::has_access();
        if !self.imessage_access {
            cx.notify();
            return;
        }
        self.succeed(imessage_config(), "Connected. Your recent conversations are loading.".into(), cx);
        cx.notify();
    }

    fn connect_whatsapp(&mut self, cx: &mut Context<Self>) {
        self.whatsapp_access = birdsong_local::whatsapp::has_access();
        if !self.whatsapp_access {
            cx.notify();
            return;
        }
        self.succeed(whatsapp_config(), "Connected. Your recent WhatsApp chats are loading.".into(), cx);
        cx.notify();
    }
}

impl Render for Setup {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx);
        let body = match self.choice {
            None => self.render_providers(&t, cx).into_any_element(),
            Some(c) => self.render_form(&t, c, cx),
        };
        let show_connect = self.current_flow() == Some(Flow::Password);
        let ready = can_connect(&self.value(&self.f.address, cx), &self.value(&self.f.password, cx), self.connecting);
        card(&t, "setup-card", 480.)
            .h(px(if self.choice.is_none() { 580. } else { 540. }))
            .child(self.render_header(&t, cx))
            .child(div().id("setup-body").flex_1().min_h_0().overflow_y_scroll().child(body))
            .child(
                div()
                    .px(px(18.))
                    .py(px(12.))
                    .border_t_1()
                    .border_color(t.divider)
                    .flex()
                    .items_center()
                    .child(button(&t, "setup-cancel", "Cancel", Kind::Ghost, false, cx.listener(|_, _, _, cx| cx.emit(SetupEvent::Close))))
                    .child(div().flex_1())
                    .when(show_connect, |d| {
                        d.child(button(
                            &t,
                            "setup-connect",
                            if self.connecting { "Connecting…" } else { "Connect" },
                            Kind::Primary,
                            !ready,
                            cx.listener(|this, _, w, cx| this.connect_password(w, cx)),
                        ))
                    }),
            )
    }
}

impl Setup {
    fn render_header(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let title = self.choice.map_or_else(|| "Add an account".to_string(), |c| format!("Connect {}", c.title()));
        div()
            .px(px(18.))
            .py(px(13.))
            .border_b_1()
            .border_color(t.divider)
            .flex()
            .items_center()
            .gap(px(10.))
            .when(self.choice.is_some(), |d| {
                d.child(
                    div()
                        .id("setup-back")
                        .text_size(px(16.))
                        .text_color(t.text2)
                        .cursor_pointer()
                        .child("‹")
                        .on_click(cx.listener(|this, _, _, cx| this.back(cx))),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(div().text_size(px(17.)).font_weight(FontWeight::SEMIBOLD).child(title))
                    .child(div().text_size(px(12.)).text_color(t.text3).child("Passwords stay on this Mac.")),
            )
    }

    fn render_providers(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        div().px(px(12.)).py(px(10.)).flex().flex_col().gap(px(3.)).children(Choice::ALL.into_iter().flat_map(|c| {
            let heading = match c {
                Choice::Gmail => Some("Email"),
                Choice::Imessage => Some("Chats"),
                _ => None,
            };
            let head = heading.map(|h| {
                div()
                    .px(px(10.))
                    .pt(px(if c == Choice::Gmail { 2. } else { 12. }))
                    .pb(px(2.))
                    .text_size(px(11.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.text4)
                    .child(h)
                    .into_any_element()
            });
            let row = div()
                .id(SharedString::from(format!("provider-{}", c.key())))
                .px(px(10.))
                .py(px(9.))
                .rounded(px(7.))
                .hover(|s| s.bg(t.hover))
                .cursor_pointer()
                .flex()
                .items_center()
                .gap(px(11.))
                .on_click(cx.listener(move |this, _, w, cx| this.select(c, w, cx)))
                .child(
                    div()
                        .w(px(20.))
                        .flex_none()
                        .text_size(px(14.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(hex(c.color_hex()))
                        .child(c.glyph()),
                )
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .gap(px(1.))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .child(div().text_size(px(13.5)).font_weight(FontWeight::MEDIUM).child(c.title()))
                                .when(c.is_beta(), |d| d.child(crate::accounts::beta_badge(t))),
                        )
                        .child(div().text_size(px(12.5)).text_color(t.text3).child(c.subtitle())),
                )
                .child(div().text_size(px(12.)).text_color(t.text3).child("›"))
                .into_any_element();
            head.into_iter().chain(std::iter::once(row))
        }))
    }

    fn render_form(&self, t: &Theme, choice: Choice, cx: &mut Context<Self>) -> AnyElement {
        let body = match flow(choice, self.use_app_password) {
            Flow::Google => self.render_google(t, cx),
            Flow::Microsoft => self.render_microsoft(t, cx),
            Flow::Beeper => self.render_beeper(t, cx),
            Flow::Imessage => self.render_imessage(t, cx),
            Flow::AppleMail => self.render_applemail(t, cx),
            Flow::WhatsApp => self.render_whatsapp(t, cx),
            Flow::Password => self.render_password(t, choice, cx),
            Flow::Chat => self.chat_panel.clone().map_or_else(|| div().into_any_element(), |p| p.view().into_any_element()),
        };
        div()
            .p(px(18.))
            .flex()
            .flex_col()
            .gap(px(14.))
            .when(choice.is_beta(), |d| {
                d.child(div().flex().items_center().gap(px(6.)).child(crate::accounts::beta_badge(t)).child(
                    div().text_size(px(12.)).text_color(t.text3).child(BETA_NOTE),
                ))
            })
            .child(body)
            .children(self.status.as_ref().map(|s| status_banner(t, s)))
            .into_any_element()
    }

    fn link(t: &Theme, id: &'static str, label: &'static str, url: &'static str) -> Stateful<Div> {
        button(t, id, format!("{label} ↗"), Kind::Link, false, move |_, _, cx| cx.open_url(url))
    }

    fn render_password(&self, t: &Theme, choice: Choice, cx: &mut Context<Self>) -> AnyElement {
        let matrix = choice == Choice::Matrix;
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .when(choice == Choice::Gmail, |d| {
                d.child(div().flex().flex_col().gap(px(6.)).children(GMAIL_STEPS.iter().enumerate().map(|(i, s)| step_row(t, i + 1, *s))))
            })
            .child(field(t, if matrix { "User ID" } else { "Email address" }, &self.f.address, false))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(field(t, choice.password_label(), &self.f.password, true))
                    .children(choice.app_password_url().map(|u| Self::link(t, "app-pw", "Create an app password", u).text_size(px(12.5)))),
            )
            .when(matrix, |d| {
                let open = self.show_server_fields;
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(
                            div()
                                .id("hs-toggle")
                                .text_size(px(12.))
                                .text_color(t.text2)
                                .cursor_pointer()
                                .child(if open { "▾ Homeserver" } else { "▸ Homeserver" })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.show_server_fields = !this.show_server_fields;
                                    cx.notify();
                                })),
                        )
                        .when(open, |d| {
                            d.child(field(t, "", &self.f.homeserver, false))
                                .child(div().text_size(px(12.)).text_color(t.text3).child("Left alone, this is discovered from your user ID."))
                        }),
                )
            })
            .when(!matrix && self.show_server_fields, |d| d.child(self.render_server_fields(t)))
            .when(choice == Choice::Gmail || choice == Choice::Outlook, |d| {
                let label = if choice == Choice::Gmail {
                    "Advanced: sign in with Google (needs your own Google Cloud client)"
                } else {
                    "Sign in with Microsoft instead"
                };
                d.child(button(t, "oauth-instead", label, Kind::Link, false, cx.listener(|this, _, _, cx| {
                    this.use_app_password = false;
                    this.status = None;
                    cx.notify();
                })))
            })
            .into_any_element()
    }

    fn render_server_fields(&self, t: &Theme) -> impl IntoElement {
        let pair = |a: Div, b: Div| div().flex().gap(px(9.)).child(div().flex_1().child(a)).child(div().w(px(74.)).child(b));
        div()
            .p(px(11.))
            .rounded(px(8.))
            .bg(t.hover)
            .flex()
            .flex_col()
            .gap(px(9.))
            .child(div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(t.text2).child("Server settings"))
            .child(field(t, "Username", &self.f.username, false))
            .child(pair(field(t, "IMAP", &self.f.imap_host, false), field(t, "Port", &self.f.imap_port, false)))
            .child(pair(field(t, "SMTP", &self.f.smtp_host, false), field(t, "Port", &self.f.smtp_port, false)))
    }

    fn app_password_link(&self, t: &Theme, cx: &mut Context<Self>) -> Stateful<Div> {
        let label = if self.choice == Some(Choice::Gmail) { "Use an app password (simpler)" } else { "Use an app password instead" };
        button(t, "use-app-pw", label, Kind::Link, false, cx.listener(|this, _, w, cx| {
            this.use_app_password = true;
            this.status = None;
            this.f.address.update(cx, |s, cx| s.focus(w, cx));
            cx.notify();
        }))
        .text_size(px(12.5))
    }

    fn render_google(&self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        if self.editing_google {
            let ready = !self.value(&self.f.client_id, cx).trim().is_empty() && !self.value(&self.f.client_secret, cx).trim().is_empty();
            const STEPS: [&str; 6] = [
                "Create or pick any project.",
                "APIs & Services → Library → enable the Gmail API.",
                "OAuth consent screen → External → add yourself as a test user.",
                "On the same screen, press Publish app so the status reads In production. In Testing, Google expires your sign-in every 7 days.",
                "Credentials → Create credentials → OAuth client ID → Desktop app.",
                "Copy the client ID and secret below.",
            ];
            return div()
                .flex()
                .flex_col()
                .gap(px(12.))
                .child(div().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).child("One-time setup"))
                .child(div().text_size(px(12.5)).text_color(t.text2).child(
                    "Google only issues tokens to a registered app. Create a free Desktop client once and every Google account you add afterwards is a single click.",
                ))
                .child(
                    div()
                        .p(px(10.))
                        .rounded(px(8.))
                        .bg(t.hover)
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .children(STEPS.iter().enumerate().map(|(i, s)| step_row(t, i + 1, *s))),
                )
                .child(Self::link(t, "gcp", "Open Google Cloud Console", "https://console.cloud.google.com/apis/credentials").text_size(px(12.5)))
                .child(field(t, "Client ID", &self.f.client_id, false))
                .child(field(t, "Client secret", &self.f.client_secret, true))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(12.))
                        .child(button(t, "g-save", "Save and continue", Kind::Primary, !ready, cx.listener(|this, _, _, cx| this.save_google(cx))))
                        .child(self.app_password_link(t, cx)),
                )
                .into_any_element();
        }
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(div().text_size(px(13.)).text_color(t.text2).child(
                "Sign in through Google in your browser. Birdsong never sees your password, and there is no app password to create.",
            ))
            .child(wide(button(
                t,
                "g-signin",
                if self.connecting { "Waiting for Google…" } else { "Sign in with Google ↗" },
                Kind::Primary,
                self.connecting,
                cx.listener(|this, _, w, cx| this.connect_google(w, cx)),
            )))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(self.app_password_link(t, cx))
                    .child(
                        button(t, "g-change", "Change Google client", Kind::Link, false, cx.listener(|this, _, _, cx| {
                            this.editing_google = true;
                            cx.notify();
                        }))
                        .text_size(px(12.5))
                        .text_color(t.text3),
                    ),
            )
            .into_any_element()
    }

    fn render_microsoft(&self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        if self.editing_microsoft {
            const STEPS: [&str; 5] = [
                "Open App registrations in Microsoft Entra and choose New registration.",
                "Name it Birdsong and pick Accounts in any organizational directory and personal Microsoft accounts.",
                "Under Redirect URI choose Public client/native and enter http://localhost.",
                "In API permissions choose Add a permission → APIs my organization uses → Office 365 Exchange Online → Delegated permissions, and tick IMAP.AccessAsUser.All and SMTP.Send. Then add Microsoft Graph → Delegated → offline_access.",
                "Copy the Application (client) ID from the overview page.",
            ];
            let ready = !self.value(&self.f.ms_client, cx).trim().is_empty();
            return div()
                .flex()
                .flex_col()
                .gap(px(14.))
                .child(div().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).child("One-time setup"))
                .child(div().text_size(px(13.)).text_color(t.text2).child(
                    "Microsoft only signs in registered apps. Register a free one for yourself (about two minutes), then every Outlook account you add reuses it.",
                ))
                .child(div().flex().flex_col().gap(px(8.)).children(STEPS.iter().enumerate().map(|(i, s)| step_row(t, i + 1, *s))))
                .child(
                    Self::link(
                        t,
                        "entra",
                        "Open App registrations",
                        "https://entra.microsoft.com/#view/Microsoft_AAD_RegisteredApps/ApplicationsListBlade",
                    )
                    .text_size(px(12.5)),
                )
                .child(field(t, "", &self.f.ms_client, false))
                .child(wide(button(t, "ms-save", "Save", Kind::Primary, !ready, cx.listener(|this, _, _, cx| this.save_microsoft(cx)))))
                .child(self.app_password_link(t, cx))
                .into_any_element();
        }
        let ready = self.value(&self.f.ms_address, cx).contains('@') && !self.connecting;
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(div().text_size(px(13.)).text_color(t.text2).child(
                "Sign in through Microsoft in your browser. Works with Outlook.com, Hotmail and Microsoft 365 work or school accounts. Birdsong never sees your password.",
            ))
            .child(field(t, "", &self.f.ms_address, false))
            .child(wide(button(
                t,
                "ms-signin",
                if self.connecting { "Waiting for Microsoft…" } else { "Sign in with Microsoft ↗" },
                Kind::Primary,
                !ready,
                cx.listener(|this, _, w, cx| this.connect_microsoft(w, cx)),
            )))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(self.app_password_link(t, cx))
                    .child(
                        button(t, "ms-change", "Change app registration", Kind::Link, false, cx.listener(|this, _, _, cx| {
                            this.editing_microsoft = true;
                            cx.notify();
                        }))
                        .text_size(px(12.))
                        .text_color(t.text3),
                    ),
            )
            .into_any_element()
    }

    fn render_beeper(&self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let ready = !self.value(&self.f.beeper_token, cx).trim().is_empty() && !self.connecting;
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(div().text_size(px(13.)).text_color(t.text2).child(
                "Beeper Desktop bridges WhatsApp, Instagram, Messenger, Discord, LinkedIn, Signal, Telegram and more. Birdsong talks to it on this Mac, so your chats never pass through another server.",
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(step_row(t, 1, "Install Beeper Desktop and sign in to the networks you use."))
                    .child(step_row(t, 2, "In Beeper, open Settings → Developers and turn on the Desktop API."))
                    .child(step_row(t, 3, "Create an access token there and paste it below.")),
            )
            .child(Self::link(t, "beeper-dl", "Download Beeper Desktop", "https://www.beeper.com/download").text_size(px(12.5)))
            .child(field(t, "", &self.f.beeper_token, true))
            .child(wide(button(
                t,
                "beeper-connect",
                if self.connecting { "Checking…" } else { "Connect Beeper" },
                Kind::Primary,
                !ready,
                cx.listener(|this, _, w, cx| this.connect_beeper(w, cx)),
            )))
            .into_any_element()
    }

    fn render_applemail(&self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let access = self.mail_access;
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(div().text_size(px(13.)).text_color(t.text2).child(
                "Birdsong reads the mail that Apple Mail already downloads, for every account set up in Mail, with no separate sign-in. Replies go out through Mail, only after you approve them.",
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(step_row(t, 1, "Add your accounts in Mail (Mail › Settings › Accounts) and let them download."))
                    .child(step_row(t, 2, "Give Birdsong Full Disk Access so it can read Mail's index."))
                    .child(step_row(t, 3, "Keep Mail running when you want to send; Birdsong won't open it for you.")),
            )
            .child(
                div()
                    .p(px(10.))
                    .rounded(px(8.))
                    .bg(t.field)
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().text_color(if access { t.live } else { t.text3 }).child(if access { "✓" } else { "•" }))
                    .child(div().flex_1().text_size(px(13.)).font_weight(FontWeight::MEDIUM).child(if access {
                        "Birdsong can read Apple Mail"
                    } else {
                        "Waiting: Full Disk Access is off, or Mail has no accounts yet"
                    }))
                    .when(!access, |d| {
                        d.child(button(t, "mail-fda-open", "Open Settings", Kind::Ghost, false, |_, _, cx| {
                            cx.open_url(birdsong_local::disk_access::SETTINGS_URL)
                        }))
                    }),
            )
            .child(wide(button(t, "mail-connect", "Connect Apple Mail", Kind::Primary, !access, cx.listener(|this, _, _, cx| {
                this.connect_applemail(cx)
            }))))
            .child(note(t, "Mail from the last 45 days loads first. Nothing is sent until you approve it."))
            .into_any_element()
    }

    fn render_whatsapp(&self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let access = self.whatsapp_access;
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(div().text_size(px(13.)).text_color(t.text2).child(
                "Birdsong reads the chats that WhatsApp for Mac keeps on this Mac. It never connects to WhatsApp's servers itself. To send, Birdsong opens the chat in WhatsApp with your text, and you press Send there.",
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(step_row(t, 1, "Install WhatsApp for Mac and link it to your phone."))
                    .child(step_row(t, 2, "Give Birdsong Full Disk Access so it can read WhatsApp's chats."))
                    .child(step_row(t, 3, "Come back here. This form checks by itself and turns green.")),
            )
            .child(
                div()
                    .p(px(10.))
                    .rounded(px(8.))
                    .bg(t.field)
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().text_color(if access { t.live } else { t.text3 }).child(if access { "✓" } else { "•" }))
                    .child(div().flex_1().text_size(px(13.)).font_weight(FontWeight::MEDIUM).child(if access {
                        "Birdsong can read WhatsApp"
                    } else {
                        "Waiting: WhatsApp for Mac is not set up, or Full Disk Access is off"
                    }))
                    .when(!access, |d| {
                        d.child(button(t, "wa-fda-open", "Open Settings", Kind::Ghost, false, |_, _, cx| {
                            cx.open_url(birdsong_local::disk_access::SETTINGS_URL)
                        }))
                    }),
            )
            .child(wide(button(t, "wa-connect", "Connect WhatsApp", Kind::Primary, !access, cx.listener(|this, _, _, cx| {
                this.connect_whatsapp(cx)
            }))))
            .child(note(t, "Only what WhatsApp for Mac has synced from your phone shows up, usually recent chats."))
            .into_any_element()
    }

    fn render_imessage(&self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let access = self.imessage_access;
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(div().text_size(px(13.)).text_color(t.text2).child(
                "Birdsong reads Messages on this Mac directly. Sending goes through the Messages app, and only after you approve each message.",
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(step_row(t, 1, "Sign in to Messages with your Apple ID on this Mac."))
                    .child(step_row(t, 2, "Give Birdsong Full Disk Access so it can read the Messages database."))
                    .child(step_row(t, 3, "Come back here. This form checks by itself and turns green.")),
            )
            .child(
                div()
                    .p(px(10.))
                    .rounded(px(8.))
                    .bg(t.field)
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().text_color(if access { t.live } else { t.text3 }).child(if access { "✓" } else { "•" }))
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(13.))
                            .font_weight(FontWeight::MEDIUM)
                            .child(if access { "Birdsong can read Messages" } else { "Waiting for Full Disk Access…" }),
                    )
                    .when(!access, |d| {
                        d.child(button(t, "fda-open", "Open Settings", Kind::Ghost, false, |_, _, cx| {
                            cx.open_url(birdsong_local::disk_access::SETTINGS_URL)
                        }))
                    }),
            )
            .child(wide(button(t, "imsg-connect", "Connect iMessage", Kind::Primary, !access, cx.listener(|this, _, _, cx| {
                this.connect_imessage(cx)
            }))))
            .child(note(t, "Nothing is sent from Birdsong until you approve it in Drafts to approve."))
            .into_any_element()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::{AccountConfig, Choice, ConfigKind, Flow, MATRIX_DEFAULT, app_password_first, beeper_config, is_beta_kind, beeper_message, can_connect, clean_password, explain, flow, homeserver_edited, host_of, imessage_config, mail_label, matrix_config, matrix_user_id, overrides, parse_port};

    #[test]
    fn flows_follow_choice_and_toggle() {
        assert_eq!(flow(Choice::Gmail, false), Flow::Google);
        assert_eq!(flow(Choice::Gmail, true), Flow::Password);
        assert_eq!(flow(Choice::Outlook, false), Flow::Microsoft);
        assert_eq!(flow(Choice::Outlook, true), Flow::Password);
        assert_eq!(flow(Choice::Beeper, true), Flow::Beeper);
        assert_eq!(flow(Choice::Imessage, false), Flow::Imessage);
        assert_eq!(flow(Choice::Matrix, false), Flow::Password);
        assert_eq!(flow(Choice::Icloud, false), Flow::Password);
    }

    #[test]
    fn gmail_opens_on_the_app_password_and_outlook_on_sign_in() {
        assert_eq!(flow(Choice::Gmail, app_password_first(Choice::Gmail)), Flow::Password);
        assert_eq!(flow(Choice::Outlook, app_password_first(Choice::Outlook)), Flow::Microsoft);
    }

    #[test]
    fn built_in_chat_platforms_are_beta() {
        let beta: Vec<Choice> = Choice::ALL.into_iter().filter(|c| c.is_beta()).collect();
        assert_eq!(beta, [Choice::Telegram, Choice::Slack, Choice::Teams, Choice::GoogleChat]);
        assert!(is_beta_kind(ConfigKind::Teams) && is_beta_kind(ConfigKind::Googlechat));
        assert!(!is_beta_kind(ConfigKind::Imap) && !is_beta_kind(ConfigKind::Beeper));
    }

    #[test]
    fn connect_needs_both_fields() {
        assert!(!can_connect("", "pw", false));
        assert!(!can_connect("  ", "pw", false));
        assert!(!can_connect("a@b.c", "", false));
        assert!(!can_connect("a@b.c", "pw", true));
        assert!(can_connect("a@b.c", "pw", false));
    }

    #[test]
    fn app_passwords_lose_their_spaces() {
        assert_eq!(clean_password("abcd efgh\tijkl mnop\n"), "abcdefghijklmnop");
    }

    #[test]
    fn matrix_ids_get_an_at() {
        assert_eq!(matrix_user_id(" you:matrix.org "), "@you:matrix.org");
        assert_eq!(matrix_user_id("@you:matrix.org"), "@you:matrix.org");
    }

    #[test]
    fn ports_and_overrides() {
        assert_eq!(parse_port(" 993 ", 1), 993);
        assert_eq!(parse_port("0", 465), 465);
        assert_eq!(parse_port("nope", 465), 465);
        let o = overrides(" imap.example.org ", "x", "", "", "587");
        assert_eq!(o.imap_host.as_deref(), Some("imap.example.org"));
        assert_eq!(o.imap_port, Some(993));
        assert_eq!(o.username, None);
        assert_eq!(o.smtp_host.as_deref(), Some(""));
        assert_eq!(o.smtp_port, Some(587));
    }

    #[test]
    fn homeserver_edit_detection() {
        assert!(!homeserver_edited("https://matrix.org", MATRIX_DEFAULT));
        assert!(!homeserver_edited("", MATRIX_DEFAULT));
        assert!(homeserver_edited("https://hs.example.org", MATRIX_DEFAULT));
        assert!(!homeserver_edited("https://hs.example.org ", "https://hs.example.org"));
    }

    #[test]
    fn hosts_from_urls() {
        assert_eq!(host_of("https://matrix.example.org"), "matrix.example.org");
        assert_eq!(host_of("https://hs.example.org:8448/path"), "hs.example.org");
        assert_eq!(host_of("hs.example.org"), "hs.example.org");
    }

    #[test]
    fn errors_are_explained() {
        assert!(explain(Choice::Gmail, "NO [AUTHENTICATIONFAILED] Invalid credentials").contains("app password"));
        assert!(explain(Choice::Icloud, "authentication failed").contains("app-specific"));
        assert!(explain(Choice::Matrix, "M_FORBIDDEN: Forbidden").contains("rejected that user ID"));
        assert!(explain(Choice::Fastmail, "Invalid credentials").starts_with("The server rejected"));
        assert!(explain(Choice::Outlook, "NO LOGIN failed.").contains("Sign in with Microsoft"));
        assert!(explain(Choice::OtherEmail, "connection timed out").starts_with("Could not reach"));
        assert!(explain(Choice::OtherEmail, "Connection refused (os error 61)").starts_with("The server refused the connection."));
        assert!(explain(Choice::OtherEmail, "invalid peer certificate: UnknownIssuer").starts_with("Could not make a secure connection"));
        assert_eq!(explain(Choice::OtherEmail, "something else"), "Could not connect to this account.\nDetails: something else");
        assert_eq!(explain(Choice::OtherEmail, " "), "Could not connect to this account.");
    }

    #[test]
    fn beeper_summary_dedups() {
        let n = vec!["whatsapp".to_string(), "discord".into(), "whatsapp".into()];
        assert_eq!(beeper_message(&n), "Connected. Syncing discord, whatsapp.");
        assert_eq!(beeper_message(&[]), "Connected. Syncing your chats.");
    }

    #[test]
    fn local_and_matrix_configs() {
        let b = beeper_config();
        assert_eq!((b.id.as_str(), b.kind), ("beeper", ConfigKind::Beeper));
        let i = imessage_config();
        assert_eq!((i.id.as_str(), i.kind, i.address.as_str()), ("imessage", ConfigKind::Imessage, "me"));
        let m = matrix_config("@you:example.org", "https://hs.example.org");
        assert_eq!(m.kind, ConfigKind::Matrix);
        assert_eq!(m.label, "hs.example.org");
        assert_eq!(m.id, AccountConfig::make_id("matrix", "@you:example.org"));
        assert_eq!(m.homeserver.as_deref(), Some("https://hs.example.org"));
        let json = serde_json_roundtrip(&m);
        assert_eq!(json.homeserver, m.homeserver);
    }

    fn serde_json_roundtrip(c: &AccountConfig) -> AccountConfig {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        birdsong_core::Configuration { accounts: vec![c.clone()], ..Default::default() }.write(&path).unwrap();
        birdsong_core::Configuration::load(&path).unwrap().accounts.remove(0)
    }

    #[test]
    fn labels_and_metadata() {
        assert_eq!(mail_label(Choice::OtherEmail), None);
        assert_eq!(mail_label(Choice::Fastmail), Some("Fastmail"));
        assert_eq!(Choice::Gmail.password_label(), "App password");
        assert_eq!(Choice::OtherEmail.password_label(), "Password");
        for c in Choice::ALL {
            assert!(c.color_hex().starts_with('#'));
            assert!(!c.title().is_empty());
        }
        assert!(birdsong_mail::autodiscovery::built_in(&format!("x@{}", Choice::Fastmail.default_domain())).is_some());
    }
}
