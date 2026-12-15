use std::path::PathBuf;
use std::time::Duration;

use gpui_kit::*;

use crate::model::Model;
use crate::theme::Theme;
use crate::workspace::Workspace;

pub fn run(dir: PathBuf, window: AnyWindowHandle, ws: Entity<Workspace>, model: Entity<Model>, cx: &mut App) {
    cx.spawn(async move |cx| {
        let exec = cx.background_executor().clone();
        let wait = |ms| exec.timer(Duration::from_millis(ms));
        wait(3500).await;
        let shot = |name: &str, cx: &mut AsyncApp| {
            let path = dir.join(format!("{name}.png"));
            let _ = window.update(cx, |_, w, cx| {
                for _ in 0..2 {
                    w.refresh();
                    w.draw(cx).clear(cx);
                }
            });
            let _ = window.update(cx, |_, w, _| match w.render_to_image() {
                Ok(img) => {
                    if let Err(e) = img.save(&path) {
                        eprintln!("snapshot {name}: {e}");
                    }
                }
                Err(e) => eprintln!("snapshot {name}: {e:#}"),
            });
        };
        let refresh = |cx: &mut AsyncApp| {
            let _ = window.update(cx, |_, w, _| w.refresh());
        };
        refresh(cx);
        wait(400).await;
        if std::env::var_os("BIRDSONG_BACKDROP_SHEET").is_some() {
            let _ = window.update(cx, |_, w, cx| crate::apply_theme(Theme::dark(), w, cx));
            model.update(cx, |m, cx| m.show_view(crate::views::View::Chats, cx));
            wait(500).await;
            let first = model.read_with(cx, |m, _| m.items.first().map(|i| i.conversation.id.clone()));
            if let Some(id) = first {
                model.update(cx, |m, cx| m.select(&id, cx));
            }
            wait(600).await;
            for v in crate::pixels::VARIANTS {
                crate::pixels::set_variant(v);
                refresh(cx);
                wait(250).await;
                shot(&format!("v-{}-chat", v.name()), cx);
            }
            cx.update(|cx| crate::assistant::new_ask(&model, cx));
            wait(400).await;
            cx.update(|cx| crate::assistant::seed_preview(&model, cx));
            wait(500).await;
            for v in crate::pixels::VARIANTS {
                crate::pixels::set_variant(v);
                refresh(cx);
                wait(250).await;
                shot(&format!("v-{}-agent", v.name()), cx);
            }
            cx.update(|cx| cx.quit());
            return;
        }
        if std::env::var_os("BIRDSONG_AGENT_PROBE").is_some() {
            agent_probe(window, &model, cx).await;
            cx.update(|cx| cx.quit());
            return;
        }
        if std::env::var_os("BIRDSONG_REPLY_PROBE").is_some() {
            reply_probe(&dir, window, &model, cx).await;
            cx.update(|cx| cx.quit());
            return;
        }
        if std::env::var_os("BIRDSONG_CLICK_PROBE").is_some() {
            click_probe(window, &model, cx).await;
            cx.update(|cx| cx.quit());
            return;
        }
        if std::env::var_os("BIRDSONG_KEY_PROBE").is_some() {
            key_probe(window, &model, cx).await;
            cx.update(|cx| cx.quit());
            return;
        }
        if let Some(request) = std::env::var_os("BIRDSONG_WEB_LOGIN_PROBE") {
            web_login_probe(&dir, request.as_ref(), cx).await;
            cx.update(|cx| cx.quit());
            return;
        }
        shot("1-inbox", cx);
        // Open the first unread conversation: once read, it stays listed while open.
        let first_unread = model.read_with(cx, |m, _| m.items.first().map(|i| i.conversation.id.clone()));
        if let Some(id) = first_unread {
            model.update(cx, |m, cx| m.select(&id, cx));
            wait(500).await;
            model.update(cx, |m, _| m.mark_read_if_needed());
            wait(900).await;
            refresh(cx);
            wait(200).await;
            shot("1-inbox-open", cx);
        }
        model.update(cx, |m, cx| m.show_view(crate::views::View::Chats, cx));
        wait(500).await;
        let first_chat = model.read_with(cx, |m, _| m.items.first().map(|i| i.conversation.id.clone()));
        if let Some(id) = first_chat.clone() {
            model.update(cx, |m, cx| m.select(&id, cx));
        }
        wait(500).await;
        refresh(cx);
        wait(200).await;
        shot("2-chat", cx);
        let group = model.read_with(cx, |m, _| m.items.iter().find(|i| i.conversation.participants.len() > 2).map(|i| i.conversation.id.clone()));
        if let Some(id) = group.or(first_chat.clone()) {
            model.update(cx, |m, cx| m.select(&id, cx));
            wait(500).await;
            let senders = model.read_with(cx, |m, _| {
                m.thread.as_ref().map(|(_, msgs)| msgs.iter().filter(|x| !x.outbound).map(|x| x.sender_handle.clone()).collect::<Vec<_>>())
            });
            let faces = birdsong_local::AvatarDirectory::shared();
            for h in senders.unwrap_or_default().into_iter().take(1) {
                faces.register_image(&h, crate::fixtures::avatar_png(&h));
            }
            model.update(cx, |m, cx| m.reload(cx));
            wait(400).await;
            let _ = window.update(cx, |_, w, cx| ws.update(cx, |ws, cx| ws.type_for_snapshot("thanks @", w, cx)));
            wait(200).await;
            refresh(cx);
            wait(200).await;
            shot("2-mention", cx);
            for key in ["down", "enter"] {
                let _ = window.update(cx, |_, w, cx| {
                    if let Ok(k) = Keystroke::parse(key) {
                        w.dispatch_keystroke(k, cx);
                    }
                });
                wait(150).await;
            }
            let typed = ws.read_with(cx, |ws, cx| ws.composer_text(cx));
            eprintln!("MENTION composer after pick: {typed:?}");
            refresh(cx);
            wait(200).await;
            shot("2-mention-picked", cx);
            let keys = |list: &'static [&'static str], cx: &mut AsyncApp| {
                for key in list {
                    let _ = window.update(cx, |_, w, cx| {
                        if let Ok(k) = Keystroke::parse(key) {
                            w.dispatch_keystroke(k, cx);
                        }
                    });
                }
            };
            let _ = window.update(cx, |_, w, cx| ws.update(cx, |ws, cx| ws.type_for_snapshot("so sad ", w, cx)));
            keys(&["shift-;->:", "s->s", "o->o"], cx);
            wait(200).await;
            refresh(cx);
            wait(200).await;
            shot("2-emoji", cx);
            keys(&["b->b", "shift-;->:", "space-> ", "shift-;->:", "f->f", "i->i"], cx);
            wait(150).await;
            keys(&["enter"], cx);
            wait(150).await;
            let typed = ws.read_with(cx, |ws, cx| ws.composer_text(cx));
            eprintln!("EMOJI composer after typing: {typed:?}");
            refresh(cx);
            wait(200).await;
            shot("2-emoji-picked", cx);
            let _ = window.update(cx, |_, w, cx| ws.update(cx, |ws, cx| ws.type_for_snapshot("", w, cx)));
            if let Some(id) = first_chat.clone() {
                model.update(cx, |m, cx| m.select(&id, cx));
            }
            wait(300).await;
        }
        let companion = model.read_with(cx, |m, _| m.companion.clone().map(|(id, _)| id));
        if let Some(id) = companion {
            model.update(cx, |m, cx| m.select(&id, cx));
            wait(500).await;
            refresh(cx);
            wait(200).await;
            shot("2-birdsong", cx);
            if let Some(id) = first_chat.clone() {
                model.update(cx, |m, cx| m.select(&id, cx));
            }
            wait(300).await;
        }
        for _ in 0..2 {
            let _ = window.update(cx, |_, w, cx| {
                if let Ok(k) = Keystroke::parse("cmd-=") {
                    w.dispatch_keystroke(k, cx);
                }
            });
        }
        wait(400).await;
        refresh(cx);
        wait(200).await;
        shot("2-chat-zoom", cx);
        for _ in 0..4 {
            let _ = window.update(cx, |_, w, cx| {
                if let Ok(k) = Keystroke::parse("cmd-=") {
                    w.dispatch_keystroke(k, cx);
                }
            });
        }
        wait(400).await;
        refresh(cx);
        wait(200).await;
        shot("2-chat-zoom-max", cx);
        let _ = window.update(cx, |_, w, cx| {
            if let Ok(k) = Keystroke::parse("cmd-0") {
                w.dispatch_keystroke(k, cx);
            }
        });
        wait(300).await;
        model.update(cx, |m, cx| m.show_view(crate::views::View::Mail, cx));
        wait(500).await;
        let first = model.read_with(cx, |m, _| m.items.first().map(|i| i.conversation.id.clone()));
        if let Some(id) = first {
            model.update(cx, |m, cx| m.select(&id, cx));
        }
        wait(500).await;
        refresh(cx);
        wait(200).await;
        shot("3-mail", cx);
        // Mail whose HTML is built from layout tables.
        let invoice = model.read_with(cx, |m, _| m.items.iter().find(|i| i.conversation.title.contains("2941")).map(|i| i.conversation.id.clone()));
        if let Some(id) = invoice {
            model.update(cx, |m, cx| m.select(&id, cx));
        }
        wait(500).await;
        refresh(cx);
        wait(200).await;
        shot("3-mail-html", cx);
        let _ = window.update(cx, |_, w, cx| ws.update(cx, |ws, cx| ws.toggle_palette_for_snapshot(w, cx)));
        wait(400).await;
        shot("4-palette", cx);
        let _ = window.update(cx, |_, w, cx| ws.update(cx, |ws, cx| ws.toggle_palette_for_snapshot(w, cx)));
        model.update(cx, |m, cx| m.set_search("demo".into(), cx));
        wait(500).await;
        refresh(cx);
        wait(200).await;
        shot("5-search", cx);
        model.update(cx, |m, cx| m.set_search("zzqx".into(), cx));
        wait(500).await;
        refresh(cx);
        wait(200).await;
        shot("5-search-empty", cx);
        model.update(cx, |m, cx| m.set_search(String::new(), cx));
        model.update(cx, |m, cx| m.set_filter(birdsong_core::FeedFilter::Archived, cx));
        wait(500).await;
        refresh(cx);
        wait(200).await;
        shot("5-archive-empty", cx);
        model.update(cx, |m, cx| m.set_filter(birdsong_core::FeedFilter::All, cx));
        wait(300).await;
        model.update(cx, |m, cx| {
            if let Some(c) = m.items.first().map(|i| i.conversation.clone()) {
                let _ = m.engine.store.enqueue_draft(&birdsong_core::outbox::Draft {
                    account_id: c.account_id.clone(),
                    conversation_id: c.id.clone(),
                    conversation_external_id: c.external_id.clone(),
                    conversation_title: c.title.clone(),
                    network: None,
                    body: "Sounds good, I can do Thursday after 3.".into(),
                    created_by: "agent".into(),
                    envelope: None,
                });
            }
            m.outbox_open = true;
            m.load_outbox(cx);
        });
        wait(500).await;
        refresh(cx);
        wait(200).await;
        shot("13-outbox", cx);
        let _ = window.update(cx, |_, w, cx| ws.update(cx, |ws, cx| ws.edit_first_draft_for_snapshot(w, cx)));
        wait(300).await;
        refresh(cx);
        wait(200).await;
        shot("14-outbox-edit", cx);
        ws.update(cx, |ws, _| ws.outbox_edit = None);
        model.update(cx, |m, cx| {
            m.outbox_open = false;
            cx.notify();
        });
        ws.update(cx, |ws, cx| ws.open_calendar(cx));
        wait(500).await;
        refresh(cx);
        wait(300).await;
        shot("7-calendar", cx);
        model.update(cx, |m, cx| {
            m.set_search(String::new(), cx);
            m.show_view(crate::views::View::Chats, cx);
        });
        wait(500).await;
        media_scenes(&dir, window, &model, cx).await;
        let _ = window.update(cx, |_, w, cx| crate::apply_theme(Theme::dark(), w, cx));
        wait(500).await;
        refresh(cx);
        wait(300).await;
        shot("6-chat-dark", cx);
        ws.update(cx, |ws, cx| ws.open_calendar(cx));
        wait(500).await;
        refresh(cx);
        wait(300).await;
        shot("8-calendar-dark", cx);
        let _ = window.update(cx, |_, w, cx| crate::apply_theme(Theme::light(), w, cx));
        cx.update(|cx| crate::assistant::new_ask(&model, cx));
        wait(600).await;
        refresh(cx);
        wait(300).await;
        shot("9-assistant-home", cx);
        cx.update(|cx| crate::assistant::seed_preview(&model, cx));
        wait(500).await;
        refresh(cx);
        wait(300).await;
        shot("10-assistant", cx);
        model.update(cx, |m, cx| m.show_view(crate::views::View::Chats, cx));
        wait(500).await;
        let first = model.read_with(cx, |m, _| m.items.first().map(|i| i.conversation.id.clone()));
        if let Some(id) = first {
            model.update(cx, |m, cx| m.select(&id, cx));
        }
        wait(500).await;
        cx.update(|cx| crate::assistant::seed_summary(&model, cx));
        refresh(cx);
        wait(300).await;
        shot("11-summary", cx);
        let _ = window.update(cx, |_, w, cx| crate::apply_theme(Theme::dark(), w, cx));
        cx.update(|cx| crate::assistant::new_ask(&model, cx));
        wait(500).await;
        refresh(cx);
        wait(300).await;
        shot("12-assistant-home-dark", cx);
        let _ = window.update(cx, |_, w, cx| crate::apply_theme(Theme::light(), w, cx));
        // Read everything: Inbox empties, while Chats and Mail still list it all.
        model.update(cx, |m, cx| {
            let ids: Vec<String> = m.store.feed(&birdsong_core::FeedQuery { filter: birdsong_core::FeedFilter::Unread, limit: 1000, ..Default::default() })
                .unwrap_or_default()
                .into_iter()
                .map(|i| i.conversation.id)
                .collect();
            for id in ids {
                let _ = m.store.mark_read(&id, true);
            }
            m.show_view(crate::views::View::Inbox, cx);
        });
        wait(700).await;
        refresh(cx);
        wait(200).await;
        shot("15-inbox-empty", cx);
        model.update(cx, |m, cx| m.show_view(crate::views::View::Chats, cx));
        wait(600).await;
        refresh(cx);
        wait(200).await;
        shot("16-chats-all-read", cx);
        crate::accounts::snapshot_scenes(window, &ws, &model, &shot, cx).await;
        bridge_scenes(window, &ws, &shot, cx).await;
        cx.update(|cx| cx.quit());
    })
    .detach();
}

