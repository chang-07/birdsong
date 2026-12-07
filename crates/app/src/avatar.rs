use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};

use birdsong_local::AvatarDirectory;
use gpui_kit::prelude::*;
use gpui_kit::*;

#[allow(unused_imports)]
use crate::zoom::px;
use parking_lot::Mutex;

use crate::sources::{SourceInfo, initials};
use crate::theme::{Theme, hex, sender_color};

#[derive(Clone)]
enum Pic {
    Bytes(Arc<Image>),
    File(PathBuf),
}

#[derive(Default)]
struct Cache {
    directory: u64,
    resolved: HashMap<String, Option<Pic>>,
    bytes: HashMap<String, (usize, Arc<Image>)>,
    requested: HashSet<String>,
    misses_checked: Option<std::time::Instant>,
}

/// A handle with no picture is looked up again after this long, in case one arrived.
const MISS_TTL: std::time::Duration = std::time::Duration::from_secs(5);

impl Cache {
    fn sync(&mut self) {
        // Checked on lookup rather than by a timer, so nothing runs while nothing draws.
        if self.misses_checked.is_none_or(|t| t.elapsed() >= MISS_TTL) {
            self.misses_checked = Some(std::time::Instant::now());
            self.resolved.retain(|_, v| v.is_some());
        }
        let fetched = std::mem::take(&mut *FETCHED_HANDLES.lock());
        for handle in fetched {
            self.resolved.remove(&handle);
        }
        let directory = AvatarDirectory::shared();
        let generation = directory.generation();
        if self.directory == generation {
            return;
        }
        self.directory = generation;
        let bytes = &self.bytes;
        self.resolved.retain(|handle, pic| {
            let now = directory.image(handle).map(|d| Arc::as_ptr(&d) as usize);
            match pic {
                Some(Pic::Bytes(_)) => now.is_some() && bytes.get(handle).map(|(id, _)| *id) == now,
                _ => now.is_none(),
            }
        });
    }
}

static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(|| Mutex::new(Cache::default()));
static FETCHED: AtomicU64 = AtomicU64::new(0);
static FETCHED_HANDLES: LazyLock<Mutex<Vec<String>>> = LazyLock::new(|| Mutex::new(Vec::new()));

pub fn generation() -> u64 {
    AvatarDirectory::shared().generation().wrapping_add(FETCHED.load(Ordering::Relaxed))
}

pub fn format_of(data: &[u8]) -> Option<ImageFormat> {
    let starts = |p: &[u8]| data.starts_with(p);
    if starts(&[0xFF, 0xD8, 0xFF]) {
        Some(ImageFormat::Jpeg)
    } else if starts(b"\x89PNG\r\n\x1a\n") {
        Some(ImageFormat::Png)
    } else if starts(b"GIF87a") || starts(b"GIF89a") {
        Some(ImageFormat::Gif)
    } else if starts(b"RIFF") && data.get(8..12) == Some(b"WEBP") {
        Some(ImageFormat::Webp)
    } else if starts(b"BM") {
        Some(ImageFormat::Bmp)
    } else if starts(b"II*\0") || starts(b"MM\0*") {
        Some(ImageFormat::Tiff)
    } else {
        None
    }
}

fn lookup(handle: &str) -> Option<Pic> {
    if handle.is_empty() {
        return None;
    }
    let mut cache = CACHE.lock();
    cache.sync();
    if let Some(hit) = cache.resolved.get(handle) {
        return hit.clone();
    }
    let pic = resolve(handle, &mut cache);
    cache.resolved.insert(handle.to_string(), pic.clone());
    pic
}

fn resolve(handle: &str, cache: &mut Cache) -> Option<Pic> {
    if let Some(data) = AvatarDirectory::shared().image(handle) {
        let id = Arc::as_ptr(&data) as usize;
        if let Some((seen, img)) = cache.bytes.get(handle)
            && *seen == id
        {
            return Some(Pic::Bytes(img.clone()));
        }
        let format = format_of(&data)?;
        let img = Arc::new(Image::from_bytes(format, data.to_vec()));
        cache.bytes.insert(handle.to_string(), (id, img.clone()));
        return Some(Pic::Bytes(img));
    }
    if let Some(path) = birdsong_matrix::avatars::cached(handle) {
        return Some(Pic::File(path));
    }
    if birdsong_matrix::avatars::source(handle).is_some() && cache.requested.insert(handle.to_string()) {
        request(handle.to_string());
    }
    None
}

