//! Renders screens to PNG files without a window: GPUI's headless platform draws to
//! memory, so nothing shows on the screen of the Mac that runs it. `scripts/snapshot-m2.sh`
//! covers more scenes, but needs chang-m2.
//!
//!   scripts/snapshot-headless.sh [output-dir]

use ::core::prelude::v1::test;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use birdsong_core::{Engine, Space, Store, paths};
use gpui_kit::*;

#[allow(unused_imports)]
use crate::zoom::px;

use crate::accounts::AccountsUi;
use crate::model::Model;
use crate::onboarding::{ACCESS, CONNECT, FINISH, WELCOME};
use crate::theme::Theme;
use crate::workspace::Workspace;

struct Stage {
    cx: HeadlessAppContext,
    window: AnyWindowHandle,
    model: Entity<Model>,
    ui: Entity<AccountsUi>,
    out: PathBuf,
}

impl Stage {
    /// Lets the store threads, the connectors and the timers catch up.
    fn settle(&mut self) {
        for _ in 0..12 {
            std::thread::sleep(Duration::from_millis(25));
            self.cx.advance_clock(Duration::from_millis(100));
            self.cx.run_until_parked();
        }
    }

    fn ui(&mut self, f: impl FnOnce(&mut AccountsUi, &mut Window, &mut Context<AccountsUi>)) {
        let ui = self.ui.clone();
        self.cx.update_window(self.window, |_, w, cx| ui.update(cx, |a, cx| f(a, w, cx))).unwrap();
    }

    fn shot(&mut self, name: &str) {
        self.settle();
        self.cx
            .update_window(self.window, |_, w, cx| {
                for _ in 0..2 {
                    w.refresh();
                    w.draw(cx).clear(cx);
                }
            })
            .unwrap();
        let image = self.cx.capture_screenshot(self.window).unwrap();
        image.save(self.out.join(format!("{name}.png"))).unwrap();
    }

    fn model<R>(&mut self, f: impl FnOnce(&mut Model, &mut Context<Model>) -> R) -> R {
        let model = self.model.clone();
        self.cx.update(|cx| model.update(cx, f))
    }

    fn select_first(&mut self) {
        self.settle();
        self.model(|m, cx| {
            if let Some(id) = m.items.first().map(|i| i.conversation.id.clone()) {
                m.select(&id, cx);
            }
        });
    }

    /// Every page once, with a long assistant history and an awkward group chat.
    fn pages(&mut self, ws: &Entity<Workspace>) {
        use crate::settings::Section;
        use crate::views::View;
        self.theme(Theme::dark());
        self.model(|m, cx| {
            let a = m.assistant.clone();
            a.update(cx, |a, _| a.seed_history());
        });
        for v in View::ALL {
            self.model(|m, cx| m.show_view(v, cx));
            self.select_first();
            self.shot(&format!("page-{}", v.name().to_lowercase()));
        }
        self.model(|m, cx| m.show_view(View::Chats, cx));
        self.settle();
        self.model(|m, cx| {
            if let Some(id) = m.items.iter().find(|i| i.conversation.participants.len() > 2).map(|i| i.conversation.id.clone()) {
                m.select(&id, cx);
            }
        });
        self.shot("page-group");
        let model = self.model.clone();
        self.cx.update(|cx| crate::assistant::seed_summary(&model, cx));
        self.shot("page-summary");
        for (name, q) in [("search", "the"), ("search-empty", "zzqx")] {
            self.model(|m, cx| m.set_search(q.into(), cx));
            self.shot(&format!("page-{name}"));
        }
        self.model(|m, cx| {
            m.set_search(String::new(), cx);
            m.set_filter(birdsong_core::FeedFilter::Archived, cx);
        });
        self.shot("page-archive");
        self.model(|m, cx| m.show_view(View::Chats, cx));
        self.settle();
        self.model(|m, cx| {
            if let Some(c) = m.items.first().map(|i| i.conversation.clone()) {
                let _ = m.engine.store.enqueue_draft(&birdsong_core::outbox::Draft {
                    account_id: c.account_id.clone(),
                    conversation_id: c.id.clone(),
                    conversation_external_id: c.external_id.clone(),
                    conversation_title: c.title.clone(),
                    network: None,
                    body: "Sounds good, I can do Thursday after 3. ".repeat(6),
                    created_by: "agent".into(),
                    envelope: None,
                });
            }
            m.outbox_open = true;
            m.load_outbox(cx);
        });
        self.shot("page-drafts");
        self.model(|m, cx| {
            m.outbox_open = false;
            cx.notify();
        });
        let w = ws.clone();
        self.cx.update(|cx| w.update(cx, |w, cx| w.open_calendar(cx)));
        self.shot("page-calendar");
        self.cx.update(|cx| crate::assistant::new_ask(&model, cx));
        self.shot("page-ask");
        self.cx.update(|cx| crate::assistant::seed_preview(&model, cx));
        self.shot("page-ask-answer");
        self.model(|m, cx| m.show_view(View::Chats, cx));
        self.select_first();
        self.cx.update_window(self.window, |_, win, cx| w.update(cx, |w, cx| w.toggle_palette_for_snapshot(win, cx))).unwrap();
        self.shot("page-palette");
        self.cx.update_window(self.window, |_, win, cx| w.update(cx, |w, cx| w.toggle_palette_for_snapshot(win, cx))).unwrap();
        for (name, section) in
            [("general", Section::General), ("appearance", Section::Appearance), ("privacy", Section::Privacy), ("assistant", Section::Assistant)]
        {
            let m = model.clone();
            self.cx.update(|cx| crate::settings::open(m, section, cx));
            self.shot(&format!("page-settings-{name}"));
        }
        self.cx.update(crate::settings::close);
        self.cx.update(crate::shortcuts::open);
        self.shot("page-shortcuts");
        self.cx.update(crate::shortcuts::close);
        self.model(|m, cx| {
            m.sidebar_hidden = true;
            cx.notify();
        });
        self.shot("page-no-sidebar");
        self.model(|m, cx| {
            m.sidebar_hidden = false;
            cx.notify();
        });
        self.ui(|a, w, cx| a.open_setup(None, w, cx));
        self.shot("page-add-account");
        self.ui(|a, w, cx| {
            a.dismiss(w, cx);
        });
    }

