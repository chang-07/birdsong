use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, OnceLock};
use std::time::Duration;

use birdsong_core::Attachment;
use gpui_kit::prelude::*;
use gpui_kit::*;

#[allow(unused_imports)]
use crate::zoom::px;
use parking_lot::Mutex;

use crate::theme::Theme;

actions!(image_viewer, [CloseViewer, ViewerZoomIn, ViewerZoomOut, ViewerActualSize]);

const INLINE_MAX: (f32, f32) = (460., 380.);
const ZOOM_MAX: f32 = 8.;

#[derive(Clone, Debug, PartialEq)]
pub struct Media {
    pub original: PathBuf,
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, PartialEq)]
enum State {
    Loading,
    Ready(Media),
    Failed,
}

static RUNTIME: OnceLock<tokio::runtime::Handle> = OnceLock::new();
static STATES: LazyLock<Mutex<HashMap<String, State>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
static GENERATION: AtomicU64 = AtomicU64::new(0);
static FAILED_AT: LazyLock<Mutex<HashMap<String, std::time::Instant>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
const RETRY_AFTER: std::time::Duration = std::time::Duration::from_secs(60);

pub fn generation() -> u64 {
    GENERATION.load(Ordering::Relaxed)
}

pub fn runtime() -> Option<&'static tokio::runtime::Handle> {
    RUNTIME.get()
}

fn bump() {
    GENERATION.fetch_add(1, Ordering::Relaxed);
}

pub fn install(rt: tokio::runtime::Handle, cx: &mut App) {
    let _ = RUNTIME.set(rt);
    cx.bind_keys([
        KeyBinding::new("escape", CloseViewer, Some("ImageViewer")),
        KeyBinding::new("=", ViewerZoomIn, Some("ImageViewer")),
        KeyBinding::new("+", ViewerZoomIn, Some("ImageViewer")),
        KeyBinding::new("-", ViewerZoomOut, Some("ImageViewer")),
        KeyBinding::new("0", ViewerActualSize, Some("ImageViewer")),
    ]);
    cx.spawn(async move |cx: &mut AsyncApp| {
        let mut last = (0, 0);
        let mut ticks: u64 = 0;
        loop {
            cx.background_executor().timer(Duration::from_millis(250)).await;
            ticks += 1;
            if ticks.is_multiple_of(20) {
                crate::avatar::expire_misses();
            }
            let now = (GENERATION.load(Ordering::Relaxed) ^ crate::embeds::generation().rotate_left(32), crate::avatar::generation());
            if now != last {
                last = now;
                cx.update(|cx| cx.refresh_windows());
            }
        }
    })
    .detach();
}

fn key(att: &Attachment) -> Option<String> {
    att.url.clone().filter(|u| !u.is_empty())
}

fn state(att: &Attachment) -> State {
    let Some(k) = key(att) else { return State::Failed };
    let mut states = STATES.lock();
    if let Some(s) = states.get(&k) {
        let stale = matches!(s, State::Failed) && FAILED_AT.lock().get(&k).is_none_or(|t| t.elapsed() > RETRY_AFTER);
        if !stale {
            return s.clone();
        }
        states.remove(&k);
    }
    let Some(rt) = runtime() else { return State::Failed };
    states.insert(k.clone(), State::Loading);
    drop(states);
    let att = att.clone();
    rt.spawn(async move {
        let next = match load(&att).await {
            Ok(m) => State::Ready(m),
            Err(e) => {
                tracing::debug!("attachment {}: {e:#}", att.filename);
                FAILED_AT.lock().insert(k.clone(), std::time::Instant::now());
                State::Failed
            }
        };
        STATES.lock().insert(k, next);
        bump();
    });
    State::Loading
}

#[cfg(feature = "snapshot")]
pub fn ready(att: &Attachment) -> Option<Media> {
    match state(att) {
        State::Ready(m) => Some(m),
        _ => None,
    }
}

async fn local_file(att: &Attachment) -> anyhow::Result<PathBuf> {
    match birdsong_matrix::media::cached_path(att) {
        Some(p) => Ok(p),
        None => birdsong_matrix::media::fetch(att).await,
    }
}

async fn load(att: &Attachment) -> anyhow::Result<Media> {
    let original = local_file(att).await?;
    tokio::task::spawn_blocking(move || prepare(original)).await?
}

