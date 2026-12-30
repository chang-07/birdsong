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
    pub thumb: PathBuf,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, PartialEq)]
enum State {
    Loading,
    Ready(Media),
    /// The load failed for this reason; it is tried again after `retry_delay`.
    Failed(String),
}

static RUNTIME: OnceLock<tokio::runtime::Handle> = OnceLock::new();
static STATES: LazyLock<Mutex<HashMap<String, State>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
static GENERATION: AtomicU64 = AtomicU64::new(0);
/// Signalled whenever an attachment, link preview or avatar finishes loading, so the
/// redraw loop below sleeps until there is something new to show.
static REDRAW: tokio::sync::Notify = tokio::sync::Notify::const_new();
/// Loads that finish within this window share one redraw.
const REDRAW_COALESCE: Duration = Duration::from_millis(100);
/// Per attachment: how many loads in a row failed, and when the last one did.
static FAILED_AT: LazyLock<Mutex<HashMap<String, (u32, std::time::Instant)>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// How long to wait before the next try after `failures` failed loads in a row. The
/// first tries come fast, because the usual cause (Beeper Desktop still starting)
/// clears in seconds; a file that stays broken is tried every 15 minutes.
fn retry_delay(failures: u32) -> Duration {
    const STEPS: [u64; 5] = [5, 15, 60, 300, 900];
    let ix = usize::try_from(failures.saturating_sub(1)).unwrap_or(usize::MAX).min(STEPS.len() - 1);
    Duration::from_secs(STEPS.get(ix).copied().unwrap_or(900))
}

pub fn generation() -> u64 {
    GENERATION.load(Ordering::Relaxed)
}

pub fn runtime() -> Option<&'static tokio::runtime::Handle> {
    RUNTIME.get()
}

fn bump() {
    GENERATION.fetch_add(1, Ordering::Relaxed);
    request_redraw();
}

