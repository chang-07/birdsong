//! A bounded image cache for the main window.
//!
//! GPUI's default keeps every image it ever decodes, in RAM and in the GPU atlas,
//! until the app quits. Over a day of browsing that is every avatar, photo, link
//! preview and full-size viewer image seen. This cache holds decoded images up to a
//! byte budget and, past it, drops the ones drawn longest ago — never one drawn in the
//! current or previous frame, so nothing on screen loses its texture. An evicted image
//! that scrolls back into view is decoded again from its (small, cached) file.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Decoded bytes and entries held across windows, for the bench log.
pub static HELD: AtomicUsize = AtomicUsize::new(0);
pub static COUNT: AtomicUsize = AtomicUsize::new(0);

use gpui_kit::*;

/// Decoded bytes kept before evicting. A 128 px avatar is 64 KB and a chat photo
/// thumbnail 0.5–2.5 MB, so this keeps a few screens' worth.
pub const BUDGET: usize = 48 * 1024 * 1024;

/// Images this big (a full-size photo in the viewer) are dropped as soon as a frame is
/// drawn without them, budget or not: re-decoding one is cheap next to holding it.
const LARGE: usize = 8 * 1024 * 1024;

struct Entry {
    item: ImageCacheItem,
    frame: u64,
    bytes: Option<usize>,
}

pub struct ImageLru {
    this: WeakEntity<ImageLru>,
    items: HashMap<u64, Entry>,
    budget: usize,
    held: usize,
    /// Counts frames in which this cache was used; `armed` means a bump is scheduled.
    frame: u64,
    armed: bool,
    /// When `load` last ran. A gap longer than `FRAME_GAP` also starts a new frame, so
    /// the count still advances when draws happen without the platform's frame
    /// callbacks (a window drawn by hand, as the bench and snapshots do).
    last_load: Option<std::time::Instant>,
    /// Set by the next-frame callback; the first load after it starts the new frame.
    frame_pending: bool,
}

/// Loads within one draw run microseconds apart; draws are at least 8 ms apart.
const FRAME_GAP: std::time::Duration = std::time::Duration::from_millis(16);

pub fn bytes_of(image: &RenderImage) -> usize {
    let frames = image.frame_count().max(1);
    let size = image.size(0);
    (size.width.0.max(0) as usize) * (size.height.0.max(0) as usize) * 4 * frames
}

fn key(resource: &Resource) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    resource.hash(&mut h);
    h.finish()
}

impl ImageLru {
    pub fn new(budget: usize, cx: &mut App) -> Entity<Self> {
        let cache = cx.new(|cx| ImageLru {
            this: cx.weak_entity(),
            items: HashMap::new(),
            budget,
            held: 0,
            frame: 0,
            armed: false,
            last_load: None,
            frame_pending: false,
        });
        cx.observe_release(&cache, |cache, cx| {
            for (_, entry) in cache.items.drain() {
                if let Some(Ok(image)) = entry.item.get() {
                    cx.drop_image(image, None);
                }
            }
            cache.held = 0;
            cache.publish();
        })
        .detach();
        cache
    }

    fn publish(&self) {
        HELD.store(self.held, Ordering::Relaxed);
        COUNT.store(self.items.len(), Ordering::Relaxed);
    }

    fn drop_large(&mut self, window: &mut Window, cx: &mut App) {
        let frame = self.frame;
        let gone: Vec<u64> =
            self.items.iter().filter(|(_, e)| e.bytes.is_some_and(|b| b >= LARGE) && e.frame + 1 < frame).map(|(k, _)| *k).collect();
        for k in gone {
            if let Some(entry) = self.items.remove(&k) {
                if let Some(Ok(image)) = entry.item.get() {
                    cx.drop_image(image, Some(window));
                }
                self.held = self.held.saturating_sub(entry.bytes.unwrap_or(0));
            }
        }
    }

    /// Drop least-recently-drawn images until under 3/4 of the budget, skipping any
    /// drawn in this frame or the one before.
    fn evict(&mut self, window: &mut Window, cx: &mut App) {
        let target = self.budget / 4 * 3;
        let mut old: Vec<(u64, u64, usize)> = self
            .items
            .iter()
            .filter_map(|(k, e)| Some((e.frame, *k, e.bytes?)))
            .filter(|(frame, _, _)| frame + 1 < self.frame)
            .collect();
        old.sort_unstable();
        for (_, k, bytes) in old {
            if self.held <= target {
                break;
            }
            if let Some(entry) = self.items.remove(&k) {
                if let Some(Ok(image)) = entry.item.get() {
                    cx.drop_image(image, Some(window));
                }
                self.held = self.held.saturating_sub(bytes);
            }
        }
        // Failed loads and loads still pending hold nothing worth counting, but don't
        // let their entries pile up either.
        if self.items.len() > 4096 {
            let frame = self.frame;
            self.items.retain(|_, e| e.bytes.is_some() || e.frame + 1 >= frame);
        }
    }
}

impl ImageCache for ImageLru {
    fn load(&mut self, resource: &Resource, window: &mut Window, cx: &mut App) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
        if !self.armed {
            self.armed = true;
            let this = self.this.clone();
            window.on_next_frame(move |window, cx| {
                let _ = this.update(cx, |c, cx| {
                    c.frame_pending = true;
                    c.armed = false;
                    c.drop_large(window, cx);
                    c.publish();
                });
            });
        }
        let now = std::time::Instant::now();
        // One step per frame, whichever signal comes first.
        if std::mem::take(&mut self.frame_pending) || self.last_load.is_some_and(|t| now.duration_since(t) > FRAME_GAP) {
            self.frame += 1;
        }
        self.last_load = Some(now);
        let frame = self.frame;
        let entry = self.items.entry(key(resource)).or_insert_with(|| Entry { item: ImageCacheItem::new(resource, cx), frame, bytes: None });
        entry.frame = frame;
        let result = entry.item.use_image(window);
        if entry.bytes.is_none()
            && let Some(Ok(image)) = &result
        {
            let bytes = bytes_of(image);
            entry.bytes = Some(bytes);
            self.held += bytes;
            if self.held > self.budget {
                self.evict(window, cx);
            }
            self.publish();
        }
        result
    }
}
