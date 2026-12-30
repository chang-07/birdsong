use std::path::{Path, PathBuf};

use birdsong_core::{AccountConfig, AccountStatus, AuthMethod, ConfigKind, Configuration, ConnectorState, Space, paths};
use gpui_kit::component::input::InputState;
use gpui_kit::component::Sizable;
use gpui_kit::prelude::*;
use gpui_kit::*;
use gpui_kit::base::FocusTrapElement as _;

#[allow(unused_imports)]
use crate::zoom::px;

use crate::keys::{KeyEvent, KeyImport};
use crate::model::Model;
use crate::onboarding::Onboarding;
use crate::setup::{Choice, Setup, SetupEvent, Status};
use crate::theme::{Theme, hex, tint};

actions!(accounts, [OpenAccounts, ShowOnboarding]);

pub struct AccountBook {
    path: PathBuf,
    pub config: Configuration,
    /// Why config.json couldn't be read. While set, `config` is a placeholder and
    /// saving would overwrite the user's real file, so saves are refused.
    load_error: Option<String>,
}

impl AccountBook {
    pub fn load(path: PathBuf) -> Self {
        match Configuration::load(&path) {
            Ok(config) => Self { path, config, load_error: None },
            Err(e) => {
                tracing::warn!("could not read {}: {e:#}", path.display());
                Self { path, config: Configuration::default(), load_error: Some(format!("{e:#}")) }
            }
        }
    }

    pub fn accounts(&self) -> &[AccountConfig] {
        &self.config.accounts
    }

    fn spaces(&self) -> std::collections::HashMap<String, Space> {
        self.accounts().iter().map(|a| (a.id.clone(), a.space())).collect()
    }

    /// The reason saving is refused, if it is.
    pub fn blocked(&self) -> Option<&str> {
        self.load_error.as_deref()
    }

    /// If the file was unreadable, try once more: the user may have fixed or
    /// removed it. Errors while it is still broken.
    fn ready_to_save(&mut self) -> anyhow::Result<()> {
        let Some(why) = self.load_error.clone() else { return Ok(()) };
        match Configuration::load(&self.path) {
            Ok(config) => {
                self.config = config;
                self.load_error = None;
                Ok(())
            }
            Err(e) => anyhow::bail!(
                "Birdsong can't read your account list, so it won't overwrite it. Fix or delete the file, then try again.\nDetails: {} ({why}; {e:#})",
                self.path.display()
            ),
        }
    }

    pub fn upsert(&mut self, mut account: AccountConfig) -> anyhow::Result<()> {
        self.ready_to_save()?;
        // Signing in again must not lose the user's Personal or Work choice.
        if account.space.is_none() {
            account.space = self.config.accounts.iter().find(|a| a.id == account.id).and_then(|a| a.space);
        }
        self.config.accounts.retain(|a| a.id != account.id);
        self.config.accounts.push(account);
        self.config.write(&self.path)
    }

    pub fn set_space(&mut self, id: &str, space: Space) -> anyhow::Result<()> {
        self.ready_to_save()?;
        if let Some(a) = self.config.accounts.iter_mut().find(|a| a.id == id) {
            a.space = Some(space);
        }
        self.config.write(&self.path)
    }

    pub fn remove(&mut self, id: &str) -> anyhow::Result<Option<AccountConfig>> {
        self.ready_to_save()?;
        let removed = self.config.accounts.iter().position(|a| a.id == id).map(|i| self.config.accounts.remove(i));
        self.config.write(&self.path)?;
        Ok(removed)
    }
}

/// Read the config. If it is unreadable, keep a timestamped copy of the file and
/// start with no accounts instead of exiting; `AccountBook` then refuses to save.
pub fn read_config(path: &Path) -> (Configuration, Option<String>) {
    match Configuration::load(path) {
        Ok(config) => (config, None),
        Err(e) => {
            let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S").to_string();
            let copy = Configuration::back_up_bad_file(path, &stamp);
            let problem = bad_config_message(path, &e, copy.as_deref().map_err(|e| e.to_string()));
            tracing::error!("{problem}");
            (Configuration::default(), Some(problem))
        }
    }
}

pub fn bad_config_message(path: &Path, error: &anyhow::Error, copy: Result<&Path, String>) -> String {
    let saved = match copy {
        Ok(p) => format!("A copy was saved as {}.", p.display()),
        Err(why) => format!("A copy could not be saved ({why})."),
    };
    format!(
        "Birdsong couldn't read your account list, so no accounts are loaded. Nothing will be saved until the file is \
         fixed or removed. Fix or delete it, then quit and reopen Birdsong.\n\nDetails: {}: {error:#}. {saved}",
        path.display()
    )
}

/// Deletes the Keychain items a removed account leaves behind: the Matrix crypto store
/// passphrase, and the Beeper token when no Beeper account is left.
fn forget_keychain_items(id: &str, kind: Option<ConfigKind>, last_beeper: bool) {
    if matches!(kind, Some(ConfigKind::Matrix | ConfigKind::Beeper)) {
        birdsong_matrix::crypto::forget_store_passphrase(&birdsong_matrix::matrix::crypto_dir(id));
    }
    if kind == Some(ConfigKind::Beeper) && last_beeper {
        birdsong_matrix::beeper::delete_token();
    }
}

