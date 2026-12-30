mod a11y;
mod accounts;
mod appearance;
mod assistant;
mod agent;
mod avatar;
mod bubble;
mod background;
#[cfg(feature = "bench")]
mod bench;
mod calendar;
mod companion;
mod components;
mod drafts_ui;
mod embeds;
#[cfg(feature = "snapshot")]
mod fixtures;
mod format;
#[cfg(test)]
mod footprint;
#[cfg(all(test, feature = "snapshot", target_os = "macos"))]
#[allow(clippy::unwrap_used)]
mod headless;
#[cfg(all(test, feature = "snapshot", target_os = "macos"))]
#[allow(clippy::unwrap_used)]
mod journey;
#[cfg(all(test, feature = "snapshot", target_os = "macos"))]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod stress;
mod image_lru;
mod keymap;
mod keys;
mod logging;
mod media;
mod mention;
mod migrate;
mod model;
mod moonrise;
mod notify;
mod chat_setup;
mod onboarding;
mod palette;
mod prefs;
mod quill;
mod settings;
mod setup;
mod shortcuts;
#[cfg(feature = "snapshot")]
mod snapshot;
mod sources;
mod views;
mod theme;
mod update;
mod workspace;
mod zoom;

use std::sync::Arc;

use birdsong_core::{AccountConfig, ConfigKind, Connector, Engine, Store, paths, storage};
use gpui_kit::*;
use gpui_kit::component::input;

/// Must match CFBundleIdentifier in Resources/Info.plist (a test checks).
pub const BUNDLE_ID: &str = "work.chang.birdsong";

use crate::model::Model;
use crate::theme::Theme;
use crate::workspace::Workspace;

fn factory(config: &AccountConfig) -> anyhow::Result<Arc<dyn Connector>> {
    match config.kind {
        ConfigKind::Imap => birdsong_mail::connector(config),
        ConfigKind::Applemail => birdsong_mail::apple_mail(config),
        ConfigKind::Imessage | ConfigKind::Whatsapp | ConfigKind::Demo => birdsong_local::connector(config),
        ConfigKind::Matrix | ConfigKind::Beeper => birdsong_matrix::connector(config),
        ConfigKind::Telegram | ConfigKind::Slack | ConfigKind::Teams | ConfigKind::Googlechat => birdsong_chats::connector(config),
    }
}

struct Booted {
    engine: Arc<Engine>,
    events: tokio::sync::mpsc::UnboundedReceiver<birdsong_core::EngineEvent>,
    rt: tokio::runtime::Runtime,
    /// Set when config.json could not be read: the app runs without accounts and
    /// refuses to save until the file is fixed.
    config_problem: Option<String>,
}

/// A native alert, so a launch from Finder doesn't just vanish. `osascript` gets the
/// text as arguments, never spliced into the script.
fn alert(title: &str, message: &str) {
    if cfg!(not(target_os = "macos")) || std::env::var_os("BIRDSONG_SNAPSHOT_DIR").is_some() {
        return;
    }
    let _ = std::process::Command::new("osascript")
        .args([
            "-e",
            "on run argv",
            "-e",
            "display alert (item 1 of argv) message (item 2 of argv) as critical",
            "-e",
            "end run",
            title,
            message,
        ])
        .output();
}

fn boot() -> anyhow::Result<Booted> {
    let rt = birdsong_core::runtime::build("birdsong-sync")?;
    let support = paths::support_dir();
    storage::ensure_private_dir(&support)?;
    let store = Arc::new(Store::open(paths::database())?);
    if let Err(e) = storage::harden(&support) {
        tracing::warn!("could not tighten permissions in {}: {e}", support.display());
    }
    let (config, config_problem) = accounts::read_config(&paths::config());
    if let Ok(n) = store.fail_interrupted_sends()
        && n > 0
    {
        tracing::warn!("{n} sends were interrupted by the last quit and marked failed");
    }
    let (engine, events) = Engine::new(store.clone(), rt.handle().clone(), Box::new(factory));
    for account in &config.accounts {
        if let Err(e) = engine.register(account) {
            tracing::warn!("skipping {}: {e:#}", account.label);
        }
    }
    if let Err(e) = engine.register_connector(companion::connector()) {
        tracing::warn!("Birdsong agent chat unavailable: {e:#}");
    }
    engine.start_all();
    let upkeep = store.clone();
    rt.spawn(async move {
        loop {
            let dir = paths::support_dir();
            let store = upkeep.clone();
            let done = tokio::task::spawn_blocking(move || {
                storage::maintain(&dir);
                if let Err(e) = store.maintain() {
                    tracing::warn!("database upkeep failed: {e}");
                }
            });
            if let Err(e) = done.await {
                tracing::warn!("cache cleanup failed: {e}");
            }
            tokio::time::sleep(std::time::Duration::from_secs(24 * 60 * 60)).await;
        }
    });
    Ok(Booted { engine, events, rt, config_problem })
}