fn request(handle: String) {
    let Some(rt) = crate::media::runtime() else { return };
    rt.spawn(async move {
        match birdsong_matrix::avatars::fetch(&handle).await {
            Ok(Some(_)) => {
                FETCHED_HANDLES.lock().push(handle);
                FETCHED.fetch_add(1, Ordering::Relaxed);
                crate::media::request_redraw();
            }
            Ok(None) => {}
            Err(e) => tracing::debug!("avatar for {handle}: {e:#}"),
        }
    });
}

fn initials_disc(name: &str, handle: &str, size: f32) -> Div {
    div()
        .size_full()
        .rounded_full()
        .bg(sender_color(handle))
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(size * 0.4))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(gpui_kit::white())
        .child(initials(name))
}

pub fn avatar(t: &Theme, name: &str, handle: &str, size: f32, badge: Option<&SourceInfo>) -> impl IntoElement {
    let face = match lookup(handle) {
        Some(pic) => {
            let (fallback_name, fallback_handle) = (name.to_string(), handle.to_string());
            let (loading_name, loading_handle) = (name.to_string(), handle.to_string());
            let source: ImageSource = match pic {
                Pic::Bytes(img) => img.into(),
                Pic::File(path) => path.into(),
            };
            img(source)
                .size_full()
                .rounded_full()
                .object_fit(ObjectFit::Cover)
                .with_fallback(move || initials_disc(&fallback_name, &fallback_handle, size).into_any_element())
                .with_loading(move || initials_disc(&loading_name, &loading_handle, size).into_any_element())
                .into_any_element()
        }
        None => initials_disc(name, handle, size).into_any_element(),
    };
    div().size(px(size)).flex_none().relative().child(face).children(badge_dot(t, size, badge))
}

fn badge_dot(t: &Theme, size: f32, badge: Option<&SourceInfo>) -> Option<Div> {
    badge.filter(|b| b.glyph != "@").map(|b| {
        let s = (size * 0.42).max(11.);
        div()
            .absolute()
            .right(px(-2.))
            .bottom(px(-2.))
            .size(px(s))
            .rounded_full()
            .bg(hex(&b.color))
            .border_2()
            .border_color(t.page)
    })
}

pub fn chat_avatar(t: &Theme, title: &str, external_id: &str, faces: &[(String, String)], size: f32, badge: Option<&SourceInfo>) -> AnyElement {
    if faces.is_empty() || lookup(external_id).is_some() {
        return avatar(t, title, external_id, size, badge).into_any_element();
    }
    let mut ranked: Vec<&(String, String)> = faces.iter().collect();
    ranked.sort_by_key(|(handle, _)| lookup(handle).is_none());
    let (Some(first), second) = (ranked.first(), ranked.get(1)) else {
        return avatar(t, title, external_id, size, badge).into_any_element();
    };
    if lookup(&first.0).is_none() {
        return avatar(t, title, external_id, size, badge).into_any_element();
    }
    let Some(second) = second else {
        return avatar(t, &first.1, &first.0, size, badge).into_any_element();
    };
    let small = (size * 0.68).round();
    let ring = (size * 0.06).max(1.5);
    div()
        .size(px(size))
        .flex_none()
        .relative()
        .child(div().absolute().left_0().top_0().child(avatar(t, &first.1, &first.0, small, None)))
        .child(
            div()
                .absolute()
                .right(px(-ring))
                .bottom(px(-ring))
                .p(px(ring))
                .rounded_full()
                .bg(t.page)
                .child(avatar(t, &second.1, &second.0, small, None)),
        )
        .children(badge_dot(t, size, badge))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{AvatarDirectory, Cache, FETCHED_HANDLES, Pic, format_of};
    use gpui_kit::ImageFormat;

    #[test]
    fn a_fetch_only_forgets_that_handle() {
        let mut cache = Cache { directory: AvatarDirectory::shared().generation(), ..Default::default() };
        cache.resolved.insert("@a:x".into(), None);
        cache.resolved.insert("@b:x".into(), Some(Pic::File("/tmp/b.png".into())));
        FETCHED_HANDLES.lock().push("@a:x".into());
        cache.sync();
        assert!(!cache.resolved.contains_key("@a:x"));
        assert!(cache.resolved.contains_key("@b:x"));
    }

    #[test]
    fn sniffs_formats() {
        assert_eq!(format_of(&[0xFF, 0xD8, 0xFF, 0xE0]), Some(ImageFormat::Jpeg));
        assert_eq!(format_of(b"\x89PNG\r\n\x1a\nrest"), Some(ImageFormat::Png));
        assert_eq!(format_of(b"RIFF\0\0\0\0WEBPVP8 "), Some(ImageFormat::Webp));
        assert_eq!(format_of(b"\0\0\0\x18ftypheic"), None);
    }
}