pub fn status_text(status: &AccountStatus) -> String {
    if status.state == ConnectorState::Error
        && let Some(detail) = &status.detail
    {
        return detail.clone();
    }
    match status.state {
        ConnectorState::Live => "Connected",
        ConnectorState::Connecting => "Connecting…",
        ConnectorState::Error => "Disconnected",
        ConnectorState::Idle => "Idle",
    }
    .into()
}

pub fn suggested_color(index: usize) -> &'static str {
    const PALETTE: [&str; 6] = ["#2383E2", "#4DAB6D", "#D9A33D", "#9A6DD7", "#E16259", "#529CCA"];
    PALETTE.get(index % PALETTE.len()).copied().unwrap_or("#2383E2")
}

pub fn onboarded_marker(dir: &Path) -> PathBuf {
    dir.join("onboarded")
}

/// Exists from the first launch until onboarding is finished. macOS restarts the app
/// when Full Disk Access is turned on, and by then accounts can be connected already.
fn started_marker(dir: &Path) -> PathBuf {
    dir.join("onboarding")
}

pub fn needs_onboarding(accounts: &[AccountConfig], dir: &Path, snapshot: bool) -> bool {
    (accounts.is_empty() || started_marker(dir).exists()) && !snapshot && !onboarded_marker(dir).exists()
}

pub fn mark_onboarding_started(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    std::fs::write(started_marker(dir), b"1")
}

/// The apps on this Mac that need only Full Disk Access, as accounts ready to add:
/// those with data Birdsong can read that are not in `accounts` yet.
fn local_apps(accounts: &[AccountConfig], readable: impl Fn(ConfigKind) -> bool) -> Vec<AccountConfig> {
    [crate::setup::imessage_config(), crate::setup::applemail_config(), crate::setup::whatsapp_config()]
        .into_iter()
        .filter(|c| !accounts.iter().any(|a| a.kind == c.kind) && readable(c.kind))
        .collect()
}

fn local_app_readable(kind: ConfigKind) -> bool {
    match kind {
        ConfigKind::Imessage => birdsong_local::imessage::has_access(),
        ConfigKind::Applemail => crate::setup::applemail_access(),
        ConfigKind::Whatsapp => birdsong_local::whatsapp::has_access(),
        _ => false,
    }
}