/// Another Birdsong holds the lock: bring it forward and leave. `BIRDSONG_ACTIVATING`
/// stops the bundle we ask `open` to raise from doing the same to us.
fn defer_to_running_instance() -> ! {
    eprintln!("Birdsong is already running; switching to it.");
    if cfg!(target_os = "macos") && std::env::var_os("BIRDSONG_ACTIVATING").is_none() {
        let _ = std::process::Command::new("open").args(["--env", "BIRDSONG_ACTIVATING=1", "-b", BUNDLE_ID]).output();
    }
    std::process::exit(0);
}

fn raise_file_limit() {
    let mut lim = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    unsafe {
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) == 0 {
            lim.rlim_cur = lim.rlim_max.min(10240);
            libc::setrlimit(libc::RLIMIT_NOFILE, &lim);
        }
    }
}

/// Files Birdsong creates (caches, logs, stores) are owner-only from the start.
fn private_umask() {
    unsafe {
        libc::umask(0o077);
    }
}

fn main() {
    raise_file_limit();
    private_umask();
    logging::init();
    migrate::before_lock();
    let _instance = match storage::acquire_instance_lock(&paths::support_dir()) {
        Ok(Some(lock)) => Some(lock),
        Ok(None) => defer_to_running_instance(),
        Err(e) => {
            tracing::warn!("could not take the single-instance lock: {e}");
            None
        }
    };
    migrate::after_lock(_instance.is_some());
    let Booted { engine, events, rt, config_problem } = match boot() {
        Ok(v) => v,
        Err(e) => {
            eprintln!("Birdsong couldn't start: {e:#}");
            alert("Birdsong couldn't start", &format!("{e:#}"));
            std::process::exit(1);
        }
    };
    if let Some(problem) = &config_problem {
        alert("Birdsong couldn't read your accounts", problem);
    }
    let app_engine = engine.clone();
    let app = gpui_kit::application().with_assets(gpui_kit::assets::AllAssets);
    app.on_reopen(|cx| {
        if cx.windows().is_empty()
            && let Some(model) = background::model(cx)
        {
            open_main_window(model, false, cx);
        }
        cx.activate(true);
    });
    app.run(move |cx| {
        gpui_kit::init(cx);
        workspace::bind_keys(cx);
        palette::bind_keys(cx);
        components::bind_keys(cx);
        cx.bind_keys([
            KeyBinding::new("cmd-q", Quit, None),
            KeyBinding::new("cmd-w", CloseWindow, None),
            KeyBinding::new("cmd-+", keymap::ZoomIn, None),
            KeyBinding::new("cmd-h", Hide, None),
            KeyBinding::new("alt-cmd-h", HideOthers, None),
            KeyBinding::new("cmd-m", Minimize, None),
        ]);
        cx.on_action(|_: &Hide, cx| cx.hide());
        cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
        cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
        cx.on_action(|_: &Minimize, cx| with_front_window(cx, |window| window.minimize_window()));
        cx.on_action(|_: &Zoom, cx| with_front_window(cx, |window| window.zoom_window()));
        cx.on_action(|_: &Quit, cx| cx.quit());
        // Claude runs (and the MCP servers they start) must not outlive the app.
        cx.on_app_quit(|_| {
            assistant::kill_children();
            async {}
        })
        .detach();
        cx.on_action(|_: &logging::RevealLogs, _| logging::reveal());
        cx.on_action(|_: &update::CheckForUpdates, cx| {
            // The result shows as a dialog on a window: open one if every window is closed.
            if cx.windows().is_empty()
                && let Some(model) = background::model(cx)
            {
                open_main_window(model, false, cx);
            }
            cx.activate(true);
            update::check_now(cx);
        });
        // Menu items the workspace handles. With every window closed they reach
        // these instead: open a window, then send the item to it.
        when_no_window::<workspace::GoInbox>(cx);
        when_no_window::<workspace::GoChats>(cx);
        when_no_window::<workspace::GoMail>(cx);
        when_no_window::<workspace::OpenApprovals>(cx);
        when_no_window::<workspace::ShowArchived>(cx);
        when_no_window::<workspace::GoCalendar>(cx);
        when_no_window::<accounts::OpenAccounts>(cx);
        when_no_window::<accounts::ShowOnboarding>(cx);
        cx.on_action(|_: &update::ShowLicenses, _| update::open_licenses());
        shortcuts::bind_keys(cx);
        settings::bind_keys(cx);
        cx.set_menus(vec![Menu {
            name: "Birdsong".into(),
            items: vec![
                MenuItem::action("Settings…", settings::OpenSettings),
                MenuItem::action("Check for Updates…", update::CheckForUpdates),
                MenuItem::action("Accounts…", accounts::OpenAccounts),
                MenuItem::action("Keyboard Shortcuts…", keymap::ShowShortcuts),
                MenuItem::action("Welcome to Birdsong…", accounts::ShowOnboarding),
                MenuItem::separator(),
                MenuItem::os_submenu("Services", SystemMenuType::Services),
                MenuItem::separator(),
                MenuItem::action("Hide Birdsong", Hide),
                MenuItem::action("Hide Others", HideOthers),
                MenuItem::action("Show All", ShowAll),
                MenuItem::separator(),
                MenuItem::action("Close Window", CloseWindow),
                MenuItem::action("Quit Birdsong", Quit),
            ],
            disabled: false,
        }, Menu {
            // The text fields handle these actions; the OS action lets save panels and
            // other native fields use the same menu items.
            name: "Edit".into(),
            items: vec![
                MenuItem::os_action("Undo", input::Undo, OsAction::Undo),
                MenuItem::os_action("Redo", input::Redo, OsAction::Redo),
                MenuItem::separator(),
                MenuItem::os_action("Cut", input::Cut, OsAction::Cut),
                MenuItem::os_action("Copy", input::Copy, OsAction::Copy),
                MenuItem::os_action("Paste", input::Paste, OsAction::Paste),
                MenuItem::os_action("Select All", input::SelectAll, OsAction::SelectAll),
            ],
            disabled: false,
        }, Menu {
            name: "View".into(),
            items: vec![
                MenuItem::action("Zoom In", keymap::ZoomIn),
                MenuItem::action("Zoom Out", keymap::ZoomOut),
                MenuItem::action("Actual Size", keymap::ActualSize),
                MenuItem::separator(),
                MenuItem::action("Inbox", workspace::GoInbox),
                MenuItem::action("Chats", workspace::GoChats),
                MenuItem::action("Mail", workspace::GoMail),
                MenuItem::action("Birdsong Assistant", keymap::GoAssistant),
                MenuItem::action("Drafts to Approve", workspace::OpenApprovals),
                MenuItem::action("Archive", workspace::ShowArchived),
                MenuItem::action("Calendar", workspace::GoCalendar),
            ],
            disabled: false,
        }, Menu {
            name: "Window".into(),
            items: vec![
                MenuItem::action("Minimize", Minimize),
                MenuItem::action("Zoom", Zoom),
            ],
            disabled: false,
        }, Menu {
            name: "Help".into(),
            items: vec![
                MenuItem::action("Reveal Logs in Finder", logging::RevealLogs),
                MenuItem::action("Third-Party Licenses", update::ShowLicenses),
            ],
            disabled: false,
        }]);
        let model = cx.new(|cx| Model::new(app_engine.clone(), events, cx));
        if let Some(problem) = &config_problem {
            model.update(cx, |m, _| m.error = Some(problem.clone()));
        }
        embeds::install(&model, cx);
        media::install(app_engine.runtime().clone(), cx);
        keymap::install(model.clone(), cx);
        zoom::install(cx);
        appearance::install(cx);
        a11y::install(cx);
        notify::install(&model, cx);
        background::keep(&model, cx);
        agent::install(&model, cx);
        companion::install(&model, cx);
        update::install(app_engine.runtime().clone(), cx);
        open_main_window(model, true, cx);
        cx.activate(true);
    });
    engine.stop_all();
    drop(rt);
}

