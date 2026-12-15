use std::path::{Path, PathBuf};

use birdsong_mail::AppCredentials;
use birdsong_core::{AccountConfig, AccountStatus, AuthMethod, ConfigKind, Configuration, ConnectorState, paths};
use gpui_kit::component::input::InputState;
use gpui_kit::component::Sizable;
use gpui_kit::prelude::*;
use gpui_kit::*;

#[allow(unused_imports)]
use crate::zoom::px;

use crate::keys::{KeyEvent, KeyImport};
use crate::model::Model;
use crate::onboarding::Onboarding;
use crate::setup::{Choice, Setup, SetupEvent, Status};
use crate::theme::{Theme, hex, tint};

actions!(accounts, [OpenAccounts, ShowOnboarding]);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("cmd-,", OpenAccounts, None)]);
}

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
                "{} can't be read ({why}), so Birdsong won't overwrite it. Fix or delete the file, then try again. ({e:#})",
                self.path.display()
            ),
        }
    }

    pub fn upsert(&mut self, account: AccountConfig) -> anyhow::Result<()> {
        self.ready_to_save()?;
        self.config.accounts.retain(|a| a.id != account.id);
        self.config.accounts.push(account);
        self.config.write(&self.path)
    }

    /// Takes over a change to one account that is already on disk, in its place in the
    /// list. False if the account is no longer there.
    fn adopt(&mut self, account: &AccountConfig) -> anyhow::Result<bool> {
        let Some(slot) = self.config.accounts.iter_mut().find(|a| a.id == account.id) else { return Ok(false) };
        *slot = account.clone();
        // Written again in case another change was saved from the old copy meanwhile.
        self.ready_to_save()?;
        self.config.write(&self.path)?;
        Ok(true)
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
        "Birdsong couldn't read your accounts file, {}: {error:#}\n\n{saved} No accounts are loaded and nothing will be saved \
         until the file is fixed or removed. Fix it (or delete it) and quit and reopen Birdsong.",
        path.display()
    )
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

pub fn needs_onboarding(accounts: &[AccountConfig], dir: &Path, snapshot: bool) -> bool {
    accounts.is_empty() && !snapshot && !onboarded_marker(dir).exists()
}

pub fn mark_onboarded(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    std::fs::write(onboarded_marker(dir), b"1")
}

fn load_apps() -> (AppCredentials, AppCredentials) {
    (AppCredentials::load(&AppCredentials::default_path()), AppCredentials::built_in())
}

pub enum AccountsEvent {
    Closed,
}

impl EventEmitter<AccountsEvent> for AccountsUi {}

/// An account moving to Birdsong's own sign-in, or how that ended.
struct Move {
    account_id: String,
    status: Status,
    /// Stops the sign-in while the browser is still open.
    stop: Option<tokio::task::AbortHandle>,
}

impl Move {
    fn running(&self) -> bool {
        matches!(self.status, Status::Working(_))
    }
}

pub struct AccountsUi {
    model: Entity<Model>,
    pub book: AccountBook,
    support: PathBuf,
    focus: FocusHandle,
    focus_pending: bool,
    onboarding: Option<Onboarding>,
    accounts_open: bool,
    setup: Option<Entity<Setup>>,
    keys: Option<Entity<KeyImport>>,
    pending_removal: Option<AccountConfig>,
    moving: Option<Move>,
    /// The person's own OAuth registrations, and the ones this build came with.
    apps: (AppCredentials, AppCredentials),
    _subs: Vec<Subscription>,
}

impl AccountsUi {
    pub fn new(model: Entity<Model>, cx: &mut Context<Self>) -> Self {
        let support = paths::support_dir();
        let book = AccountBook::load(paths::config());
        let snapshot = std::env::var_os("BIRDSONG_SNAPSHOT_DIR").is_some();
        let onboarding = needs_onboarding(book.accounts(), &support, snapshot).then(|| Onboarding::new(0));
        let subs = vec![cx.observe(&model, |_, _, cx| cx.notify())];
        Self {
            model,
            book,
            support,
            focus: cx.focus_handle(),
            focus_pending: onboarding.is_some(),
            onboarding,
            accounts_open: false,
            setup: None,
            keys: None,
            pending_removal: None,
            moving: None,
            apps: load_apps(),
            _subs: subs,
        }
    }

    pub fn is_open(&self) -> bool {
        self.onboarding.is_some() || self.accounts_open || self.setup.is_some() || self.keys.is_some()
    }