pub fn mark_onboarded(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    std::fs::write(onboarded_marker(dir), b"1")?;
    match std::fs::remove_file(started_marker(dir)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

pub enum AccountsEvent {
    Closed,
}

impl EventEmitter<AccountsEvent> for AccountsUi {}

pub struct AccountsUi {
    model: Entity<Model>,
    pub book: AccountBook,
    support: PathBuf,
    focus: FocusHandle,
    focus_pending: bool,
    pub(crate) onboarding: Option<Onboarding>,
    /// First-run onboarding still has to connect the apps on this Mac. Reopening the
    /// welcome pages later never does, so an account the user removed stays removed.
    connect_local: bool,
    accounts_open: bool,
    setup: Option<Entity<Setup>>,
    keys: Option<Entity<KeyImport>>,
    pending_removal: Option<AccountConfig>,
    _subs: Vec<Subscription>,
}

impl AccountsUi {
    pub fn new(model: Entity<Model>, cx: &mut Context<Self>) -> Self {
        let support = paths::support_dir();
        let book = AccountBook::load(paths::config());
        let snapshot = std::env::var_os("BIRDSONG_SNAPSHOT_DIR").is_some();
        let first_run = needs_onboarding(book.accounts(), &support, snapshot);
        let onboarding = first_run.then(|| {
            if let Err(e) = mark_onboarding_started(&support) {
                tracing::warn!("could not record that onboarding started: {e}");
            }
            // Access that is on already means macOS restarted Birdsong after the switch
            // was turned on, so go on from there.
            let mut o = Onboarding::new(crate::onboarding::WELCOME);
            if o.disk_access {
                o.step = crate::onboarding::CONNECT;
            }
            o
        });
        let spaces = book.spaces();
        model.update(cx, |m, cx| m.set_spaces(spaces, cx));
        let subs = vec![cx.observe(&model, |_, _, cx| cx.notify())];
        if onboarding.is_some() && !snapshot {
            Self::watch_disk_access(cx);
        }
        Self {
            model,
            book,
            support,
            focus: cx.focus_handle(),
            focus_pending: onboarding.is_some(),
            onboarding,
            connect_local: first_run,
            accounts_open: false,
            setup: None,
            keys: None,
            pending_removal: None,
            _subs: subs,
        }
    }

    pub fn is_open(&self) -> bool {
        self.onboarding.is_some() || self.accounts_open || self.setup.is_some() || self.keys.is_some()
    }

    /// Puts focus back on the sheet, so typing does not reach the page behind it.
    pub fn refocus(&self, window: &mut Window, cx: &mut App) {
        window.focus(&self.focus, cx);
    }

    pub fn open_accounts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.accounts_open = true;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub fn show_onboarding(&mut self, step: usize, window: &mut Window, cx: &mut Context<Self>) {
        let was_open = self.onboarding.is_some();
        self.onboarding = Some(Onboarding::new(step));
        if !was_open {
            Self::watch_disk_access(cx);
        }
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// Checks Full Disk Access once a second while onboarding is open, so the
    /// access step turns green as soon as the user flips the switch.
    fn watch_disk_access(cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                // What to connect, if this pass finds that access is on.
                let Ok(todo) = this.read_with(cx, |a, _| a.connect_local.then(|| a.book.accounts().to_vec())) else { break };
                let (granted, found) = cx
                    .background_executor()
                    .spawn(async move {
                        let granted = birdsong_local::disk_access::granted();
                        let found = todo.filter(|_| granted).map(|accounts| local_apps(&accounts, local_app_readable));
                        (granted, found)
                    })
                    .await;
                let open = this
                    .update(cx, |a, cx| {
                        if a.onboarding.is_none() {
                            return false;
                        }
                        if let Some(found) = found {
                            a.connect_local = false;
                            for config in found {
                                // Not if the user connected it by hand in the meantime.
                                if !a.book.accounts().iter().any(|b| b.kind == config.kind) {
                                    a.add_account(config, cx);
                                }
                            }
                        }
                        let Some(o) = a.onboarding.as_mut() else { return false };
                        if o.disk_access != granted {
                            o.disk_access = granted;
                            cx.notify();
                        }
                        true
                    })
                    .unwrap_or(false);
                if !open {
                    break;
                }
                cx.background_executor().timer(std::time::Duration::from_secs(1)).await;
            }
        })
        .detach();
    }

    pub fn set_space(&mut self, id: &str, space: Space, cx: &mut Context<Self>) {
        if let Err(e) = self.book.set_space(id, space) {
            self.model.update(cx, |m, cx| {
                m.error = Some(format!("Couldn't save the account list: {e:#}"));
                cx.notify();
            });
        }
        self.sync_spaces(cx);
        cx.notify();
    }

    fn sync_spaces(&self, cx: &mut Context<Self>) {
        let spaces = self.book.spaces();
        self.model.update(cx, |m, cx| m.set_spaces(spaces, cx));
    }

    /// The Personal / Work choice of one account.
    pub fn space_toggle(t: &Theme, account: &AccountConfig, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let current = account.space();
        div()
            .flex_none()
            .p(px(2.))
            .rounded(px(7.))
            .bg(t.hover)
            .flex()
            .children(Space::ALL.map(|s| {
                let id = account.id.clone();
                let key = SharedString::from(format!("space-{}-{id}", s.name()));
                segment(t, key, s.name(), format!("{} is {}", account.label, s.name()), s == current)
                    .px(px(8.))
                    .on_click(cx.listener(move |this, _, _, cx| this.set_space(&id, s, cx)))
            }))
    }

    pub fn open_setup(&mut self, choice: Option<Choice>, window: &mut Window, cx: &mut Context<Self>) {
        // Some forms start without a text field. Without this, typing went to the chat behind.
        window.focus(&self.focus, cx);
        let rt = self.model.read(cx).engine.runtime().clone();
        let count = self.book.accounts().len();
        let setup = cx.new(|cx| Setup::new(rt, choice, count, window, cx));
        self._subs.push(cx.subscribe_in(&setup, window, |this, _, ev: &SetupEvent, window, cx| match ev {
            SetupEvent::Added(config) => this.add_account((**config).clone(), cx),
            SetupEvent::Close => this.close_setup(window, cx),
        }));
        self.setup = Some(setup);
        cx.notify();
    }

    pub fn open_keys(&mut self, account: AccountConfig, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        let engine = self.model.read(cx).engine.clone();
        let keys = cx.new(|cx| KeyImport::new(engine, account, window, cx));
        self._subs.push(cx.subscribe_in(&keys, window, |this, _, ev: &KeyEvent, window, cx| match ev {
            KeyEvent::Close => {
                this.keys = None;
                this.after_close(window, cx);
            }
        }));
        self.keys = Some(keys);
        cx.notify();
    }

    fn close_setup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.setup = None;
        self.after_close(window, cx);
    }

    fn after_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_open() {
            window.focus(&self.focus, cx);
        } else {
            cx.emit(AccountsEvent::Closed);
        }
        cx.notify();
    }

    pub fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.pending_removal.take().is_some() {
            cx.notify();
            return true;
        }
        if self.keys.take().is_some() || self.setup.take().is_some() {
            self.after_close(window, cx);
            return true;
        }
        if self.accounts_open {
            self.accounts_open = false;
            self.after_close(window, cx);
            return true;
        }
        false
    }

    pub fn finish_onboarding(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(e) = mark_onboarded(&self.support) {
            tracing::warn!("could not record onboarding: {e}");
        }
        self.onboarding = None;
        self.model.update(cx, |m, cx| {
            m.mode = crate::model::Mode::Inbox;
            cx.notify();
        });
        self.after_close(window, cx);
    }

    pub fn add_account(&mut self, config: AccountConfig, cx: &mut Context<Self>) {
        let saved = self.book.upsert(config.clone());
        if let (Err(e), Some(_)) = (&saved, self.book.blocked()) {
            // Starting an account that can't be saved would lose it at the next launch.
            self.model.update(cx, |m, cx| {
                m.error = Some(format!("Couldn't save the account: {e:#}"));
                cx.notify();
            });
            return;
        }
        self.model.update(cx, |m, cx| {
            if let Err(e) = saved {
                m.error = Some(format!("Couldn't save the account: {e:#}"));
            }
            if let Err(e) = m.engine.add_and_start(&config) {
                m.error = Some(format!("{e:#}"));
            }
            m.statuses = crate::companion::statuses(&m.engine);
            m.reload(cx);
            cx.notify();
        });
        self.sync_spaces(cx);
        cx.notify();
    }

    pub fn remove_account(&mut self, id: &str, cx: &mut Context<Self>) {
        let saved = self.book.remove(id);
        // Keychain items that outlive the account's own files. The Beeper token is shared,
        // so it stays while another Beeper account is still set up.
        let removed_kind = self.pending_kind(id, &saved);
        let last_beeper = !self.book.accounts().iter().any(|a| a.kind == ConfigKind::Beeper);
        self.model.update(cx, |m, cx| {
            if let Err(e) = &saved {
                m.error = Some(format!("Couldn't save the account list: {e:#}"));
            }
            // Stop it now so it leaves the lists at once; the database and disk work runs
            // off the UI thread, and the engine's Changed event reloads the view when done.
            m.engine.detach_account(id);
            let (engine, id_owned) = (m.engine.clone(), id.to_string());
            m.engine.runtime().spawn_blocking(move || {
                engine.purge_account(&id_owned);
                forget_keychain_items(&id_owned, removed_kind, last_beeper);
            });
            if m.account_filter.as_deref() == Some(id) {
                m.account_filter = None;
            }
            if m.thread.as_ref().is_some_and(|(c, _)| c.account_id == id) {
                m.selected = None;
                m.thread = None;
            }
            m.statuses = crate::companion::statuses(&m.engine);
            cx.notify();
        });
        self.sync_spaces(cx);
        cx.notify();
    }

    /// The kind of the account being removed: from the saved list, else from the confirm dialog.
    fn pending_kind(&self, id: &str, saved: &anyhow::Result<Option<AccountConfig>>) -> Option<ConfigKind> {
        match saved {
            Ok(Some(a)) => Some(a.kind),
            _ => self.pending_removal.as_ref().filter(|a| a.id == id).map(|a| a.kind),
        }
    }

    pub fn reconnect(&mut self, id: &str, cx: &mut Context<Self>) {
        self.model.update(cx, |m, cx| {
            m.engine.restart(id);
            m.statuses = crate::companion::statuses(&m.engine);
            cx.notify();
        });
    }
}