fn decodable(path: &Path) -> bool {
    let mut head = [0u8; 16];
    let Ok(mut f) = std::fs::File::open(path) else { return false };
    let n = std::io::Read::read(&mut f, &mut head).unwrap_or(0);
    head.get(..n).and_then(crate::avatar::format_of).is_some()
}

fn converted_path(original: &Path) -> PathBuf {
    let name = birdsong_matrix::media::cache_key(&original.to_string_lossy(), "image/jpeg", "");
    birdsong_matrix::media::cache_dir().join("converted").join(name)
}

fn prepare(original: PathBuf) -> anyhow::Result<Media> {
    let path = if decodable(&original) {
        original.clone()
    } else {
        let out = converted_path(&original);
        if !out.is_file() {
            if let Some(dir) = out.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let status = std::process::Command::new("/usr/bin/sips")
                .args(["-s", "format", "jpeg"])
                .arg(&original)
                .arg("--out")
                .arg(&out)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()?;
            if !status.success() || !out.is_file() {
                anyhow::bail!("could not convert {}", original.display());
            }
        }
        out
    };
    let (width, height) = image::ImageReader::open(&path)?.with_guessed_format()?.into_dimensions()?;
    if width == 0 || height == 0 {
        anyhow::bail!("empty image");
    }
    Ok(Media { original, path, width, height })
}

pub fn fit(w: u32, h: u32, max_w: f32, max_h: f32) -> (f32, f32) {
    let (w, h) = (w.max(1) as f32, h.max(1) as f32);
    let scale = (max_w / w).min(max_h / h);
    ((w * scale).max(1.).round(), (h * scale).max(1.).round())
}

pub fn shows_body(text: &str, attachments: &[Attachment]) -> bool {
    !text.is_empty() && !attachments.iter().any(|a| a.filename == text)
}

pub fn attachments(t: &Theme, owner: &str, list: &[Attachment], tinted: bool) -> Option<AnyElement> {
    if list.is_empty() {
        return None;
    }
    Some(
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .children(list.iter().enumerate().map(|(i, a)| {
                let id = SharedString::from(format!("att-{owner}-{i}"));
                if a.is_image() { inline_image(t, id, a).into_any_element() } else { chip(t, id, a, tinted).into_any_element() }
            }))
            .into_any_element(),
    )
}

fn inline_image(t: &Theme, id: SharedString, att: &Attachment) -> AnyElement {
    match state(att) {
        State::Ready(m) => {
            let (w, h) = fit(m.width, m.height, INLINE_MAX.0, INLINE_MAX.1);
            let (att, media) = (att.clone(), m.clone());
            div()
                .id(id)
                .w(px(w))
                .h(px(h))
                .rounded(px(10.))
                .overflow_hidden()
                .border_1()
                .border_color(t.divider)
                .cursor_pointer()
                .child(img(m.path).size_full().rounded(px(10.)).object_fit(ObjectFit::Cover))
                .on_click(move |_, window, cx| open_viewer(att.clone(), media.clone(), window, cx))
                .into_any_element()
        }
        State::Loading => placeholder(t, id, "Loading image…"),
        State::Failed => placeholder(t, id, if att.filename.is_empty() { "Image unavailable" } else { att.filename.as_str() }),
    }
}

fn placeholder(t: &Theme, id: SharedString, label: &str) -> AnyElement {
    div()
        .id(id)
        .w(px(220.))
        .h(px(150.))
        .rounded(px(10.))
        .bg(t.hover)
        .flex()
        .items_center()
        .justify_center()
        .px(px(10.))
        .text_size(px(12.))
        .text_color(t.text3)
        .child(div().truncate().child(label.to_string()))
        .into_any_element()
}

fn human_size(bytes: i64) -> String {
    match bytes {
        b if b <= 0 => String::new(),
        b if b < 1024 => format!("{b} B"),
        b if b < 1024 * 1024 => format!("{:.0} KB", b as f64 / 1024.),
        b => format!("{:.1} MB", b as f64 / (1024. * 1024.)),
    }
}