/// Signing in to chat networks, with made-up steps and no helper behind them.
async fn bridge_scenes(window: AnyWindowHandle, ws: &Entity<Workspace>, shot: &impl Fn(&str, &mut AsyncApp), cx: &mut AsyncApp) {
    use birdsong_bridge_client::{CookieRequest, Field, FieldOption, Flow, Step};

    use crate::bridge_login::Fake;

    let exec = cx.background_executor().clone();
    let ui = ws.read_with(cx, |w, _| w.accounts.clone());
    let flow = |id: &str, name: &str, description: &str| Flow { id: id.into(), name: name.into(), description: description.into() };
    let field = |kind: &str, name: &str, description: &str| Field {
        id: kind.into(),
        name: name.into(),
        description: description.into(),
        kind: kind.into(),
        ..Default::default()
    };
    let steps = || {
        vec![
            (
                "3-methods",
                "whatsapp",
                Fake::Methods(vec![
                    flow("qr", "QR code", "Scan a code with WhatsApp on your phone"),
                    flow("phone", "Phone number", "Enter a code in WhatsApp on your phone"),
                ]),
            ),
            (
                "4-qr",
                "whatsapp",
                Fake::Step(Step::Qr {
                    instructions: "Open WhatsApp on your phone, go to Linked devices and scan this code.".into(),
                    data: "2@demoDEMOdemo0123456789+/".repeat(9),
                    image_url: None,
                }),
            ),
            (
                "5-code",
                "whatsapp",
                Fake::Step(Step::Code {
                    instructions: "Enter this code in WhatsApp on your phone.".into(),
                    data: "ABCD-1234".into(),
                    image_url: None,
                }),
            ),
            (
                "6-input",
                "telegram",
                Fake::Step(Step::Input {
                    instructions: "Telegram sent a code to your other devices.".into(),
                    fields: vec![
                        field("phone_number", "Phone number", "With the country code"),
                        field("password", "Password", ""),
                        Field {
                            options: ["Text message", "Phone call"].map(|o| FieldOption { value: o.into(), label: o.into() }).into(),
                            ..field("select", "Get the code by", "")
                        },
                    ],
                }),
            ),
            (
                "7-browser",
                "linkedin",
                Fake::Step(Step::Browser {
                    instructions: String::new(),
                    cookies: CookieRequest { url: "https://www.linkedin.com/login".into(), ..Default::default() },
                }),
            ),
            ("8-error", "signal", Fake::Failed("Signal didn't accept the code in time. Codes last one minute.".into())),
        ]
    };
    for (theme, suffix) in [(Theme::light(), ""), (Theme::dark(), "-dark")] {
        let take = async |name: &str, cx: &mut AsyncApp| {
            exec.timer(Duration::from_millis(350)).await;
            let _ = window.update(cx, |_, w, _| w.refresh());
            exec.timer(Duration::from_millis(150)).await;
            shot(&format!("bridge-{name}{suffix}"), cx);
        };
        let _ = window.update(cx, |_, w, cx| {
            crate::apply_theme(theme, w, cx);
            ui.update(cx, |a, cx| a.show_onboarding(1, w, cx));
        });
        take("1-onboarding", cx).await;
        let _ = window.update(cx, |_, w, cx| {
            ui.update(cx, |a, cx| {
                a.unstage(w, cx);
                a.open_setup(None, w, cx);
            })
        });
        take("2-networks", cx).await;
        for (name, network, fake) in steps() {
            let _ = window.update(cx, |_, w, cx| ui.update(cx, |a, cx| a.stage_bridge(network, fake, w, cx)));
            take(name, cx).await;
        }
        let _ = window.update(cx, |_, w, cx| ui.update(cx, |a, cx| a.stage_signed_out(w, cx)));
        take("9-signed-out", cx).await;
        let _ = window.update(cx, |_, w, cx| ui.update(cx, |a, cx| a.unstage(w, cx)));
    }
}