impl Render for AccountsUi {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx);
        let root = div().id("accounts-ui").key_context("Accounts").track_focus(&self.focus);
        if std::mem::take(&mut self.focus_pending) {
            window.focus(&self.focus, cx);
        }
        if !self.is_open() {
            return root.into_any_element();
        }
        let onboarding = self.onboarding.is_some().then(|| self.render_onboarding(&t, window, cx));
        let list = self.accounts_open.then(|| scrim(&t, "accounts-scrim").child(self.render_list(&t, cx)));
        let confirm = self.pending_removal.clone().map(|a| scrim(&t, "remove-scrim").child(self.render_confirm(&t, &a, cx)));
        root.absolute()
            .inset_0()
            .children(onboarding)
            .children(list)
            .when_some(self.setup.clone(), |d, s| d.child(scrim(&t, "setup-scrim").child(s)))
            .when_some(self.keys.clone(), |d, k| d.child(scrim(&t, "keys-scrim").child(k)))
            .children(confirm)
            // Tab and Shift-Tab stay inside the open sheet or onboarding page.
            .focus_trap("accounts-trap", &self.focus)
            .into_any_element()
    }
}

impl AccountsUi {
    fn render_onboarding(&mut self, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let accounts = self.book.accounts().to_vec();
        let Some(view) = self.onboarding.clone() else { return div().into_any_element() };
        view.render(t, &accounts, window, cx)
    }

    pub fn set_step(&mut self, step: usize, cx: &mut Context<Self>) {
        if let Some(o) = self.onboarding.as_mut() {
            o.step = step.min(crate::onboarding::FINISH);
            o.refresh();
        }
        cx.notify();
    }