    pub fn open_accounts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.accounts_open = true;
        self.apps = load_apps();
        if self.moving.as_ref().is_some_and(|m| !m.running()) {
            self.moving = None;
        }
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub fn show_onboarding(&mut self, step: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.onboarding = Some(Onboarding::new(step));
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub fn open_setup(&mut self, choice: Option<Choice>, window: &mut Window, cx: &mut Context<Self>) {
        let rt = self.model.read(cx).engine.runtime().clone();
        let count = self.book.accounts().len();
        let setup = cx.new(|cx| Setup::new(rt, choice, count, window, cx));
        self.show_setup(setup, window, cx);
    }

    /// Signs in to a bridge account again. It keeps its id, so its messages stay.
    pub fn sign_in_again(&mut self, account: AccountConfig, window: &mut Window, cx: &mut Context<Self>) {
        let rt = self.model.read(cx).engine.runtime().clone();
        let setup = cx.new(|cx| Setup::renew(rt, account, window, cx));
        self.show_setup(setup, window, cx);
    }

    fn show_setup(&mut self, setup: Entity<Setup>, window: &mut Window, cx: &mut Context<Self>) {
        self._subs.push(cx.subscribe_in(&setup, window, |this, _, ev: &SetupEvent, window, cx| match ev {
            SetupEvent::Added(config) => this.add_account((**config).clone(), cx),
            SetupEvent::Close => this.close_setup(window, cx),
        }));
        self.setup = Some(setup);
        cx.notify();
    }

    pub fn open_keys(&mut self, account: AccountConfig, window: &mut Window, cx: &mut Context<Self>) {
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

    /// Signs in again through Birdsong's own registration. The account keeps working
    /// as it is until that has succeeded.
    fn move_sign_in(&mut self, account: AccountConfig, cx: &mut Context<Self>) {
        if self.moving.as_ref().is_some_and(Move::running) {
            return;
        }
        let rt = self.model.read(cx).engine.runtime().clone();
        let apps = self.apps.0.or_built_in(&self.apps.1);
        let path = self.book.path.clone();
        let id = account.id.clone();
        let task = rt.spawn(async move {
            let secrets = birdsong_mail::credentials::core_secrets();
            birdsong_mail::move_account(&account, &apps, &crate::setup::system_opener(), &secrets, &path).await
        });
        self.moving = Some(Move {
            account_id: id.clone(),
            status: Status::Working("Finish signing in in your browser…".into()),
            stop: Some(task.abort_handle()),
        });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                let status = match result {
                    Ok(Ok(config)) => this.finish_move(&config, cx),
                    Ok(Err(e)) => Some(Status::Failure(format!("{e:#}"))),
                    Err(e) if e.is_cancelled() => None,
                    Err(e) => Some(Status::Failure(format!("The move stopped unexpectedly: {e}"))),
                };
                this.moving = status.map(|status| Move { account_id: id, status, stop: None });
                cx.notify();
            });
        })
        .detach();
    }

    fn finish_move(&mut self, config: &AccountConfig, cx: &mut Context<Self>) -> Option<Status> {
        match self.book.adopt(config) {
            Ok(true) => {}
            Ok(false) => return None,
            Err(e) => tracing::warn!("could not rewrite the account list after a move: {e:#}"),
        }
        let started = self.model.update(cx, |m, cx| {
            let started = m.engine.add_and_start(config);
            m.statuses = crate::companion::statuses(&m.engine);
            cx.notify();
            started
        });
        Some(match started {
            Ok(()) => Status::Success("This account now uses Birdsong's own sign-in.".into()),
            Err(e) => Status::Failure(format!("{e:#}")),
        })
    }

    fn stop_move(&mut self) {
        if let Some(stop) = self.moving.as_ref().and_then(|m| m.stop.as_ref()) {
            stop.abort();
        }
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
        cx.notify();
    }

    pub fn remove_account(&mut self, id: &str, cx: &mut Context<Self>) {
        let saved = self.book.remove(id);
        let bridge = saved.as_ref().ok().cloned().flatten().filter(|a| a.kind == ConfigKind::Bridge);
        self.model.update(cx, |m, cx| {
            if let Err(e) = saved {
                m.error = Some(format!("Couldn't save the account list: {e:#}"));
            }
            m.engine.remove_account(id);
            if let Some(account) = bridge {
                // Signing out can take a while, and the account is gone from the app already.
                let signing_out = m.engine.runtime().spawn(async move { birdsong_bridge_client::remove(&account).await });
                cx.spawn(async move |this, cx| {
                    let Ok(Err(e)) = signing_out.await else { return };
                    let _ = this.update(cx, |m, cx| {
                        m.error = Some(format!("{e:#}"));
                        cx.notify();
                    });
                })
                .detach();
            }
            if m.account_filter.as_deref() == Some(id) {
                m.account_filter = None;
            }
            if m.thread.as_ref().is_some_and(|(c, _)| c.account_id == id) {
                m.selected = None;
                m.thread = None;
            }
            m.statuses = crate::companion::statuses(&m.engine);
            m.reload(cx);
            cx.notify();
        });
        cx.notify();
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
            o.step = step.min(2);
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
        card(t, "accounts-card", 560.)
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
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(div().text_size(px(16.)).font_weight(FontWeight::SEMIBOLD).child("Accounts"))
                            .child(
                                div().text_size(px(12.)).text_color(t.text3).child("Passwords and tokens stay on this Mac, never in config.json."),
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
        let moving = self.moving.as_ref().filter(|m| m.account_id == id);
        let offer_move = !moving.is_some_and(Move::running) && birdsong_mail::can_move(&config, &self.apps.0, &self.apps.1);
        let busy = self.moving.as_ref().is_some_and(Move::running);
        let to_move = config.clone();
        let move_status = moving.map(|m| {
            div()
                .pt(px(4.))
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(status_banner(t, &m.status))
                .when(m.running(), |d| {
                    d.child(div().flex().child(button(t, "move-stop", "Cancel", Kind::Link, false, cx.listener(|this, _, _, _| {
                        this.stop_move()
                    }))))
                })
        });
        let signed_out = failing && config.kind == ConfigKind::Bridge && status.as_ref().is_some_and(signed_out);
        let (remove, keys, retry, again) = (config.clone(), config.clone(), id.clone(), config.clone());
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
                            .when(config.auth_method() == AuthMethod::Oauth, |d| {
                                d.child(badge("OAuth", hex("#2383E2"), tint("#2383E2", 0.13)))
                            }),
                    )
                    .child(div().text_size(px(12.)).text_color(t.text2).truncate().child(config.address.clone()))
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
                    )
                    .when(offer_move, |d| {
                        d.child(div().flex().pt(px(2.)).child(button(
                            t,
                            SharedString::from(format!("move-{id}")),
                            "Move to Birdsong's sign-in",
                            Kind::Link,
                            busy,
                            cx.listener(move |this, _, _, cx| this.move_sign_in(to_move.clone(), cx)),
                        )))
                    })
                    .children(move_status),
            )
            .when(signed_out, |d| {
                d.child(button(t, SharedString::from(format!("again-{id}")), "Sign in again", Kind::Ghost, false, cx.listener(
                    move |this, _, w, cx| this.sign_in_again(again.clone(), w, cx),
                )))
            })
            .when(failing && !signed_out, |d| {
                d.child(button(t, SharedString::from(format!("retry-{id}")), "Reconnect", Kind::Ghost, false, cx.listener(
                    move |this, _, _, cx| this.reconnect(&retry, cx),
                )))
            })
            .when(config.kind == ConfigKind::Matrix, |d| {
                d.child(button(t, SharedString::from(format!("keys-{id}")), "Keys…", Kind::Ghost, false, cx.listener(
                    move |this, _, w, cx| this.open_keys(keys.clone(), w, cx),
                )))
            })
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
            .child(div().text_size(px(12.5)).text_color(t.text2).child(if account.kind == ConfigKind::Bridge {
                format!("Birdsong will sign out of {} and delete its messages from this Mac. Your chats stay in {0}.", account.label)
            } else {
                format!(
                    "{} will be signed out, its saved password deleted, and its messages removed from Birdsong. Nothing on the server is touched.",
                    account.label
                )
            }))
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
                        this.pending_removal = None;
                        this.remove_account(&id, cx);
                    }))),
            )
    }
}