/// Runs the real sign-in window against the request in a JSON file and writes what it
/// collected to `web-login.json`. For local test pages only: the values land on disk.
async fn web_login_probe(dir: &std::path::Path, request: &std::path::Path, cx: &mut AsyncApp) {
    let parsed = std::fs::read(request).ok().and_then(|b| serde_json::from_slice(&b).ok());
    let Some(request): Option<birdsong_bridge_client::CookieRequest> = parsed else { return eprintln!("web login probe: bad request file") };
    let local = request.url.starts_with("http://127.0.0.1:") || request.url.starts_with("http://localhost:");
    if !local {
        return eprintln!("web login probe: only local pages");
    }
    let titles = std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
    let close_after = std::env::var("BIRDSONG_WEB_LOGIN_CLOSE").ok().and_then(|v| v.parse::<u32>().ok());
    let seen = titles.clone();
    let _watch = cx.spawn(async move |cx| {
        for tick in 0..10_000_u32 {
            cx.background_executor().timer(Duration::from_millis(200)).await;
            for (title, window) in login_windows() {
                if !seen.borrow().contains(&title) {
                    seen.borrow_mut().push(title);
                }
                if tick == 5 {
                    press_select_all(&window);
                }
                if close_after == Some(tick) {
                    window.performClose(None);
                }
            }
        }
    });
    let result = cx.update(|cx| crate::web_login::collect(request, "Sign in to Probe", cx)).await;
    let left = login_windows().len();
    let titles = titles.borrow().clone();
    let json = match result {
        Ok(fields) => serde_json::json!({ "fields": fields, "titles": titles, "windows_left": left }),
        Err(e) => serde_json::json!({
            "error": format!("{e:#}"), "closed": e.is::<crate::web_login::Closed>(), "titles": titles, "windows_left": left,
        }),
    };
    let _ = std::fs::write(dir.join("web-login.json"), json.to_string());
}