    pub fn request_calendar(&mut self, cx: &mut Context<Self>) {
        let rt = self.model.read(cx).engine.runtime().clone();
        let task = cx.background_executor().spawn(async move { rt.spawn(birdsong_local::calendar::request_access()).await });
        cx.spawn(async move |this, cx| {
            let granted = matches!(task.await, Ok(true));
            let _ = this.update(cx, |a, cx| {
                if let Some(o) = a.onboarding.as_mut() {
                    o.calendar_granted = granted || birdsong_local::calendar::access() == birdsong_local::CalendarAccess::Granted;
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn render_list(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let statuses = self.model.read(cx).statuses.clone();
        let accounts = self.book.accounts().to_vec();
        let empty = accounts.is_empty();
        let mut rows = Vec::with_capacity(accounts.len());
        for a in accounts {
            let status = statuses.iter().find(|s| s.account.id == a.id).cloned();
            rows.push(self.render_row(t, a, status, cx));
        }
        card(t, "accounts-card", 620.)
            .h(px(460.))
            .child(
                div()
                    .p(px(20.))
                    .flex()
                    .items_center()
                    .border_b_1()
                    .border_color(t.divider)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(div().text_size(px(16.)).font_weight(FontWeight::SEMIBOLD).child("Accounts"))
                            .child(
                                div().text_size(px(12.)).text_color(t.text3).child("Choose Personal or Work for each one, then switch in the sidebar."),
                            ),
                    )
                    .child(button(t, "acct-close", "Done", Kind::Ghost, false, cx.listener(|this, _, w, cx| {
                        this.accounts_open = false;
                        this.after_close(w, cx);
                    })))
                    .child(div().w(px(8.)))
                    .child(button(t, "acct-add", "Add Account", Kind::Primary, false, cx.listener(|this, _, w, cx| {
                        this.open_setup(None, w, cx)
                    }))),
            )
            .child(if empty {
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(6.))
                    .child(div().text_size(px(14.)).font_weight(FontWeight::MEDIUM).text_color(t.text2).child("No accounts yet"))
                    .child(div().text_size(px(12.)).text_color(t.text3).child("Add an email or chat account to start filling the inbox."))
                    .into_any_element()
            } else {
                div()
                    .id("acct-rows")
                    .flex_1()
                    .overflow_y_scroll()
                    .p(px(16.))
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .children(rows)
                    .into_any_element()
            })
    }

    fn render_row(&self, t: &Theme, config: AccountConfig, status: Option<AccountStatus>, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let id = config.id.clone();
        let failing = status.as_ref().is_some_and(|s| s.state == ConnectorState::Error);
        let (remove, keys, retry) = (config.clone(), config.clone(), id.clone());
        let badge = |text: &'static str, fg: Hsla, bg: Hsla| {
            div().px(px(5.)).py(px(1.5)).rounded(px(3.)).bg(bg).text_size(px(11.)).font_weight(FontWeight::MEDIUM).text_color(fg).child(text)
        };
        div()
            .id(SharedString::from(format!("acct-row-{id}")))
            .p(px(12.))
            .rounded(px(10.))
            .border_1()
            .border_color(if failing { t.destructive.opacity(0.4) } else { t.border })
            .bg(t.raised)
            .flex()
            .items_center()
            .gap(px(11.))
            .child(div().size(px(8.)).flex_none().rounded_full().bg(hex(&config.default_color())))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(div().text_size(px(13.5)).font_weight(FontWeight::MEDIUM).child(config.label.clone()))
                            .when(config.kind == ConfigKind::Demo, |d| d.child(badge("demo", t.text3, t.selected)))
                            .when(crate::setup::is_beta_kind(config.kind), |d| d.child(beta_badge(t)))
                            .when(config.auth_method() == AuthMethod::Oauth, |d| {
                                d.child(badge("OAuth", hex("#2383E2"), tint("#2383E2", 0.13)))
                            }),
                    )
                    .child(div().text_size(px(12.)).text_color(t.text2).truncate().child(config.address.clone()))
                    .when(crate::setup::is_beta_kind(config.kind), |d| {
                        d.child(div().text_size(px(12.)).text_color(t.text3).child(crate::setup::BETA_NOTE))
                    })
                    .child(
                        div()
                            .flex()
                            .items_start()
                            .gap(px(5.))
                            .text_size(px(12.))
                            .children(status.map(|s| {
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(5.))
                                    .min_w_0()
                                    .child(div().size(px(6.)).flex_none().rounded_full().bg(state_color(t, s.state)))
                                    .child(
                                        div()
                                            .line_clamp(2)
                                            .text_color(if s.state == ConnectorState::Error { hex("#E16259") } else { t.text3 })
                                            .child(status_text(&s)),
                                    )
                            }))
                            .when(!config.can_send() && config.kind == ConfigKind::Imap, |d| {
                                d.child(div().flex_none().text_color(t.text3).child("· receive only"))
                            }),
                    ),
            )
            .when(failing, |d| {
                d.child(button(t, SharedString::from(format!("retry-{id}")), "Reconnect", Kind::Ghost, false, cx.listener(
                    move |this, _, _, cx| this.reconnect(&retry, cx),
                )))
            })
            .when(config.kind == ConfigKind::Matrix, |d| {
                d.child(button(t, SharedString::from(format!("keys-{id}")), "Keys…", Kind::Ghost, false, cx.listener(
                    move |this, _, w, cx| this.open_keys(keys.clone(), w, cx),
                )))
            })
            .child(Self::space_toggle(t, &config, cx))
            .child(button(t, SharedString::from(format!("rm-{id}")), "Remove", Kind::Ghost, false, cx.listener(move |this, _, _, cx| {
                this.pending_removal = Some(remove.clone());
                cx.notify();
            })))
    }

    fn render_confirm(&self, t: &Theme, account: &AccountConfig, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let id = account.id.clone();
        card(t, "remove-card", 380.)
            .p(px(20.))
            .gap(px(10.))
            .child(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).child("Remove this account?"))
            .child(div().text_size(px(12.5)).text_color(t.text2).child(format!(
                "{} will be signed out, its saved password deleted, and its messages removed from Birdsong. Nothing on the server is touched.",
                account.label
            )))
            .child(
                div()
                    .pt(px(6.))
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .child(button(t, "rm-cancel", "Cancel", Kind::Ghost, false, cx.listener(|this, _, _, cx| {
                        this.pending_removal = None;
                        cx.notify();
                    })))
                    .child(button(t, "rm-confirm", "Remove", Kind::Danger, false, cx.listener(move |this, _, _, cx| {
                        // Remove first: it reads the account's kind from pending_removal if the list can't be saved.
                        this.remove_account(&id, cx);
                        this.pending_removal = None;
                    }))),
            )
    }
}

