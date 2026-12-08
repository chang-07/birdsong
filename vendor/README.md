# Patched gpui crates

Copies of `gpui-pre-apple` and `gpui-pre-macos` 0.3.12 from crates.io, wired in
through `[patch.crates-io]` in the workspace `Cargo.toml`. They change how
windows are paced and buffered, to cut idle memory and wakeups:

- `gpui-pre-apple/src/display_link.rs`: windows use the `CVDisplayLink` frame
  path instead of `CAMetalDisplayLink`. The Metal link keeps 3-4 full-window
  drawables whatever the layer's `maximumDrawableCount` says.
- `gpui-pre-apple/src/metal_renderer.rs`: the layer keeps 2 drawables, not 3.
- `gpui-pre-macos/src/window.rs`: `CvFrames` drops the window's
  `CVDisplayLink` subscription after a frame in which GPUI neither drew nor
  asked for another, and renews it from GPUI's frame waker. Stock gpui keeps
  that path ticking at the display's refresh rate.

Runtime switches, for comparing on a real screen:
- `GPUI_METAL_DISPLAY_LINK=1`: the stock Metal link again.
- `GPUI_MAX_DRAWABLES=3`: triple buffering again.

To update gpui, copy the new crate versions over these folders and reapply the
three changes (search for "Birdsong:" and `CvFrames`).
