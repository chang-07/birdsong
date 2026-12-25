use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use gpui_kit::{App, Pixels};

use crate::keymap::{ActualSize, ZoomIn, ZoomOut};

pub const STEPS: [f32; 8] = [0.8, 0.9, 1.0, 1.1, 1.2, 1.35, 1.5, 1.7];
const DEFAULTS_KEY: &str = "uiZoom";

static FACTOR: AtomicU32 = AtomicU32::new(0x3F80_0000);
static GENERATION: AtomicU64 = AtomicU64::new(0);

pub fn factor() -> f32 {
    f32::from_bits(FACTOR.load(Ordering::Relaxed))
}

pub fn generation() -> u64 {
    GENERATION.load(Ordering::Relaxed)
}

pub fn px(v: f32) -> Pixels {
    gpui_kit::px(v * factor())
}

pub fn unscale(v: f32) -> f32 {
    v / factor()
}

pub fn next(current: f32, up: bool) -> f32 {
    let found = if up {
        STEPS.iter().copied().find(|s| *s > current + 0.001)
    } else {
        STEPS.iter().rev().copied().find(|s| *s < current - 0.001)
    };
    found.unwrap_or(current)
}

pub fn install(cx: &mut App) {
    let saved = load().filter(|f| f.is_finite() && (0.5..=2.0).contains(f)).unwrap_or(1.0);
    set(saved, false, cx);
    cx.on_action(|_: &ZoomIn, cx| set(next(factor(), true), true, cx));
    cx.on_action(|_: &ZoomOut, cx| set(next(factor(), false), true, cx));
    cx.on_action(|_: &ActualSize, cx| set(1.0, true, cx));
}

/// Sets the zoom from the settings sheet, and saves it.
pub fn choose(f: f32, cx: &mut App) {
    set(f, true, cx);
}

fn set(f: f32, persist: bool, cx: &mut App) {
    FACTOR.store(f.to_bits(), Ordering::Relaxed);
    GENERATION.fetch_add(1, Ordering::Relaxed);
    if cx.has_global::<gpui_kit::component::theme::Theme>() {
        cx.global_mut::<gpui_kit::component::theme::Theme>().font_size = gpui_kit::px(16. * f);
    }
    if persist && std::env::var_os("BIRDSONG_SNAPSHOT_DIR").is_none() {
        save(f);
    }
    cx.refresh_windows();
}

/// The snapshot build renders at the default zoom, whatever this Mac has saved.
#[cfg(target_os = "macos")]
fn load() -> Option<f32> {
    use objc2_foundation::{NSString, NSUserDefaults};
    if cfg!(feature = "snapshot") {
        return None;
    }
    let v = NSUserDefaults::standardUserDefaults().doubleForKey(&NSString::from_str(DEFAULTS_KEY));
    (v > 0.).then_some(v as f32)
}

#[cfg(target_os = "macos")]
fn save(f: f32) {
    use objc2_foundation::{NSString, NSUserDefaults};
    if cfg!(feature = "snapshot") {
        return;
    }
    NSUserDefaults::standardUserDefaults().setDouble_forKey(f as f64, &NSString::from_str(DEFAULTS_KEY));
}

#[cfg(not(target_os = "macos"))]
fn load() -> Option<f32> {
    let _ = DEFAULTS_KEY;
    None
}

#[cfg(not(target_os = "macos"))]
fn save(_: f32) {}

#[cfg(test)]
mod tests {
    use super::next;

    #[test]
    fn steps_match_swift() {
        assert_eq!(next(1.0, true), 1.1);
        assert_eq!(next(1.0, false), 0.9);
        assert_eq!(next(1.7, true), 1.7);
        assert_eq!(next(0.8, false), 0.8);
        assert_eq!(next(1.05, true), 1.1);
    }
}
