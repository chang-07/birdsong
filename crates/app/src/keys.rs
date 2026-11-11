use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use birdsong_core::{AccountConfig, Engine};
use birdsong_matrix::ImportResult;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::*;

#[allow(unused_imports)]
use crate::zoom::px;

use crate::accounts::{Kind, button, card, field, note, status_banner};
use crate::setup::Status;
use crate::theme::Theme;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum KeyMode {
    Recovery,
    File,
}

pub fn can_run(mode: KeyMode, code: &str, file: Option<&Path>, passphrase: &str) -> bool {
    match mode {
        KeyMode::Recovery => !code.trim().is_empty(),
        KeyMode::File => file.is_some() && !passphrase.is_empty(),
    }
}

pub fn recovery_outcome(r: ImportResult) -> Result<String, String> {
    if r.total == 0 {
        return Err("The backup was empty — this account may not have key backup enabled.".into());
    }
    Ok(if r.imported > 0 {
        format!("Restored {} of {} room keys. Messages will decrypt as the next sync replays them.", r.imported, r.total)
    } else {
        format!("All {} keys were already on this device. Backup uploads and the device signature are now active.", r.total)
    })
}

pub fn import_outcome(r: ImportResult) -> Result<String, String> {
    if r.imported == 0 {
        return Err(if r.total > 0 {
            format!("The file held {} keys but none were new — this device already had them.", r.total)
        } else {
            "No keys were found in that file. Check the passphrase matches the export.".into()
        });
    }
    Ok(format!("Imported {} of {} room keys. Earlier messages will decrypt as the next sync replays them.", r.imported, r.total))
}

pub enum KeyEvent {
    Close,
}

impl EventEmitter<KeyEvent> for KeyImport {}

pub struct KeyImport {
    engine: Arc<Engine>,
    account: AccountConfig,
    mode: KeyMode,
    code: Entity<InputState>,
    passphrase: Entity<InputState>,
    file: Option<PathBuf>,
    importing: bool,
    status: Option<Status>,
    _subs: Vec<Subscription>,
}

enum Job {
    Recovery(String),
    File(PathBuf, String),
}

impl KeyImport {
    pub fn new(engine: Arc<Engine>, account: AccountConfig, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let code = cx.new(|cx| InputState::new(window, cx).placeholder("EsTc 9QNu …"));
        let passphrase = cx.new(|cx| InputState::new(window, cx).masked(true));
        let subs = [&code, &passphrase]
            .into_iter()
            .map(|i| {
                cx.subscribe(i, |this, _, ev: &InputEvent, cx| match ev {
                    InputEvent::PressEnter { .. } => this.run(cx),
                    InputEvent::Change => cx.notify(),
                    _ => {}
                })
            })
            .collect();
        code.update(cx, |s, cx| s.focus(window, cx));
        Self { engine, account, mode: KeyMode::Recovery, code, passphrase, file: None, importing: false, status: None, _subs: subs }
    }

    pub fn set_mode(&mut self, mode: KeyMode, cx: &mut Context<Self>) {
        self.mode = mode;
        self.status = None;
        cx.notify();
    }

    fn ready(&self, cx: &App) -> bool {
        can_run(self.mode, &self.code.read(cx).value(), self.file.as_deref(), &self.passphrase.read(cx).value())
    }

