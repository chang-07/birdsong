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
use crate::theme::{Theme, hex, sender_tint};

/// Avatars are drawn at most 30 pt (60 px on Retina, more when zoomed in), so every
/// picture is shrunk once to a 128 px square and cached on disk. GPUI then decodes a
/// 64 KB bitmap per face instead of the original, which for Beeper and Matrix photos
/// is often 640–800 px (1.6–2.5 MB decoded each, and GPUI keeps what it decodes).
pub const AVATAR_PX: u32 = 128;

#[derive(Clone)]
enum Origin {
    Bytes(Arc<Vec<u8>>),
    File(PathBuf),
}

#[derive(Default)]
struct Cache {
    directory: u64,
    resolved: HashMap<String, Option<PathBuf>>,
    /// For handles resolved from the shared directory's bytes: which bytes, so a
    /// replaced picture is noticed.
    from_bytes: HashMap<String, usize>,
    requested: HashSet<String>,
    /// Thumbnail jobs in flight, and sources that could not be shrunk (keyed by thumb key).
    shrinking: HashSet<String>,
    unshrinkable: HashSet<String>,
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
        let from_bytes = &mut self.from_bytes;
        self.resolved.retain(|handle, _| {
            let now = directory.image(handle).map(|d| Arc::as_ptr(&d) as usize);
            match from_bytes.get(handle) {
                Some(id) => now == Some(*id),
                None => now.is_none(),
            }
        });
        from_bytes.retain(|handle, _| directory.image(handle).is_some());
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

fn lookup(handle: &str) -> Option<PathBuf> {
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

pub fn thumbs_dir() -> PathBuf {
    birdsong_core::paths::avatars().join("thumbs")
}

fn hash_hex(parts: &[&[u8]]) -> String {
    use sha1::Digest;
    let mut h = sha1::Sha1::new();
    for p in parts {
        h.update(p);
    }
    hex::encode(h.finalize())
}

fn thumb_key(origin: &Origin) -> Option<String> {
    let px = AVATAR_PX.to_le_bytes();
    match origin {
        Origin::Bytes(data) => Some(hash_hex(&[data, &px])),
        Origin::File(path) => {
            let meta = std::fs::metadata(path).ok()?;
            let stamp = format!("{}|{}|{:?}", path.display(), meta.len(), meta.modified().ok());
            Some(hash_hex(&[stamp.as_bytes(), &px]))
        }
    }
}

fn existing_thumb(key: &str) -> Option<PathBuf> {
    let dir = thumbs_dir();
    ["png", "jpg"].into_iter().map(|ext| dir.join(format!("{key}.{ext}"))).find(|p| p.is_file())
}

/// The small picture for `origin`: from disk if made before, otherwise `None` while a
/// background job makes it (the face shows initials until then, then redraws).
fn small(handle: &str, origin: Origin, cache: &mut Cache) -> Option<PathBuf> {
    let key = thumb_key(&origin)?;
    if let Some(hit) = existing_thumb(&key) {
        return Some(hit);
    }
    if cache.unshrinkable.contains(&key) {
        // Undecodable here (e.g. HEIC); GPUI may still manage the original file.
        return match origin {
            Origin::File(path) => Some(path),
            Origin::Bytes(_) => None,
        };
    }
    if cache.shrinking.insert(key.clone()) {
        let Some(rt) = crate::media::runtime() else {
            cache.shrinking.remove(&key);
            return match origin {
                Origin::File(path) => Some(path),
                Origin::Bytes(_) => None,
            };
        };
        let handle = handle.to_string();
        rt.spawn_blocking(move || {
            let made = shrink(&origin, &key, &thumbs_dir());
            let mut cache = CACHE.lock();
            cache.shrinking.remove(&key);
            if made.is_none() {
                cache.unshrinkable.insert(key);
            }
            drop(cache);
            FETCHED_HANDLES.lock().push(handle);
            FETCHED.fetch_add(1, Ordering::Relaxed);
            crate::media::request_redraw();
        });
    }
    None
}

/// Decode `origin`, crop it to a centred square of at most `AVATAR_PX`, and write it
/// to `dir/<key>.png` (with alpha) or `.jpg`. Pictures already that small are written
/// as they are.
fn shrink(origin: &Origin, key: &str, dir: &std::path::Path) -> Option<PathBuf> {
    let data: std::borrow::Cow<'_, [u8]> = match origin {
        Origin::Bytes(d) => std::borrow::Cow::Borrowed(d.as_slice()),
        Origin::File(p) => std::borrow::Cow::Owned(std::fs::read(p).ok()?),
    };
    let img = image::load_from_memory(&data).ok()?;
    let side = img.width().min(img.height());
    let small = if side <= AVATAR_PX && img.width() == img.height() {
        img
    } else {
        let s = side.min(AVATAR_PX);
        img.resize_to_fill(s, s, image::imageops::FilterType::Triangle)
    };
    let mut bytes = std::io::Cursor::new(Vec::new());
    let out = if small.color().has_alpha() {
        small.write_to(&mut bytes, image::ImageFormat::Png).ok()?;
        dir.join(format!("{key}.png"))
    } else {
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 90).encode_image(&small.to_rgb8()).ok()?;
        dir.join(format!("{key}.jpg"))
    };
    birdsong_core::storage::ensure_private_dir(dir).ok()?;
    birdsong_core::storage::write_private(&out, bytes.get_ref()).ok()?;
    Some(out)
}