fn state_color(t: &Theme, state: ConnectorState) -> Hsla {
    match state {
        ConnectorState::Live => t.live,
        ConnectorState::Connecting => t.amber,
        ConnectorState::Error => t.destructive,
        ConnectorState::Idle => t.text4,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Primary,
    Ghost,
    Link,
    Danger,
}

pub fn button(
    t: &Theme,
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    kind: Kind,
    disabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let label = label.into();
    let d = div()
        .id(id)
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(12.))
        .font_weight(FontWeight::MEDIUM)
        .child(label.clone());
    let d = match kind {
        Kind::Primary => d.h(px(28.)).px(px(10.)).rounded(px(6.)).bg(t.primary).text_color(t.primary_fg),
        Kind::Danger => d.h(px(28.)).px(px(10.)).rounded(px(6.)).bg(t.destructive).text_color(if t.dark { t.page } else { gpui_kit::white() }),
        Kind::Ghost => d
            .h(px(28.))
            .px(px(10.))
            .rounded(px(6.))
            .border_1()
            .border_color(t.border)
            .text_color(t.text2)
            .when(!disabled, |d| d.hover(|s| s.bg(t.hover))),
        Kind::Link => d.text_color(t.accent),
    };
    if disabled {
        crate::components::disabled_a11y(d.opacity(0.4), label)
    } else {
        crate::components::with_a11y(d.cursor_pointer(), t, label).on_click(on_click)
    }
}