    fn theme(&mut self, theme: Theme) {
        self.cx.update_window(self.window, |_, w, cx| crate::apply_theme(theme, w, cx)).unwrap();
    }
}

#[test]
#[ignore = "writes PNG files; run scripts/snapshot-headless.sh"]
fn render_scenes() {
    let out: PathBuf = std::env::var("BIRDSONG_SNAPSHOT_DIR").unwrap().into();
    // Without its own data dir this would open the real one.
    assert!(std::env::var_os("BIRDSONG_HOME").is_some(), "set BIRDSONG_HOME to a throwaway folder");
    let width: f32 = std::env::var("BIRDSONG_SNAPSHOT_WIDTH").ok().and_then(|h| h.parse().ok()).unwrap_or(1280.);
    let zoom: Option<f32> = std::env::var("BIRDSONG_SNAPSHOT_ZOOM").ok().and_then(|h| h.parse().ok());
    let height: f32 = std::env::var("BIRDSONG_SNAPSHOT_HEIGHT").ok().and_then(|h| h.parse().ok()).unwrap_or(820.);

    let rt = birdsong_core::runtime::build("birdsong-headless").unwrap();
    let store = Arc::new(Store::open(paths::database()).unwrap());
    let (config, _) = crate::accounts::read_config(&paths::config());
    let (engine, events) = Engine::new(store, rt.handle().clone(), Box::new(crate::factory));
    for account in &config.accounts {
        engine.register(account).unwrap();
    }
    engine.start_all();

    let mut cx = HeadlessAppContext::with_platform(
        Arc::new(gpui_apple::AppleTextSystem::new()),
        Arc::new(gpui_kit::assets::AllAssets),
        || Ok(Some(Box::new(gpui_macos::metal_renderer::MetalHeadlessRenderer::new()?))),
    );
    // The store and the connectors answer from real threads.
    cx.allow_parking();
    let model = cx.update(|cx| {
        gpui_kit::init(cx);
        crate::workspace::bind_keys(cx);
        let model = cx.new(|cx| Model::new(engine.clone(), events, cx));
        crate::keymap::install(model.clone(), cx);
        crate::zoom::install(cx);
        crate::appearance::install(cx);
        crate::a11y::install(cx);
        model
    });
    let mut workspace = None;
    let window = cx
        .open_window(size(gpui_kit::px(width), gpui_kit::px(height)), |window, cx| {
            crate::appearance::apply(window, cx);
            let view = cx.new(|cx| Workspace::new(model.clone(), window, cx));
            workspace = Some(view.clone());
            cx.new(|cx| gpui_kit::component::Root::new(view, window, cx))
        })
        .unwrap();
    let workspace = workspace.unwrap();
    let ui = cx.update(|cx| workspace.read(cx).accounts.clone());
    let mut s = Stage { cx, window: window.into(), model, ui, out };

    if let Some(z) = zoom {
        s.cx.update(|cx| crate::zoom::choose(z, cx));
    }
    s.pages(&workspace);

    for (mode, theme) in [("dark", Theme::dark()), ("light", Theme::light())] {
        s.theme(theme);
        for space in [None, Some(Space::Personal), Some(Space::Work)] {
            let model = s.model.clone();
            s.cx.update(|cx| model.update(cx, |m, cx| m.set_space(space, cx)));
            s.shot(&format!("{mode}-inbox-{}", space.map_or("all", Space::name).to_lowercase()));
        }
        let model = s.model.clone();
        s.cx.update(|cx| model.update(cx, |m, cx| m.set_space(None, cx)));
        s.ui(|a, w, cx| a.open_accounts(w, cx));
        s.shot(&format!("{mode}-accounts"));
        s.ui(|a, w, cx| {
            a.dismiss(w, cx);
        });
        for (name, step) in [("welcome", WELCOME), ("access", ACCESS), ("connect", CONNECT), ("finish", FINISH)] {
            s.ui(|a, w, cx| a.show_onboarding(step, w, cx));
            s.shot(&format!("{mode}-onboarding-{}-{name}", step + 1));
        }
        s.ui(|a, w, cx| a.finish_onboarding(w, cx));
    }
    engine.stop_all();
    drop(s);
    drop(rt);
}
