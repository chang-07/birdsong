//! macOS display accessibility settings: Reduce Motion and Increase Contrast.
//!
//! Read once at start and again each time macOS posts
//! `NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification`. Reduce Motion goes to
//! GPUI (`cx.set_reduce_motion`), so the framework's spinners and transitions hold
//! still. Increase Contrast picks the stronger text and line tokens
//! ([`crate::theme::Theme::high_contrast`]).

use gpui_kit::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Display {
    pub reduce_motion: bool,
    pub increase_contrast: bool,
}

impl Global for Display {}

/// The settings now in effect. Off until [`install`] runs.
pub fn display(cx: &App) -> Display {
    cx.try_global::<Display>().copied().unwrap_or_default()
}

/// Reads the settings, applies them, and follows changes.
pub fn install(cx: &mut App) {
    apply(read(), cx);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    if !observe(tx) {
        return;
    }
    cx.spawn(async move |cx| {
        while rx.recv().await.is_some() {
            cx.update(|cx| {
                let next = read();
                if next != display(cx) {
                    apply(next, cx);
                    // Contrast changes the theme tokens: build the theme again.
                    let theme = crate::appearance::Appearance::get(cx).theme(cx.window_appearance());
                    crate::appearance::set(theme, cx);
                }
            });
        }
    })
    .detach();
}

fn apply(d: Display, cx: &mut App) {
    cx.set_global(d);
    cx.set_reduce_motion(d.reduce_motion);
}

/// The snapshot and bench builds use fixed output, whatever this Mac is set to.
#[cfg(all(target_os = "macos", not(feature = "snapshot")))]
fn read() -> Display {
    let ws = objc2_app_kit::NSWorkspace::sharedWorkspace();
    Display {
        reduce_motion: crate::moonrise::reduce_motion(),
        increase_contrast: ws.accessibilityDisplayShouldIncreaseContrast(),
    }
}

#[cfg(any(not(target_os = "macos"), feature = "snapshot"))]
fn read() -> Display {
    Display::default()
}

/// Sends on `tx` each time the display accessibility options change. The observer
/// stays for the life of the app.
#[cfg(all(target_os = "macos", not(feature = "snapshot")))]
fn observe(tx: tokio::sync::mpsc::UnboundedSender<()>) -> bool {
    use block2::RcBlock;
    use objc2_app_kit::{NSWorkspace, NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification};
    use objc2_foundation::NSNotification;

    let center = NSWorkspace::sharedWorkspace().notificationCenter();
    let block = RcBlock::new(move |_: std::ptr::NonNull<NSNotification>| {
        let _ = tx.send(());
    });
    // SAFETY: the name is a valid notification name, no object filter is given, and
    // the block only sends on a thread-safe channel.
    let token = unsafe {
        center.addObserverForName_object_queue_usingBlock(
            Some(NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification),
            None,
            None,
            &block,
        )
    };
    std::mem::forget(token);
    true
}

#[cfg(any(not(target_os = "macos"), feature = "snapshot"))]
fn observe(_: tokio::sync::mpsc::UnboundedSender<()>) -> bool {
    false
}