fn chip(t: &Theme, id: SharedString, att: &Attachment, tinted: bool) -> impl IntoElement {
    let size = human_size(att.size);
    let target = att.clone();
    div()
        .id(id)
        .max_w(px(360.))
        .px(px(8.))
        .py(px(4.))
        .flex()
        .items_center()
        .gap(px(6.))
        .rounded(px(5.))
        .bg(if tinted { gpui_kit::white().opacity(0.18) } else { t.hover })
        .text_size(px(12.))
        .text_color(if tinted { gpui_kit::white().opacity(0.9) } else { t.text2 })
        .when(key(att).is_some(), |d| d.cursor_pointer().hover(|s| s.bg(t.selected)))
        .child("📎")
        .child(div().min_w_0().truncate().child(if att.filename.is_empty() { "Attachment".to_string() } else { att.filename.clone() }))
        .when(!size.is_empty(), |d| d.child(div().flex_none().text_color(t.text4).child(size)))
        .on_click(move |_, _, cx| open_attachment(target.clone(), cx))
}

pub fn open_attachment(att: Attachment, cx: &mut App) {
    if key(&att).is_none() {
        return;
    }
    let Some(rt) = runtime() else { return };
    let task = rt.spawn(async move { local_file(&att).await });
    cx.spawn(async move |cx: &mut AsyncApp| {
        match task.await {
            Ok(Ok(path)) => {
                cx.update(|cx| cx.open_with_system(&path));
            }
            Ok(Err(e)) => tracing::warn!("couldn't open attachment: {e:#}"),
            Err(e) => tracing::warn!("couldn't open attachment: {e}"),
        }
    })
    .detach();
}

pub fn suggested_filename(filename: &str, cached: &Path) -> String {
    let ext = cached.extension().and_then(|e| e.to_str()).filter(|e| !e.is_empty()).unwrap_or("png");
    let base = if filename.is_empty() { "image" } else { filename };
    let p = Path::new(base);
    if p.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case(ext)) {
        return base.to_string();
    }
    let stem = p.file_stem().and_then(|s| s.to_str()).filter(|s| !s.is_empty()).unwrap_or("image");
    format!("{stem}.{ext}")
}

#[derive(Default)]
struct Slot(Option<Entity<ImageViewer>>);

impl Global for Slot {}

pub struct ImageViewer {
    attachment: Attachment,
    media: Media,
    zoom: f32,
    focus: FocusHandle,
    scroll: ScrollHandle,
}

pub fn open_viewer(attachment: Attachment, media: Media, window: &mut Window, cx: &mut App) {
    let viewer = cx.new(|cx| ImageViewer { attachment, media, zoom: 1., focus: cx.focus_handle(), scroll: ScrollHandle::new() });
    let focus = viewer.read(cx).focus.clone();
    cx.set_global(Slot(Some(viewer)));
    window.focus(&focus, cx);
    window.refresh();
}

pub fn close_viewer(cx: &mut App) {
    cx.set_global(Slot(None));
    cx.refresh_windows();
}

pub fn viewer_overlay(cx: &App) -> Option<AnyElement> {
    cx.try_global::<Slot>()?.0.clone().map(|v| v.into_any_element())
}

impl ImageViewer {
    fn set_zoom(&mut self, zoom: f32, cx: &mut Context<Self>) {
        self.zoom = zoom.clamp(1., ZOOM_MAX);
        cx.notify();
    }

    fn display_name(&self) -> String {
        if self.attachment.filename.is_empty() { "Image".into() } else { self.attachment.filename.clone() }
    }

    fn copy(&self, cx: &mut App) {
        let Ok(bytes) = std::fs::read(&self.media.path) else { return };
        if let Some(format) = crate::avatar::format_of(&bytes) {
            cx.write_to_clipboard(ClipboardItem::new_image(&Image::from_bytes(format, bytes)));
        }
    }

    fn save(&self, cx: &mut App) {
        let source = self.media.original.clone();
        let name = suggested_filename(&self.attachment.filename, &source);
        let dir = dirs::download_dir().or_else(dirs::home_dir).unwrap_or_else(|| PathBuf::from("/"));
        let picked = cx.prompt_for_new_path(&dir, Some(&name));
        cx.spawn(async move |_: &mut AsyncApp| {
            if let Ok(Ok(Some(dest))) = picked.await
                && dest != source
            {
                let _ = std::fs::remove_file(&dest);
                if let Err(e) = std::fs::copy(&source, &dest) {
                    tracing::warn!("couldn't save image: {e}");
                }
            }
        })
        .detach();
    }
}