/// ⌘A, which like paste only works if the sign-in window routes it to the page.
fn press_select_all(window: &objc2_app_kit::NSWindow) {
    use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSEventType};
    use objc2_foundation::{NSPoint, NSString};
    let a = NSString::from_str("a");
    let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
        NSEventType::KeyDown, NSPoint::new(0., 0.), NSEventModifierFlags::Command, 0., window.windowNumber(), None, &a, &a, false, 0,
    );
    if let Some(event) = event {
        window.performKeyEquivalent(&event);
    }
}

fn login_windows() -> Vec<(String, objc2::rc::Retained<objc2_app_kit::NSWindow>)> {
    let Some(mtm) = objc2::MainThreadMarker::new() else { return Vec::new() };
    let windows = objc2_app_kit::NSApplication::sharedApplication(mtm).windows();
    windows.iter().map(|w| (w.title().to_string(), w)).filter(|(t, w)| t.contains("Sign in to Probe") && w.isVisible()).collect()
}

fn capture(dir: &std::path::Path, name: &str, window: AnyWindowHandle, cx: &mut AsyncApp) {
    let path = dir.join(format!("{name}.png"));
    let _ = window.update(cx, |_, w, cx| {
        for _ in 0..2 {
            w.refresh();
            w.draw(cx).clear(cx);
        }
    });
    let _ = window.update(cx, |_, w, _| match w.render_to_image() {
        Ok(img) => {
            if let Err(e) = img.save(&path) {
                eprintln!("snapshot {name}: {e}");
            }
        }
        Err(e) => eprintln!("snapshot {name}: {e:#}"),
    });
}

