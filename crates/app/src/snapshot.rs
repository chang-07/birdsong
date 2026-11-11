use std::path::PathBuf;
use std::time::Duration;

use gpui_kit::*;

use crate::model::{Model, Tab};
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
                w.refresh();
                w.draw(cx).clear(cx);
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
        shot("1-inbox", cx);
        let _ = model.update(cx, |m, cx| m.set_tab(Tab::Chats, cx));
        wait(500).await;
        let first = model.read_with(cx, |m, _| m.items.first().map(|i| i.conversation.id.clone()));
        if let Some(id) = first {
            let _ = model.update(cx, |m, cx| m.select(&id, cx));
        }
        wait(500).await;
        refresh(cx);
        wait(200).await;
        shot("2-chat", cx);
        let _ = model.update(cx, |m, cx| m.set_tab(Tab::Mail, cx));
        wait(500).await;
        let first = model.read_with(cx, |m, _| m.items.first().map(|i| i.conversation.id.clone()));
        if let Some(id) = first {
            let _ = model.update(cx, |m, cx| m.select(&id, cx));
        }
        wait(500).await;
        refresh(cx);
        wait(200).await;
        shot("3-mail", cx);
        let _ = window.update(cx, |_, w, cx| ws.update(cx, |ws, cx| ws.toggle_palette_for_snapshot(w, cx)));
        wait(400).await;
        shot("4-palette", cx);
        let _ = window.update(cx, |_, w, cx| ws.update(cx, |ws, cx| ws.toggle_palette_for_snapshot(w, cx)));
        let _ = model.update(cx, |m, cx| m.set_search("demo".into(), cx));
        wait(500).await;
        refresh(cx);
        wait(200).await;
        shot("5-search", cx);
        model.update(cx, |m, cx| m.set_search(String::new(), cx));
        ws.update(cx, |ws, cx| ws.open_calendar(cx));
        wait(500).await;
        refresh(cx);
        wait(300).await;
        shot("7-calendar", cx);
        let _ = model.update(cx, |m, cx| {
            m.set_search(String::new(), cx);
            m.set_tab(Tab::Chats, cx);
        });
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
        model.update(cx, |m, cx| m.set_tab(Tab::Chats, cx));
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
        crate::accounts::snapshot_scenes(window, &ws, &model, &shot, cx).await;
        let _ = cx.update(|cx| cx.quit());
    })
    .detach();
}