fn tool(id: &'static str, label: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(26.))
        .px(px(9.))
        .flex()
        .items_center()
        .rounded(px(6.))
        .bg(gpui_kit::white().opacity(0.12))
        .hover(|s| s.bg(gpui_kit::white().opacity(0.2)))
        .text_size(px(12.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(gpui_kit::white())
        .cursor_pointer()
        .child(label)
}

impl Render for ImageViewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let vp = window.viewport_size();
        let (vw, vh) = (crate::zoom::unscale(vp.width.to_f64() as f32), crate::zoom::unscale(vp.height.to_f64() as f32) - 44.);
        let (fw, fh) = fit(self.media.width, self.media.height, (vw - 48.).max(80.), (vh - 32.).max(80.));
        let (w, h) = (fw * self.zoom, fh * self.zoom);
        let zoomed = self.zoom > 1.001;
        div()
            .id("image-viewer")
            .key_context("ImageViewer")
            .track_focus(&self.focus)
            .on_action(cx.listener(|_, _: &CloseViewer, _, cx| close_viewer(cx)))
            .on_action(cx.listener(|this, _: &ViewerZoomIn, _, cx| this.set_zoom(this.zoom * 1.25, cx)))
            .on_action(cx.listener(|this, _: &ViewerZoomOut, _, cx| this.set_zoom(this.zoom / 1.25, cx)))
            .on_action(cx.listener(|this, _: &ViewerActualSize, _, cx| this.set_zoom(1., cx)))
            .absolute()
            .inset_0()
            .bg(gpui_kit::black().opacity(0.85))
            .flex()
            .flex_col()
            .on_click(|_, _, cx| close_viewer(cx))
            .child(
                div()
                    .id("viewer-toolbar")
                    .h(px(44.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .px(px(12.))
                    .pl(px(84.))
                    .bg(gpui_kit::black().opacity(0.35))
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(14.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(gpui_kit::white().opacity(0.9))
                            .child(self.display_name()),
                    )
                    .child(tool("viewer-copy", "Copy").on_click(cx.listener(|this, _, _, cx| this.copy(cx))))
                    .child(tool("viewer-open", "Open").on_click(cx.listener(|this, _, _, cx| {
                        let p = this.media.original.clone();
                        cx.open_with_system(&p);
                    })))
                    .child(tool("viewer-save", "Save").on_click(cx.listener(|this, _, _, cx| this.save(cx))))
                    .child(tool("viewer-reveal", "Reveal").on_click(cx.listener(|this, _, _, cx| {
                        let p = this.media.original.clone();
                        cx.reveal_path(&p);
                    })))
                    .child(tool("viewer-close", "Close").on_click(|_, _, cx| close_viewer(cx))),
            )
            .child(
                div()
                    .id("viewer-stage")
                    .flex_1()
                    .min_h_0()
                    .when(zoomed, |d| d.overflow_scroll())
                    .track_scroll(&self.scroll)
                    .child(
                        div()
                            .min_w_full()
                            .min_h_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                div()
                                    .id("viewer-image")
                                    .flex_none()
                                    .w(px(w))
                                    .h(px(h))
                                    .on_click(cx.listener(|this, ev: &ClickEvent, _, cx| {
                                        cx.stop_propagation();
                                        if ev.click_count() >= 2 {
                                            let next = if this.zoom > 1.001 { 1. } else { 2.5 };
                                            this.set_zoom(next, cx);
                                        }
                                    }))
                                    .child(img(self.media.path.clone()).size_full().object_fit(ObjectFit::Contain)),
                            ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{fit, shows_body, suggested_filename};
    use birdsong_core::Attachment;
    use std::path::Path;

    #[test]
    fn fits_inside_box() {
        assert_eq!(fit(920, 760, 460., 380.), (460., 380.));
        assert_eq!(fit(1000, 200, 460., 380.), (460., 92.));
        assert_eq!(fit(100, 400, 460., 380.), (95., 380.));
    }

    #[test]
    fn filenames_get_real_extensions() {
        assert_eq!(suggested_filename("photo", Path::new("/c/ab.jpg")), "photo.jpg");
        assert_eq!(suggested_filename("IMG_1.JPG", Path::new("/c/ab.jpg")), "IMG_1.JPG");
        assert_eq!(suggested_filename("", Path::new("/c/ab")), "image.png");
        assert_eq!(suggested_filename("scan.heic", Path::new("/c/ab.heic")), "scan.heic");
    }

    #[test]
    fn hides_body_that_is_just_the_filename() {
        let a = Attachment { filename: "pic.jpg".into(), mime_type: "image/jpeg".into(), ..Default::default() };
        assert!(!shows_body("pic.jpg", std::slice::from_ref(&a)));
        assert!(shows_body("look", &[a]));
        assert!(!shows_body("", &[]));
    }
}