async fn media_scenes(dir: &std::path::Path, window: AnyWindowHandle, model: &Entity<Model>, cx: &mut AsyncApp) {
    let exec = cx.background_executor().clone();
    let wait = |ms| exec.timer(Duration::from_millis(ms));
    let avatars = birdsong_local::AvatarDirectory::shared();
    let (handles, target) = model.read_with(cx, |m, _| {
        let handles: Vec<String> = m.items.iter().map(|i| i.conversation.external_id.clone()).collect();
        let target = m
            .items
            .iter()
            .find(|i| i.conversation.participants.len() > 2)
            .or_else(|| m.items.first())
            .map(|i| i.conversation.id.clone());
        (handles, target)
    });
    for h in handles {
        avatars.register_image(&h, crate::fixtures::avatar_png(&h));
    }
    let Some(target) = target else { return };
    model.update(cx, |m, cx| m.select(&target, cx));
    wait(900).await;
    let Some(image) = crate::fixtures::write_landscape(dir) else { return };
    let photo = model.update(cx, |m, cx| {
        let (conv, msgs) = m.thread.as_mut()?;
        for p in conv.participants.iter().chain(msgs.iter().map(|x| &x.sender_handle)) {
            avatars.register_image(p, crate::fixtures::avatar_png(p));
        }
        let base = msgs.iter().rev().find(|x| !x.outbound).or(msgs.last())?.clone();
        let photo = crate::fixtures::photo_message(&base, &image)?;
        msgs.push(photo.clone());
        let mut link = base.clone();
        link.id = format!("{}-link", base.id);
        link.sent_at = photo.sent_at + 1;
        link.attachments.clear();
        link.body = "Recap is up: https://example.com/blog/offsite-recap".into();
        crate::embeds::seed(crate::embeds::Preview {
            url: "https://example.com/blog/offsite-recap".into(),
            site: "Example Blog".into(),
            title: "What we learned at the autumn offsite".into(),
            description: "Three days, two whiteboards and one very long list of things the sync engine should never do again.".into(),
            image_url: Some("https://example.com/card.png".into()),
            image: Some(image.clone()),
            direct_image: false,
        });
        msgs.push(link);
        cx.notify();
        photo.attachments.first().cloned()
    });
    wait(900).await;
    capture(dir, "media-1-thread", window, cx);
    wait(900).await;
    capture(dir, "media-1-thread", window, cx);
    if let Some(att) = photo
        && let Some(media) = crate::media::ready(&att)
    {
        let _ = window.update(cx, |_, w, cx| crate::media::open_viewer(att, media, w, cx));
        wait(400).await;
        capture(dir, "media-2-viewer", window, cx);
        wait(2000).await;
        capture(dir, "media-2-viewer", window, cx);
        cx.update(crate::media::close_viewer);
    }
    cx.update(crate::shortcuts::open);
    wait(400).await;
    capture(dir, "media-3-shortcuts", window, cx);
    cx.update(crate::shortcuts::close);
    wait(200).await;
}