    fn choose_file(&mut self, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose the room key export file".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(mut picked))) = paths.await
                && let Some(path) = picked.pop()
            {
                let _ = this.update(cx, |k, cx| {
                    k.file = Some(path);
                    k.status = None;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn run(&mut self, cx: &mut Context<Self>) {
        if self.importing || !self.ready(cx) {
            return;
        }
        let job = match (self.mode, self.file.clone()) {
            (KeyMode::Recovery, _) => Job::Recovery(self.code.read(cx).value().trim().to_string()),
            (KeyMode::File, Some(path)) => Job::File(path, self.passphrase.read(cx).value().to_string()),
            (KeyMode::File, None) => return,
        };
        let Some(connector) = self.engine.connector(&self.account.id) else {
            self.status = Some(Status::Failure("This account isn't running. Reconnect it and try again.".into()));
            cx.notify();
            return;
        };
        self.importing = true;
        self.status = None;
        let rt = self.engine.runtime().clone();
        let fut = async move {
            let Some(matrix) = birdsong_matrix::as_matrix(&*connector) else {
                return Err("Only Matrix accounts hold room keys.".to_string());
            };
            match job {
                Job::Recovery(code) => {
                    matrix.restore_from_recovery(&code).await.map_err(|e| format!("{e:#}")).and_then(recovery_outcome)
                }
                Job::File(path, passphrase) => {
                    let contents = tokio::fs::read_to_string(&path).await.map_err(|_| "Could not read that file.".to_string())?;
                    matrix.import_room_keys(contents, passphrase).await.map_err(|e| format!("{e:#}")).and_then(import_outcome)
                }
            }
        };
        let task = cx.background_executor().spawn(async move { rt.spawn(fut).await });
        cx.spawn(async move |this, cx| {
            let result = task.await.unwrap_or_else(|e| Err(e.to_string()));
            let ok = result.is_ok();
            let _ = this.update(cx, |k, cx| {
                k.importing = false;
                k.status = Some(match result {
                    Ok(s) => Status::Success(s),
                    Err(e) => Status::Failure(e),
                });
                cx.notify();
            });
            if ok {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                let _ = this.update(cx, |_, cx| cx.emit(KeyEvent::Close));
            }
        })
        .detach();
        cx.notify();
    }
}

impl Render for KeyImport {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx);
        let recovery = self.mode == KeyMode::Recovery;
        let ready = self.ready(cx) && !self.importing;
        let segment = |id: &'static str, label: &'static str, mode: KeyMode, on: bool, cx: &mut Context<Self>| {
            div()
                .id(id)
                .flex_1()
                .h(px(26.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if on { t.text } else { t.text3 })
                .when(on, |d| d.bg(t.page).shadow_sm())
                .cursor_pointer()
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| this.set_mode(mode, cx)))
        };
        let form = if recovery {
            div()
                .flex()
                .flex_col()
                .gap(px(14.))
                .child(note(
                    &t,
                    "This is the recovery code the service gave you when you signed up (Beeper calls it a recovery code; Element a Security Key). It unlocks the key backup your other devices keep on the server.",
                ))
                .child(div().font_family("Menlo").child(field(&t, "Recovery code", &self.code, false)))
        } else {
            let name = self.file.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().to_string());
            div()
                .flex()
                .flex_col()
                .gap(px(14.))
                .child(note(
                    &t,
                    "In Beeper or Element: Settings → Encryption → Export room keys. You will be asked to set a passphrase; enter the same one below.",
                ))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(t.text2).child("Key export file"))
                        .child(
                            div()
                                .px(px(9.))
                                .py(px(6.))
                                .rounded(px(8.))
                                .bg(t.field)
                                .border_1()
                                .border_color(t.divider)
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .flex_1()
                                        .truncate()
                                        .text_size(px(13.))
                                        .text_color(if name.is_some() { t.text } else { t.text3 })
                                        .child(name.unwrap_or_else(|| "No file chosen".into())),
                                )
                                .child(button(&t, "key-choose", "Choose…", Kind::Ghost, false, cx.listener(|this, _, _, cx| this.choose_file(cx)))),
                        ),
                )
                .child(field(&t, "Passphrase", &self.passphrase, true))
        };
        card(&t, "keys-card", 460.)
            .h(px(440.))
            .child(
                div()
                    .px(px(18.))
                    .py(px(14.))
                    .border_b_1()
                    .border_color(t.divider)
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .child(div().text_size(px(17.)).font_weight(FontWeight::SEMIBOLD).child("Unlock earlier messages"))
                    .child(div().text_size(px(12.)).text_color(t.text3).child(format!(
                        "Birdsong is a new device on {}, so it has none of your existing room keys.",
                        self.account.address
                    ))),
            )
            .child(
                div()
                    .id("keys-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p(px(18.))
                    .flex()
                    .flex_col()
                    .gap(px(14.))
                    .child(
                        div()
                            .p(px(2.))
                            .rounded(px(8.))
                            .bg(t.muted)
                            .flex()
                            .child(segment("mode-recovery", "Recovery code", KeyMode::Recovery, recovery, cx))
                            .child(segment("mode-file", "Key file", KeyMode::File, !recovery, cx)),
                    )
                    .child(form)
                    .children(self.status.as_ref().map(|s| status_banner(&t, s))),
            )
            .child(
                div()
                    .px(px(18.))
                    .py(px(12.))
                    .border_t_1()
                    .border_color(t.divider)
                    .flex()
                    .items_center()
                    .child(button(&t, "keys-cancel", "Cancel", Kind::Ghost, false, cx.listener(|_, _, _, cx| cx.emit(KeyEvent::Close))))
                    .child(div().flex_1())
                    .child(button(
                        &t,
                        "keys-run",
                        match (self.importing, recovery) {
                            (true, _) => "Working…",
                            (false, true) => "Restore",
                            (false, false) => "Import Keys",
                        },
                        Kind::Primary,
                        !ready,
                        cx.listener(|this, _, _, cx| this.run(cx)),
                    )),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{ImportResult, KeyMode, Path, can_run, import_outcome, recovery_outcome};

    #[test]
    fn run_gate() {
        let p = Path::new("/tmp/keys.txt");
        assert!(!can_run(KeyMode::Recovery, "  ", None, ""));
        assert!(can_run(KeyMode::Recovery, "EsTc 9QNu", None, ""));
        assert!(!can_run(KeyMode::File, "", None, "pw"));
        assert!(!can_run(KeyMode::File, "", Some(p), ""));
        assert!(can_run(KeyMode::File, "", Some(p), "pw"));
    }

    #[test]
    fn outcomes() {
        assert!(recovery_outcome(ImportResult { imported: 0, total: 0 }).is_err());
        assert!(recovery_outcome(ImportResult { imported: 3, total: 5 }).is_ok_and(|s| s.starts_with("Restored 3 of 5")));
        assert!(recovery_outcome(ImportResult { imported: 0, total: 5 }).is_ok_and(|s| s.starts_with("All 5 keys")));
        assert!(import_outcome(ImportResult { imported: 0, total: 0 }).is_err_and(|s| s.starts_with("No keys")));
        assert!(import_outcome(ImportResult { imported: 0, total: 4 }).is_err_and(|s| s.contains("none were new")));
        assert!(import_outcome(ImportResult { imported: 2, total: 4 }).is_ok());
    }
}