fn resolve(handle: &str, cache: &mut Cache) -> Option<PathBuf> {
    if let Some(data) = AvatarDirectory::shared().image(handle) {
        cache.from_bytes.insert(handle.to_string(), Arc::as_ptr(&data) as usize);
        return small(handle, Origin::Bytes(data), cache);
    }
    if let Some(path) = birdsong_matrix::avatars::cached(handle) {
        return small(handle, Origin::File(path), cache);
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

/// A disc with the initials, tinted with the person's hue: a deep tint with light text in
/// dark mode, a pale tint with dark text in light mode.
fn initials_disc(name: &str, handle: &str, size: f32, dark: bool) -> Div {
    let (bg, fg) = sender_tint(handle, dark);
    div()
        .size_full()
        .rounded_full()
        .bg(bg)
        .flex()
        .items_center()
        .justify_center()
        .text_size(px((size * 0.38).round()))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(fg)
        .child(initials(name))
}

pub fn avatar(t: &Theme, name: &str, handle: &str, size: f32, badge: Option<&SourceInfo>) -> impl IntoElement {
    let dark = t.dark;
    let face = match lookup(handle) {
        Some(pic) => {
            let (fallback_name, fallback_handle) = (name.to_string(), handle.to_string());
            let (loading_name, loading_handle) = (name.to_string(), handle.to_string());
            img(pic)
                .size_full()
                .rounded_full()
                .object_fit(ObjectFit::Cover)
                .with_fallback(move || initials_disc(&fallback_name, &fallback_handle, size, dark).into_any_element())
                .with_loading(move || initials_disc(&loading_name, &loading_handle, size, dark).into_any_element())
                .into_any_element()
        }
        None => initials_disc(name, handle, size, dark).into_any_element(),
    };
    div().size(px(size)).flex_none().relative().child(face).children(badge_dot(t, size, badge))
}

/// The account color as a small dot on the avatar's corner, ringed with the panel color.
fn badge_dot(t: &Theme, size: f32, badge: Option<&SourceInfo>) -> Option<Div> {
    badge.map(|b| {
        let s = (size * 0.27).round().max(8.);
        div()
            .absolute()
            .right(px(-3.))
            .bottom(px(-3.))
            .size(px(s + 4.))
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
    #![allow(clippy::unwrap_used, clippy::indexing_slicing)]
    use super::{AVATAR_PX, AvatarDirectory, Cache, FETCHED_HANDLES, Origin, format_of, shrink};
    use gpui_kit::ImageFormat;
    use std::sync::Arc;

    #[test]
    fn a_fetch_only_forgets_that_handle() {
        let mut cache = Cache { directory: AvatarDirectory::shared().generation(), ..Default::default() };
        cache.resolved.insert("@a:x".into(), None);
        cache.resolved.insert("@b:x".into(), Some("/tmp/b.png".into()));
        FETCHED_HANDLES.lock().push("@a:x".into());
        cache.sync();
        assert!(!cache.resolved.contains_key("@a:x"));
        assert!(cache.resolved.contains_key("@b:x"));
    }

    fn jpeg(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbImage::from_fn(w, h, |x, y| image::Rgb([(x % 251) as u8, (y % 241) as u8, 90]));
        let mut out = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(img).write_to(&mut out, image::ImageFormat::Jpeg).unwrap();
        out.into_inner()
    }

    #[test]
    fn shrinks_big_pictures_to_a_small_square() {
        let dir = tempfile::tempdir().unwrap();
        let out = shrink(&Origin::Bytes(Arc::new(jpeg(800, 600))), "k", dir.path()).unwrap();
        let img = image::open(&out).unwrap();
        assert_eq!((img.width(), img.height()), (AVATAR_PX, AVATAR_PX));
        let src = dir.path().join("big.jpg");
        std::fs::write(&src, jpeg(640, 640)).unwrap();
        let out = shrink(&Origin::File(src), "f", dir.path()).unwrap();
        assert_eq!(image::image_dimensions(&out).unwrap(), (AVATAR_PX, AVATAR_PX));
    }

    #[test]
    fn keeps_small_pictures_small() {
        let dir = tempfile::tempdir().unwrap();
        let out = shrink(&Origin::Bytes(Arc::new(jpeg(96, 96))), "s", dir.path()).unwrap();
        assert_eq!(image::image_dimensions(&out).unwrap(), (96, 96));
        assert!(shrink(&Origin::Bytes(Arc::new(b"\0\0\0\x18ftypheic".to_vec())), "h", dir.path()).is_none());
    }

    #[test]
    fn sniffs_formats() {
        assert_eq!(format_of(&[0xFF, 0xD8, 0xFF, 0xE0]), Some(ImageFormat::Jpeg));
        assert_eq!(format_of(b"\x89PNG\r\n\x1a\nrest"), Some(ImageFormat::Png));
        assert_eq!(format_of(b"RIFF\0\0\0\0WEBPVP8 "), Some(ImageFormat::Webp));
        assert_eq!(format_of(b"\0\0\0\x18ftypheic"), None);
    }
}