async fn key_probe(window: AnyWindowHandle, model: &Entity<Model>, cx: &mut AsyncApp) {
    let exec = cx.background_executor().clone();
    let wait = |ms| exec.timer(Duration::from_millis(ms));
    let _sub = cx.update(|cx| {
        cx.observe_keystrokes(|e, _, _| {
            let ctx: Vec<String> = e.context_stack.iter().map(|c| format!("{c:?}")).collect();
            let action = e.action.as_ref().map(|a| a.name()).unwrap_or("-");
            eprintln!("PROBE {:?} -> {action}   [{}]", e.keystroke, ctx.join(" > "));
        })
    });
    let strokes = [
        "cmd-k", "escape", "cmd-1", "cmd-2", "cmd-3", "cmd-4", "cmd-5", "cmd-2", "cmd-}", "cmd-{", "cmd-l", "escape", "cmd-p", "escape", "cmd-j",
        "cmd-shift-u", "cmd-shift-u", "cmd-shift-m", "cmd-shift-m", "cmd-/", "escape", "cmd-shift-e", "escape", "cmd-f",
        "escape", "cmd-ctrl-s", "cmd-ctrl-s", "alt-down", "alt-down", "alt-down", "alt-down", "alt-down", "alt-up", "alt-up", "alt-up", "alt-up", "alt-up", "alt-up", "cmd-n", "cmd-2", "j", "k", "cmd-5", "cmd-2", "j", "cmd-,", "escape", "j",
    ];
    for phase in ["list", "composer"] {
        if phase == "composer" {
            model.update(cx, |m, cx| m.show_view(crate::views::View::Chats, cx));
            wait(400).await;
            let second = model.read_with(cx, |m, _| m.items.get(1).map(|i| i.conversation.id.clone()));
            if let Some(id) = second {
                model.update(cx, |m, cx| m.select(&id, cx));
            }
        }
        wait(600).await;
        let _ = window.update(cx, |_, w, _| w.refresh());
        wait(200).await;
        eprintln!("PROBE ==== {phase}");
        for s in strokes {
            let _ = window.update(cx, |_, w, cx| {
                if let Ok(k) = Keystroke::parse(s) {
                    let handled = w.dispatch_keystroke(k, cx);
                    let mode = format!("{:?}", model.read(cx).mode);
                    eprintln!("PROBE   {s}: handled={handled} mode={mode}");
                }
            });
            wait(150).await;
            let _ = window.update(cx, |_, w, _| w.refresh());
            wait(100).await;
        }
    }
}