actions!(birdsong_app, [Quit, CloseWindow, Hide, HideOthers, ShowAll, Minimize, Zoom]);

/// Runs `f` on the window in front, if there is one.
fn with_front_window(cx: &mut App, f: impl FnOnce(&mut Window)) {
    if let Some(handle) = cx.active_window() {
        let _ = handle.update(cx, |_, window, _| f(window));
    }
}

/// The fallback for a menu action the workspace handles. It runs only when no window
/// handled the action: with no window, it opens one and sends the action to it after
/// its first frame (the action needs the window's focus and key context). With a
/// window that is not in front, it brings the app forward.
fn when_no_window<A: Action>(cx: &mut App) {
    cx.on_action(|action: &A, cx| {
        cx.activate(true);
        if !cx.windows().is_empty() {
            return;
        }
        let Some(model) = background::model(cx) else { return };
        let Some(handle) = open_main_window(model, false, cx) else { return };
        let action = action.boxed_clone();
        let _ = handle.update(cx, |_, window, _| window.on_next_frame(move |window, cx| window.dispatch_action(action, cx)));
    });
}

fn open_main_window(model: Entity<Model>, first: bool, cx: &mut App) -> Option<WindowHandle<gpui_kit::component::Root>> {
    let bounds = Bounds::centered(None, size(px(1280.), px(820.)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(TitlebarOptions {
            title: Some("Birdsong".into()),
            appears_transparent: true,
            traffic_light_position: Some(point(px(14.), px(16.))),
        }),
        window_min_size: Some(size(px(860.), px(520.))),
        ..Default::default()
    };
    let opened = cx.open_window(options, |window, cx| {
        appearance::apply(window, cx);
        window.observe_window_appearance(|window, cx| {
            appearance::apply(window, cx);
            window.refresh();
        })
        .detach();
        let view = cx.new(|cx| Workspace::new(model.clone(), window, cx));
        #[cfg(feature = "snapshot")]
        if first && let Ok(dir) = std::env::var("BIRDSONG_SNAPSHOT_DIR") {
            snapshot::run(dir.into(), window.window_handle(), view.clone(), model.clone(), cx);
        }
        #[cfg(feature = "bench")]
        if first && let Ok(out) = std::env::var("BIRDSONG_BENCH_OUT") {
            bench::run(out.into(), window.window_handle(), model.clone(), view.clone(), cx);
        }
        let _ = first;
        cx.new(|cx| gpui_kit::component::Root::new(view, window, cx))
    });
    match opened {
        Ok(handle) => Some(handle),
        Err(e) => {
            eprintln!("Birdsong couldn't open its window: {e:#}");
            if first {
                cx.quit();
            }
            None
        }
    }
}

pub fn apply_theme(theme: Theme, _window: &mut Window, cx: &mut App) {
    appearance::set(theme, cx);
}

#[cfg(test)]
mod bundle_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

    const INFO_PLIST: &str = include_str!("../../../Resources/Info.plist");

    fn plist_string(key: &str) -> String {
        let after = INFO_PLIST.split(&format!("<key>{key}</key>")).nth(1).unwrap();
        after.split("<string>").nth(1).unwrap().split("</string>").next().unwrap().to_string()
    }

    #[test]
    fn info_plist_matches_the_code() {
        assert_eq!(plist_string("CFBundleIdentifier"), super::BUNDLE_ID);
        assert_eq!(plist_string("CFBundleExecutable"), "Birdsong");
    }
}