/// The network ended the session, so only a new sign-in helps.
pub fn signed_out(status: &AccountStatus) -> bool {
    let detail = status.detail.as_deref().unwrap_or_default().to_lowercase();
    status.state == ConnectorState::Error && ["signed out", "logged out", "sign in again"].iter().any(|p| detail.contains(p))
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
    let d = div()
        .id(id)
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(12.))
        .font_weight(FontWeight::MEDIUM)
        .child(label.into());
    let d = match kind {
        Kind::Primary => d.h(px(28.)).px(px(10.)).rounded(px(6.)).bg(t.primary).text_color(t.primary_fg),
        Kind::Danger => d.h(px(28.)).px(px(10.)).rounded(px(6.)).bg(t.destructive).text_color(gpui_kit::white()),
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
    if disabled { d.opacity(0.4) } else { d.cursor_pointer().on_click(on_click) }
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
        .child(div().flex_1().text_size(px(13.)).text_color(t.text2).child(text.into()))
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
impl AccountsUi {
    pub fn stage_bridge(&mut self, network: &str, fake: crate::bridge_login::Fake, window: &mut Window, cx: &mut Context<Self>) {
        self.open_setup(None, window, cx);
        if let Some(setup) = self.setup.clone() {
            setup.update(cx, |s, cx| s.fake_bridge(network, fake, window, cx));
        }
    }

    /// The accounts sheet with one bridge account that the network signed out.
    pub fn stage_signed_out(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.unstage(window, cx);
        let Some(network) = birdsong_bridge_client::network("whatsapp") else { return };
        let config = crate::bridge_login::bridge_config(network, "whatsapp-demo", "+1 555 010 0100");
        let status = AccountStatus {
            account: config.account(),
            state: ConnectorState::Error,
            detail: Some("WhatsApp signed you out. Sign in again to keep getting messages.".into()),
        };
        self.book.config.accounts.push(config);
        self.model.update(cx, |m, _| m.statuses.push(status));
        self.open_accounts(window, cx);
    }

    pub fn unstage(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.setup = None;
        self.onboarding = None;
        self.accounts_open = false;
        self.book.config.accounts.retain(|a| a.kind != ConfigKind::Bridge);
        self.model.update(cx, |m, _| m.statuses.retain(|s| s.account.id != "whatsapp-demo"));
        self.after_close(window, cx);
    }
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
            a.show_onboarding(1, w, cx);
        })),
        ("acct-2-onboarding-finish", Box::new(|a, _, cx| a.set_step(2, cx))),
        ("acct-3-accounts-error", Box::new(|a, w, cx| {
            a.onboarding = None;
            a.open_accounts(w, cx);
        })),
        ("acct-3b-accounts-move", Box::new(|a, _, cx| {
            let mut other = crate::setup::local_config("demo-school", ConfigKind::Imap, "School", "pat@school.example");
            other.auth = Some(AuthMethod::Oauth);
            other.oauth_provider = Some("microsoft".into());
            other.oauth_client_id = Some("another-app".into());
            let mut refused = other.clone();
            refused.id = "demo-work".into();
            refused.label = "Work".into();
            refused.address = "pat@work.example".into();
            a.moving = Some(Move {
                account_id: refused.id.clone(),
                status: Status::Failure(
                    "Your school or company has to approve Birdsong before you can sign in. Ask its IT admin to approve the app \
                     “Birdsong” for mail, then try again. (AADSTS90094) “Work” is unchanged and keeps its current sign-in."
                        .into(),
                ),
                stop: None,
            });
            // Only in memory; nothing saves the list during these scenes.
            a.book.config.accounts.splice(0..0, [other, refused]);
            a.apps = (
                AppCredentials::default(),
                AppCredentials { microsoft_client_id: Some("birdsong".into()), ..Default::default() },
            );
            cx.notify();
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

    use super::{AccountBook, AccountConfig, AccountStatus, ConfigKind, ConnectorState, bad_config_message, mark_onboarded, needs_onboarding, read_config, status_text, suggested_color};
    use birdsong_core::{Account, AccountKind};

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
    fn a_moved_account_keeps_its_place() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let mut book = AccountBook::load(path.clone());
        book.upsert(demo("a")).unwrap();
        book.upsert(demo("b")).unwrap();
        let mut moved = demo("a");
        moved.oauth_client_id = Some("ours".into());
        assert!(book.adopt(&moved).unwrap());
        assert!(!book.adopt(&demo("gone")).unwrap());
        let saved = AccountBook::load(path);
        let ids: Vec<_> = saved.accounts().iter().map(|a| (a.id.as_str(), a.oauth_client_id.as_deref())).collect();
        assert_eq!(ids, [("a", Some("ours")), ("b", None)]);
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
        mark_onboarded(dir.path()).unwrap();
        assert!(!needs_onboarding(&[], dir.path(), false));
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