async fn click_probe(window: AnyWindowHandle, model: &Entity<Model>, cx: &mut AsyncApp) {
    let exec = cx.background_executor().clone();
    let wait = |ms| exec.timer(Duration::from_millis(ms));
    let report = |label: &str, cx: &mut AsyncApp| {
        let _ = window.update(cx, |_, w, cx| {
            for _ in 0..2 {
                w.refresh();
                w.draw(cx).clear(cx);
            }
            let ctx: Vec<String> = w.context_stack().iter().map(|c| format!("{c:?}")).collect();
            let sel = model.read(cx).selected.clone().unwrap_or_default();
            eprintln!("CLICK {label}: focus=[{}] selected={sel}", ctx.join(" > "));
        });
    };
    let click = |x: f32, y: f32, cx: &mut AsyncApp| {
        let _ = window.update(cx, |_, w, cx| {
            let position = point(gpui_kit::px(x), gpui_kit::px(y));
            w.dispatch_event(PlatformInput::MouseMove(MouseMoveEvent { position, ..Default::default() }), cx);
            w.refresh();
            w.draw(cx).clear(cx);
            w.dispatch_event(
                PlatformInput::MouseDown(MouseDownEvent { button: MouseButton::Left, position, click_count: 1, ..Default::default() }),
                cx,
            );
            w.dispatch_event(
                PlatformInput::MouseUp(MouseUpEvent { button: MouseButton::Left, position, click_count: 1, ..Default::default() }),
                cx,
            );
        });
    };
    model.update(cx, |m, cx| m.show_view(crate::views::View::Chats, cx));
    wait(600).await;
    report("launch", cx);
    for (label, y) in [("click row 2", 170.), ("click row 1", 112.), ("click row 1 again", 112.)] {
        click(384., y, cx);
        wait(400).await;
        report(label, cx);
    }
    for s in ["cmd-}", "cmd-shift-u", "cmd-k", "escape", "escape", "j", "k", "cmd-{", "cmd-l", "escape"] {
        probe_key(window, s, cx);
        wait(300).await;
        report(&format!("after {s}"), cx);
    }
}

fn probe_key(window: AnyWindowHandle, s: &'static str, cx: &mut AsyncApp) {
    let Ok(k) = Keystroke::parse(s) else { return };
    let label = s.to_string();
    let _ = window.update(cx, move |_, w, cx| {
        let handled = w.dispatch_keystroke(k, cx);
        eprintln!("CLICK   key {label} handled={handled}");
    });
}

async fn agent_probe(window: AnyWindowHandle, model: &Entity<Model>, cx: &mut AsyncApp) {
    let exec = cx.background_executor().clone();
    let wait = |ms| exec.timer(Duration::from_millis(ms));
    cx.update(|_| crate::agent::force_for_probe());
    model.update(cx, |m, cx| m.show_view(crate::views::View::Chats, cx));
    wait(600).await;
    let target = model.read_with(cx, |m, _| {
        m.items.iter().find(|i| {
            m.store.conversation_tail(&i.conversation.id, 1).ok().flatten().and_then(|(_, msgs)| msgs.last().map(|l| !l.outbound && !l.read)).unwrap_or(false)
        })
        .map(|i| i.conversation.id.clone())
    });
    let Some(id) = target else {
        eprintln!("AGENT no unread inbound chat in the demo data");
        return;
    };
    model.update(cx, |m, cx| {
        m.mode = crate::model::Mode::Calendar;
        cx.notify();
    });
    eprintln!("AGENT scheduling {id}");
    cx.update(|cx| crate::agent::schedule(id.clone(), cx));
    wait(8000).await;
    let drafts = model.read_with(cx, |m, _| m.store.outbox(Some(birdsong_core::OutboxStatus::Pending)).unwrap_or_default());
    for d in drafts.iter().filter(|d| d.created_by == "auto-draft") {
        eprintln!("AGENT draft for {} [{}]: {}", d.conversation_title, d.network.clone().unwrap_or_default(), d.body);
    }
    cx.update(|cx| crate::agent::schedule(id.clone(), cx));
    wait(5000).await;
    let count = model.read_with(cx, |m, _| {
        m.store.outbox(Some(birdsong_core::OutboxStatus::Pending)).unwrap_or_default().iter().filter(|d| d.created_by == "auto-draft").count()
    });
    eprintln!("AGENT auto-drafts after a second trigger: {count}");
    let _ = window.update(cx, |_, w, _| w.remove_window());
    wait(800).await;
    let (windows, alive) = cx.update(|cx| (cx.windows().len(), crate::background::model(cx).is_some()));
    eprintln!("AGENT after close: windows={windows} model_alive={alive}");
    cx.update(|cx| {
        if let Some(m) = crate::background::model(cx) {
            crate::open_main_window(m, false, cx);
        }
    });
    wait(800).await;
    let windows = cx.update(|cx| cx.windows().len());
    eprintln!("AGENT after reopen: windows={windows}");
}