/// Ask for the windows to be redrawn because cached media (attachments, link
/// previews, avatars) changed. Cheap and callable from any thread.
pub fn request_redraw() {
    REDRAW.notify_one();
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
    birdsong_local::AvatarDirectory::shared().set_listener(request_redraw);
    // Event-driven: this used to wake every 250 ms for the life of the app, window or
    // not. Now it sleeps until a load finishes, then waits briefly so a burst of loads
    // costs one redraw.
    cx.spawn(async move |cx: &mut AsyncApp| {
        let mut last = (0, 0);
        loop {
            REDRAW.notified().await;
            cx.background_executor().timer(REDRAW_COALESCE).await;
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
    let Some(k) = key(att) else { return State::Failed("no address to load it from".into()) };
    let mut states = STATES.lock();
    if let Some(s) = states.get(&k) {
        let stale = matches!(s, State::Failed(_))
            && FAILED_AT.lock().get(&k).is_none_or(|(n, t)| t.elapsed() >= retry_delay(*n));
        if !stale {
            return s.clone();
        }
        states.remove(&k);
    }
    let Some(rt) = runtime() else { return State::Failed("the app is still starting".into()) };
    states.insert(k.clone(), State::Loading);
    drop(states);
    let att = att.clone();
    rt.spawn(async move {
        let next = match load(&att).await {
            Ok(m) => {
                FAILED_AT.lock().remove(&k);
                State::Ready(m)
            }
            Err(e) => {
                tracing::warn!("attachment {}: {e:#}", att.filename);
                let failures = {
                    let mut failed = FAILED_AT.lock();
                    let n = failed.get(&k).map_or(0, |(n, _)| *n).saturating_add(1);
                    failed.insert(k.clone(), (n, std::time::Instant::now()));
                    n
                };
                // Nothing else may redraw the thread, so wake it when the retry is due:
                // the next draw sees a stale failure and loads again.
                tokio::spawn(async move {
                    tokio::time::sleep(retry_delay(failures)).await;
                    bump();
                });
                State::Failed(reason(&e))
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
    let (width, height, _) = probe(&path).ok_or_else(|| anyhow::anyhow!("unreadable image"))?;
    if width == 0 || height == 0 {
        anyhow::bail!("empty image");
    }
    let (bw, bh) = inline_box();
    let thumb = thumbnail(&path, &thumbs_dir(), bw, bh, false).unwrap_or_else(|| path.clone());
    Ok(Media { original, path, thumb, width, height })
}

fn inline_box() -> (u32, u32) {
    ((INLINE_MAX.0 * 2.) as u32, (INLINE_MAX.1 * 2.) as u32)
}

fn thumbs_dir() -> PathBuf {
    birdsong_matrix::media::cache_dir().join("thumbs")
}

fn probe(path: &Path) -> Option<(u32, u32, image::ImageFormat)> {
    use image::ImageDecoder;
    let reader = image::ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    let format = reader.format()?;
    let mut decoder = reader.into_decoder().ok()?;
    let (w, h) = decoder.dimensions();
    let turned = matches!(
        decoder.orientation().unwrap_or(image::metadata::Orientation::NoTransforms),
        image::metadata::Orientation::Rotate90
            | image::metadata::Orientation::Rotate270
            | image::metadata::Orientation::Rotate90FlipH
            | image::metadata::Orientation::Rotate270FlipH
    );
    Some(if turned { (h, w, format) } else { (w, h, format) })
}

pub fn thumb_size(w: u32, h: u32, max_w: u32, max_h: u32, cover: bool) -> Option<(u32, u32)> {
    let (sw, sh) = (max_w as f64 / w.max(1) as f64, max_h as f64 / h.max(1) as f64);
    let scale = if cover { sw.max(sh) } else { sw.min(sh) };
    (scale < 0.75).then(|| (((w as f64 * scale).round() as u32).max(1), ((h as f64 * scale).round() as u32).max(1)))
}

fn decode_oriented(path: &Path) -> Option<image::DynamicImage> {
    use image::ImageDecoder;
    let mut decoder = image::ImageReader::open(path).ok()?.with_guessed_format().ok()?.into_decoder().ok()?;
    let orientation = decoder.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut img = image::DynamicImage::from_decoder(decoder).ok()?;
    img.apply_orientation(orientation);
    Some(img)
}

pub fn thumbnail(src: &Path, dir: &Path, max_w: u32, max_h: u32, cover: bool) -> Option<PathBuf> {
    let (w, h, format) = probe(src)?;
    if format == image::ImageFormat::Gif {
        return None;
    }
    let (tw, th) = thumb_size(w, h, max_w, max_h, cover)?;
    let meta = std::fs::metadata(src).ok()?;
    let stamp = format!("{}|{}|{:?}|{tw}x{th}", src.display(), meta.len(), meta.modified().ok());
    let key = hex::encode(sha1::Digest::finalize(<sha1::Sha1 as sha1::Digest>::new_with_prefix(stamp.as_bytes())));
    let (jpg, png) = (dir.join(format!("{key}.jpg")), dir.join(format!("{key}.png")));
    if let Some(hit) = [&jpg, &png].into_iter().find(|p| p.is_file()) {
        return Some(hit.clone());
    }
    let small = decode_oriented(src)?.thumbnail_exact(tw, th);
    let mut bytes = std::io::Cursor::new(Vec::new());
    let out = if small.color().has_alpha() {
        small.write_to(&mut bytes, image::ImageFormat::Png).ok()?;
        png
    } else {
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 88).encode_image(&small.to_rgb8()).ok()?;
        jpg
    };
    birdsong_core::storage::ensure_private_dir(dir).ok()?;
    birdsong_core::storage::write_private(&out, bytes.get_ref()).ok()?;
    Some(out)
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
                // Mail images have no address to load from; a chip says so, a frame would look broken.
                if a.is_image() && key(a).is_some() { inline_image(t, id, a).into_any_element() } else { chip(t, id, a, tinted).into_any_element() }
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
                .child(img(m.thumb).size_full().rounded(px(10.)).object_fit(ObjectFit::Cover))
                .on_click(move |_, window, cx| open_viewer(att.clone(), media.clone(), window, cx))
                .into_any_element()
        }
        State::Loading => placeholder(t, id, "Loading image…"),
        State::Failed(why) => {
            let name = if att.filename.is_empty() { "Image unavailable".into() } else { crate::format::display_name(&att.filename) };
            failed_placeholder(t, id, &name, &why)
        }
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

/// Says why an image failed in a fixed, short sentence. Raw errors can hold signed
/// URLs or file paths, which must not show in a chat or a screenshot; they go to the log.
fn reason(e: &anyhow::Error) -> String {
    const KNOWN: [&str; 6] = [
        "Beeper Desktop is not running",
        "Beeper did not answer in time",
        "Beeper refused the token",
        "Beeper no longer has this file",
        "the attachment could not be decrypted",
        "the attachment was empty",
    ];
    let text = e.to_string();
    if let Some(k) = KNOWN.iter().find(|k| text.starts_with(**k)) {
        return if *k == "Beeper refused the token" { text } else { (*k).to_string() };
    }
    if text.contains("is missing") {
        return "The file is no longer on this Mac".into();
    }
    if text.contains("Beeper is not connected") {
        return "Beeper is not connected".into();
    }
    if text.contains("HTTP") {
        return "The server would not send this image".into();
    }
    if text.contains("convert") || text.contains("unreadable") || text.contains("empty image") {
        return "This image format cannot be shown".into();
    }
    "Could not load this image".into()
}

/// Forget every failed image so the next draw loads it again. Called when an account
/// comes up, and when the person clicks a failed image.
pub fn forget_failures() {
    let failed: Vec<String> = FAILED_AT.lock().drain().map(|(k, _)| k).collect();
    if failed.is_empty() {
        return;
    }
    let mut states = STATES.lock();
    for k in failed {
        if matches!(states.get(&k), Some(State::Failed(_))) {
            states.remove(&k);
        }
    }
    drop(states);
    birdsong_matrix::media::clear_failures();
    bump();
}

/// A failed image: its name, and below it why it failed, so the person (and a bug
/// report) can tell "Beeper is closed" from a broken file.
fn failed_placeholder(t: &Theme, id: SharedString, name: &str, why: &str) -> AnyElement {
    div()
        .id(id)
        .w(px(220.))
        .h(px(150.))
        .rounded(px(10.))
        .bg(t.hover)
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(4.))
        .px(px(12.))
        .text_size(px(12.))
        .text_color(t.text3)
        .child(div().max_w_full().truncate().child(name.to_string()))
        .child(div().max_w_full().text_center().text_size(px(11.)).text_color(t.text4).line_clamp(3).child(why.to_string()))
        .child(div().text_size(px(11.)).text_color(t.text4).child("Click to try again"))
        .cursor_pointer()
        .on_click(|_, _, _| forget_failures())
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

/// The name shown for an attachment, with bidi control characters removed.
pub fn attachment_name(att: &Attachment) -> String {
    if att.filename.is_empty() { "Attachment".to_string() } else { crate::format::display_name(&att.filename).into_owned() }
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
        .child(div().min_w_0().truncate().child(attachment_name(att)))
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

pub fn viewer_open(cx: &App) -> bool {
    cx.try_global::<Slot>().is_some_and(|s| s.0.is_some())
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
        if self.attachment.filename.is_empty() { "Image".into() } else { crate::format::display_name(&self.attachment.filename).into_owned() }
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
            .occlude()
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
    #![allow(clippy::unwrap_used)]
    use super::{decode_oriented, fit, probe, reason, retry_delay, shows_body, suggested_filename, thumb_size, thumbnail};
    use std::time::Duration;
    use birdsong_core::Attachment;
    use std::path::{Path, PathBuf};

    #[test]
    fn failure_reasons_never_show_urls_or_paths() {
        let e = anyhow::anyhow!("error sending request for url (https://cdn.example/x?sig=abc)");
        assert_eq!(reason(&e), "Could not load this image");
        let e = anyhow::anyhow!("could not convert /Users/someone/Library/x.heic");
        assert_eq!(reason(&e), "This image format cannot be shown");
        let e = anyhow::anyhow!("Beeper Desktop is not running");
        assert_eq!(reason(&e), "Beeper Desktop is not running");
        let e = anyhow::anyhow!("media download failed (HTTP 500)");
        assert_eq!(reason(&e), "The server would not send this image");
    }

    #[test]
    fn failed_images_retry_fast_then_slow() {
        let secs: Vec<u64> = (1..=7).map(|n| retry_delay(n).as_secs()).collect();
        assert_eq!(secs, [5, 15, 60, 300, 900, 900, 900]);
        assert_eq!(retry_delay(0), Duration::from_secs(5));
        assert_eq!(retry_delay(u32::MAX), Duration::from_secs(900));
    }

    fn photo(dir: &Path, w: u32, h: u32) -> PathBuf {
        let img = image::RgbImage::from_fn(w, h, |x, y| {
            let n = ((x.wrapping_mul(2_654_435_761) ^ y.wrapping_mul(40_503)) >> 13) as u8 & 15;
            image::Rgb([(x * 255 / w) as u8 ^ n, (y * 255 / h) as u8, 128 + n])
        });
        let path = dir.join(format!("photo-{w}x{h}.jpg"));
        img.save(&path).unwrap();
        path
    }

    #[test]
    fn thumbs_only_when_meaningfully_smaller() {
        assert_eq!(thumb_size(4032, 3024, 920, 760, false), Some((920, 690)));
        assert_eq!(thumb_size(800, 600, 920, 760, false), None);
        assert_eq!(thumb_size(4000, 500, 640, 336, true), Some((2688, 336)));
        assert_eq!(thumb_size(4000, 500, 640, 336, false), Some((640, 80)));
    }

    #[test]
    fn writes_a_cached_thumbnail() {
        let dir = tempfile::tempdir().unwrap();
        let src = photo(dir.path(), 2400, 1600);
        let out = thumbnail(&src, &dir.path().join("thumbs"), 920, 760, false).unwrap();
        assert!(out.extension().is_some_and(|e| e == "jpg"));
        assert_eq!(probe(&out).map(|(w, h, _)| (w, h)), Some((920, 613)));
        assert_eq!(thumbnail(&src, &dir.path().join("thumbs"), 920, 760, false), Some(out));
        let small = photo(dir.path(), 600, 400);
        assert_eq!(thumbnail(&small, &dir.path().join("thumbs"), 920, 760, false), None);
    }

    #[test]
    #[ignore]
    fn bench_inline_image_decode() {
        let dir = tempfile::tempdir().unwrap();
        let src = photo(dir.path(), 4032, 3024);
        let t = std::time::Instant::now();
        let full = decode_oriented(&src).unwrap().to_rgba8();
        let full_ms = t.elapsed().as_secs_f64() * 1e3;
        let t = std::time::Instant::now();
        let thumb = thumbnail(&src, &dir.path().join("thumbs"), 920, 760, false).unwrap();
        let make_ms = t.elapsed().as_secs_f64() * 1e3;
        let t = std::time::Instant::now();
        let small = decode_oriented(&thumb).unwrap().to_rgba8();
        let small_ms = t.elapsed().as_secs_f64() * 1e3;
        eprintln!(
            "inline image 4032x3024: full decode {full_ms:.1} ms, {:.1} MB RGBA; thumbnail decode {small_ms:.1} ms, {:.1} MB RGBA; one-off thumbnail write {make_ms:.1} ms",
            full.len() as f64 / 1_048_576.,
            small.len() as f64 / 1_048_576.,
        );
    }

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