/// One choice of a small segmented switch. The caller sets its width and click.
pub fn segment(t: &Theme, id: impl Into<ElementId>, text: &'static str, label: impl Into<SharedString>, on: bool) -> Stateful<Div> {
    crate::components::with_a11y(div().id(id), t, label)
        .aria_selected(on)
        .h(px(22.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(5.))
        .text_size(px(12.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(if on { t.text } else { t.text3 })
        .when(on, |d| d.bg(t.nav_active))
        .when(!on, |d| d.hover(|s| s.text_color(t.text2)))
        .cursor_pointer()
        .child(text)
}

pub fn wide(b: Stateful<Div>) -> Stateful<Div> {
    b.w_full().h(px(34.)).text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD)
}

pub fn scrim(t: &Theme, id: &'static str) -> Stateful<Div> {
    div().id(id).absolute().inset_0().occlude().bg(t.scrim).flex().items_center().justify_center()
}

pub fn card(t: &Theme, id: &'static str, width: f32) -> Stateful<Div> {
    div()
        .id(id)
        .w(px(width))
        .max_h(relative(0.92))
        .rounded(px(12.))
        .bg(t.page)
        .border_1()
        .border_color(t.border)
        .when(!t.dark, |d| d.shadow_2xl())
        .overflow_hidden()
        .flex()
        .flex_col()
}

pub fn field(t: &Theme, label: &str, input: &Entity<InputState>, masked: bool) -> Div {
    let mut i = gpui_kit::component::input::Input::new(input).small();
    if !label.is_empty() {
        i = i.aria_label(label.to_string());
    }
    if masked {
        i = i.mask_toggle();
    }
    div()
        .flex()
        .flex_col()
        .gap(px(4.))
        .when(!label.is_empty(), |d| d.child(div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(t.text2).child(label.to_string())))
        .child(i)
}

/// The small "Beta" label for chat platforms tested only with sample data.
pub fn beta_badge(t: &Theme) -> Div {
    div()
        .flex_none()
        .px(px(5.))
        .py(px(1.5))
        .rounded(px(3.))
        .bg(tint("#D9A33D", 0.16))
        .text_size(px(11.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(if t.dark { hex("#E8B85A") } else { hex("#9A6A12") })
        .child("Beta")
}

pub fn note(t: &Theme, text: impl Into<SharedString>) -> Div {
    div().p(px(10.)).rounded(px(8.)).bg(t.hover).text_size(px(12.5)).text_color(t.text3).child(text.into())
}

pub fn step_row(t: &Theme, number: usize, text: impl Into<SharedString>) -> Div {
    div()
        .flex()
        .items_start()
        .gap(px(10.))
        .child(
            div()
                .size(px(18.))
                .flex_none()
                .rounded_full()
                .bg(t.selected)
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(11.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.text2)
                .child(number.to_string()),
        )
        .child(div().flex_1().min_w_0().text_size(px(13.)).text_color(t.text2).child(text.into()))
}

pub fn status_banner(t: &Theme, status: &Status) -> Div {
    let (text, color, mark) = match status {
        Status::Working(s) => (s.clone(), None, "…"),
        Status::Success(s) => (s.clone(), Some("#4DAB6D"), "✓"),
        Status::Failure(s) => (s.clone(), Some("#E16259"), "!"),
    };
    let Some(color) = color else {
        return div().flex().items_center().gap(px(7.)).text_size(px(12.)).text_color(t.text2).child(mark).child(text);
    };
    div()
        .p(px(10.))
        .w_full()
        .rounded(px(8.))
        .bg(tint(color, 0.10))
        .flex()
        .items_start()
        .gap(px(7.))
        .child(div().flex_none().text_size(px(12.5)).font_weight(FontWeight::BOLD).text_color(hex(color)).child(mark))
        .child(div().flex_1().min_w_0().text_size(px(12.5)).text_color(t.text2).child(text))
}

#[cfg(feature = "snapshot")]
type Scene = Box<dyn FnOnce(&mut AccountsUi, &mut Window, &mut Context<AccountsUi>)>;

#[cfg(feature = "snapshot")]
pub async fn snapshot_scenes(
    window: AnyWindowHandle,
    ws: &Entity<crate::workspace::Workspace>,
    model: &Entity<Model>,
    shot: &impl Fn(&str, &mut AsyncApp),
    cx: &mut AsyncApp,
) {
    let exec = cx.background_executor().clone();
    let wait = |ms| exec.timer(std::time::Duration::from_millis(ms));
    let ui = ws.read_with(cx, |w, _| w.accounts.clone());
    model.update(cx, |m, cx| {
        let first = m.statuses.first().map(|s| s.account.id.clone());
        if let Some(id) = first {
            m.engine.apply_status(&id, ConnectorState::Error, Some("Demo: the server rejected those credentials.".into()));
            m.statuses = crate::companion::statuses(&m.engine);
            cx.notify();
        }
    });
    let steps: Vec<(&str, Scene)> = vec![
        ("acct-0-onboarding-welcome", Box::new(|a, w, cx| a.show_onboarding(crate::onboarding::WELCOME, w, cx))),
        ("acct-0-onboarding-access", Box::new(|a, _, cx| a.set_step(crate::onboarding::ACCESS, cx))),
        ("acct-1-onboarding", Box::new(|a, w, cx| {
            if a.book.config.accounts.is_empty() {
                a.book.config.accounts = a
                    .model
                    .read(cx)
                    .statuses
                    .iter()
                    .map(|s| crate::setup::local_config(&s.account.id, ConfigKind::Demo, &s.account.label, &s.account.self_handle))
                    .collect();
            }
            a.show_onboarding(crate::onboarding::CONNECT, w, cx);
        })),
        ("acct-2-onboarding-finish", Box::new(|a, _, cx| a.set_step(crate::onboarding::FINISH, cx))),
        ("acct-3-accounts-error", Box::new(|a, w, cx| {
            a.onboarding = None;
            a.open_accounts(w, cx);
        })),
        ("acct-4-add-account", Box::new(|a, w, cx| a.open_setup(None, w, cx))),
        ("acct-5-add-account-form", Box::new(|a, w, cx| {
            a.setup = None;
            a.open_setup(Some(Choice::Fastmail), w, cx);
        })),
        ("acct-6-add-gmail", Box::new(|a, w, cx| {
            a.setup = None;
            a.open_setup(Some(Choice::Gmail), w, cx);
        })),
        ("acct-7-key-import", Box::new(|a, w, cx| {
            a.setup = None;
            let mut account = crate::setup::matrix_config("@demo:example.org", "https://matrix.example.org");
            account.label = "Demo Matrix".into();
            a.open_keys(account, w, cx);
        })),
    ];
    for (name, f) in steps {
        let _ = window.update(cx, |_, w, cx| ui.update(cx, |a, cx| f(a, w, cx)));
        wait(450).await;
        let _ = window.update(cx, |_, w, _| w.refresh());
        wait(150).await;
        shot(name, cx);
    }
    let _ = window.update(cx, |_, w, cx| {
        ui.update(cx, |a, cx| {
            a.keys = None;
            a.setup = None;
            a.accounts_open = false;
            a.after_close(w, cx);
        })
    });
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::path::Path;

    use super::{AccountBook, AccountConfig, AccountStatus, ConfigKind, ConnectorState, bad_config_message, local_apps, mark_onboarded, mark_onboarding_started, needs_onboarding, read_config, status_text, suggested_color};
    use birdsong_core::{Account, AccountKind, Space};

    fn demo(id: &str) -> AccountConfig {
        crate::setup::local_config(id, ConfigKind::Demo, "Demo", "demo")
    }

    #[test]
    fn book_upsert_and_remove_persist() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let mut book = AccountBook::load(path.clone());
        assert!(book.accounts().is_empty());
        book.upsert(demo("a")).unwrap();
        book.upsert(demo("b")).unwrap();
        let mut renamed = demo("a");
        renamed.label = "Renamed".into();
        book.upsert(renamed).unwrap();
        let reread = AccountBook::load(path.clone());
        let ids: Vec<&str> = reread.accounts().iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids, ["b", "a"]);
        assert_eq!(reread.accounts().get(1).map(|a| a.label.as_str()), Some("Renamed"));
        assert_eq!(book.remove("b").unwrap().map(|a| a.id), Some("b".into()));
        assert!(book.remove("missing").unwrap().is_none());
        assert_eq!(AccountBook::load(path).accounts().len(), 1);
    }

    #[test]
    fn an_unreadable_config_is_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path, b"{ \"accounts\": [ oops").unwrap();

        let mut book = AccountBook::load(path.clone());
        assert!(book.accounts().is_empty());
        assert!(book.blocked().is_some());
        assert!(book.upsert(demo("a")).is_err());
        assert!(book.remove("a").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"{ \"accounts\": [ oops");
        let tmps: Vec<_> = std::fs::read_dir(dir.path()).unwrap().flatten().collect();
        assert_eq!(tmps.len(), 1, "no stray files");

        // Once the user fixes the file, saving works and keeps what they wrote.
        let mut good = AccountBook::load(dir.path().join("other.json"));
        good.upsert(demo("kept")).unwrap();
        std::fs::copy(dir.path().join("other.json"), &path).unwrap();
        book.upsert(demo("new")).unwrap();
        assert!(book.blocked().is_none());
        let ids: Vec<String> = AccountBook::load(path).accounts().iter().map(|a| a.id.clone()).collect();
        assert_eq!(ids, ["kept", "new"]);
    }

    #[test]
    fn status_text_prefers_error_detail() {
        let account = Account { id: "x".into(), kind: AccountKind::Email, label: "X".into(), self_handle: "x".into(), color_hex: "#000".into() };
        let mut s = AccountStatus { account, state: ConnectorState::Error, detail: Some("bad password".into()) };
        assert_eq!(status_text(&s), "bad password");
        s.detail = None;
        assert_eq!(status_text(&s), "Disconnected");
        s.state = ConnectorState::Live;
        s.detail = Some("ignored".into());
        assert_eq!(status_text(&s), "Connected");
    }

    #[test]
    fn onboarding_gate() {
        let dir = tempfile::tempdir().unwrap();
        assert!(needs_onboarding(&[], dir.path(), false));
        assert!(!needs_onboarding(&[], dir.path(), true));
        assert!(!needs_onboarding(&[demo("a")], dir.path(), false));
        // Accounts connected during onboarding do not end it at the next launch.
        mark_onboarding_started(dir.path()).unwrap();
        assert!(needs_onboarding(&[demo("a")], dir.path(), false));
        mark_onboarded(dir.path()).unwrap();
        assert!(!needs_onboarding(&[], dir.path(), false));
        assert!(!dir.path().join("onboarding").exists());
        mark_onboarded(dir.path()).unwrap();
    }

    #[test]
    fn local_apps_are_those_readable_and_not_connected() {
        let kinds = |accounts: &[AccountConfig], readable: &[ConfigKind]| -> Vec<ConfigKind> {
            local_apps(accounts, |k| readable.contains(&k)).into_iter().map(|a| a.kind).collect()
        };
        let all = [ConfigKind::Imessage, ConfigKind::Applemail, ConfigKind::Whatsapp];
        assert_eq!(kinds(&[], &all), all);
        assert_eq!(kinds(&[crate::setup::imessage_config()], &all), [ConfigKind::Applemail, ConfigKind::Whatsapp]);
        assert_eq!(kinds(&[], &[ConfigKind::Whatsapp]), [ConfigKind::Whatsapp]);
        assert!(kinds(&[], &[]).is_empty());
    }

    #[test]
    fn a_space_choice_is_saved_and_survives_signing_in_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let mut book = AccountBook::load(path.clone());
        book.upsert(demo("a")).unwrap();
        book.upsert(demo("b")).unwrap();
        book.set_space("a", Space::Work).unwrap();
        book.upsert(demo("a")).unwrap();
        let spaces = AccountBook::load(path).spaces();
        assert_eq!(spaces.get("a"), Some(&Space::Work));
        assert_eq!(spaces.get("b"), Some(&Space::Personal));
    }

    #[test]
    fn colors_cycle() {
        assert_eq!(suggested_color(0), suggested_color(6));
        assert_ne!(suggested_color(0), suggested_color(1));
    }

    #[test]
    fn a_bad_config_is_copied_aside_and_left_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path, b"{ not json").unwrap();

        let (config, problem) = read_config(&path);

        assert!(config.accounts.is_empty());
        let problem = problem.unwrap();
        assert!(problem.contains("config.json") && problem.contains("config.json.bak-"), "{problem}");
        assert_eq!(std::fs::read(&path).unwrap(), b"{ not json", "the bad file must not be overwritten");
        let names: Vec<String> = std::fs::read_dir(dir.path()).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        let backup = names.iter().find(|n| n.starts_with("config.json.bak-")).unwrap();
        assert_eq!(std::fs::read(dir.path().join(backup)).unwrap(), b"{ not json");
    }

    #[test]
    fn a_missing_config_is_not_a_problem() {
        let dir = tempfile::tempdir().unwrap();
        let (config, problem) = read_config(&dir.path().join("config.json"));
        assert!(config.accounts.is_empty() && problem.is_none());
    }

    #[test]
    fn the_message_names_the_file_and_the_copy() {
        let err = anyhow::anyhow!("expected value at line 1");
        let m = bad_config_message(Path::new("/x/config.json"), &err, Ok(Path::new("/x/config.json.bak-1")));
        assert!(m.contains("/x/config.json") && m.contains("config.json.bak-1") && m.contains("line 1"));
        assert!(bad_config_message(Path::new("/x/c.json"), &err, Err("denied".into())).contains("denied"));
    }
}