async fn reply_probe(dir: &std::path::Path, window: AnyWindowHandle, model: &Entity<Model>, cx: &mut AsyncApp) {
    let exec = cx.background_executor().clone();
    let wait = |ms| exec.timer(Duration::from_millis(ms));
    model.update(cx, |m, cx| m.show_view(crate::views::View::Chats, cx));
    wait(600).await;
    let target = model.read_with(cx, |m, _| {
        m.items.first().map(|i| i.conversation.id.clone())
    });
    let Some(target) = target else { return };
    model.update(cx, |m, cx| m.select(&target, cx));
    wait(900).await;
    model.update(cx, |m, cx| {
        if let Some((_, msgs)) = m.thread.as_mut() {
            let at = msgs.last().map_or(0, |x| x.sent_at) + 60_000;
            if let Some(last) = msgs.iter_mut().rev().find(|x| x.outbound) {
                last.receipt = birdsong_core::Receipt::Read(at);
            }
        }
        cx.notify();
    });
    wait(300).await;
    capture(dir, "reply-0-receipt", window, cx);
    let size = window.update(cx, |_, w, _| w.viewport_size()).ok();
    let Some(size) = size else { return };
    let (w, h) = (size.width.to_f64() as f32, size.height.to_f64() as f32);
    let (x, y) = (w * 0.62, h - 135.);
    let send = |input: PlatformInput, cx: &mut AsyncApp| {
        let _ = window.update(cx, |_, w, cx| {
            w.dispatch_event(input, cx);
            w.refresh();
            w.draw(cx).clear(cx);
        });
    };
    let at = |dx: f32| point(gpui_kit::px(x + dx), gpui_kit::px(y));
    if let Some(image) = crate::fixtures::write_landscape(dir) {
        let drop_at = point(gpui_kit::px(w * 0.6), gpui_kit::px(h * 0.4));
        let paths = ExternalPaths(vec![image].into());
        send(PlatformInput::FileDrop(FileDropEvent::Entered { position: drop_at, paths }), cx);
        send(PlatformInput::FileDrop(FileDropEvent::Pending { position: drop_at }), cx);
        send(PlatformInput::FileDrop(FileDropEvent::Submit { position: drop_at }), cx);
        wait(500).await;
        let n = model.read_with(cx, |m, _| m.attachments.len());
        eprintln!("REPLY attachments after drop: {n}");
        capture(dir, "reply-5-attachment", window, cx);
        model.update(cx, |m, cx| m.detach(0, cx));
    }
    send(PlatformInput::MouseMove(MouseMoveEvent { position: at(0.), ..Default::default() }), cx);
    send(PlatformInput::MouseDown(MouseDownEvent { button: MouseButton::Left, position: at(0.), click_count: 1, ..Default::default() }), cx);
    for dx in [10., 25., 40.] {
        send(PlatformInput::MouseMove(MouseMoveEvent { position: at(dx), pressed_button: Some(MouseButton::Left), ..Default::default() }), cx);
    }
    wait(200).await;
    capture(dir, "reply-1-dragging", window, cx);
    send(PlatformInput::MouseMove(MouseMoveEvent { position: at(80.), pressed_button: Some(MouseButton::Left), ..Default::default() }), cx);
    send(PlatformInput::MouseUp(MouseUpEvent { button: MouseButton::Left, position: at(80.), click_count: 1, ..Default::default() }), cx);
    wait(400).await;
    let replying = model.read_with(cx, |m, _| m.reply_to.as_ref().map(|r| r.id.clone()));
    eprintln!("REPLY after drag: {replying:?}");
    capture(dir, "reply-2-banner", window, cx);
    probe_key(window, "escape", cx);
    wait(200).await;
    let after = model.read_with(cx, |m, _| m.reply_to.is_some());
    eprintln!("REPLY after escape: replying={after}");
    send(PlatformInput::MouseMove(MouseMoveEvent { position: at(0.), ..Default::default() }), cx);
    send(PlatformInput::MouseDown(MouseDownEvent { button: MouseButton::Right, position: at(0.), click_count: 1, ..Default::default() }), cx);
    send(PlatformInput::MouseUp(MouseUpEvent { button: MouseButton::Right, position: at(0.), click_count: 1, ..Default::default() }), cx);
    wait(400).await;
    capture(dir, "reply-3-menu", window, cx);
    let ctx = window.update(cx, |_, w, _| w.context_stack().iter().map(|c| format!("{c:?}")).collect::<Vec<_>>().join(" > ")).unwrap_or_default();
    eprintln!("REPLY menu focus: {ctx}");
    let item = point(gpui_kit::px(x + 30.), gpui_kit::px(y + 16.));
    send(PlatformInput::MouseMove(MouseMoveEvent { position: item, ..Default::default() }), cx);
    wait(500).await;
    capture(dir, "reply-4-react", window, cx);
    probe_key(window, "escape", cx);
    probe_key(window, "escape", cx);
    wait(200).await;
}
