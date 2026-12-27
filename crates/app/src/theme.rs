use gpui_kit::{App, Global, Hsla, WindowAppearance, rgb};

#[derive(Clone, Copy)]
pub struct Theme {
    pub dark: bool,
    pub page: Hsla,
    pub sidebar: Hsla,
    pub field: Hsla,
    pub raised: Hsla,
    pub muted: Hsla,
    pub text: Hsla,
    pub text2: Hsla,
    pub text3: Hsla,
    pub text4: Hsla,
    pub divider: Hsla,
    pub border: Hsla,
    pub hover: Hsla,
    pub selected: Hsla,
    /// Lines and hover fills carry alpha, so they read the same on `sidebar` and `page`.
    /// Sidebar row hover and active fills: neutral, so the active row does not read as content selection.
    pub nav_hover: Hsla,
    pub nav_active: Hsla,
    pub highlight: Hsla,
    pub amber: Hsla,
    pub live: Hsla,
    /// The one accent: unread, focus, your own bubbles and the assistant. Soft fills
    /// and dashed draft borders use it with opacity.
    pub accent: Hsla,
    pub bubble_in: Hsla,
    pub bubble_out: Hsla,
    pub bubble_out_text: Hsla,
    pub primary: Hsla,
    pub primary_fg: Hsla,
    pub destructive: Hsla,
    pub scrim: Hsla,
}

impl Global for Theme {}

fn c(v: u32) -> Hsla {
    rgb(v).into()
}

fn a(v: u32, alpha: f32) -> Hsla {
    let mut h: Hsla = rgb(v).into();
    h.a = alpha;
    h
}

impl Theme {
    pub fn light() -> Self {
        Self {
            dark: false,
            page: c(0xFFFFFF),
            sidebar: c(0xF3F3F5),
            field: c(0xF5F5F7),
            raised: c(0xFFFFFF),
            muted: c(0xEFEFF2),
            text: c(0x17171A),
            text2: c(0x4A4A53),
            text3: c(0x5E5E69),
            text4: c(0x6A6A75),
            divider: a(0x000000, 0.07),
            border: a(0x000000, 0.11),
            hover: a(0x000000, 0.035),
            selected: a(0x000000, 0.06),
            nav_hover: a(0x000000, 0.04),
            nav_active: a(0x000000, 0.07),
            highlight: a(0x000000, 0.05),
            // Dark enough for 4.5:1 on its own 12% tint (warnings).
            amber: c(0xA0570A),
            live: c(0x15803D),
            accent: c(0x0B7499),
            bubble_in: c(0xEFEFF2),
            bubble_out: c(0xD9EFF7),
            bubble_out_text: c(0x0C2A36),
            primary: c(0x17171A),
            primary_fg: c(0xFFFFFF),
            destructive: c(0xC62828),
            scrim: a(0x000000, 0.35),
        }
    }

    pub fn dark() -> Self {
        Self {
            dark: true,
            page: c(0x111114),
            sidebar: c(0x0B0B0D),
            field: c(0x18181C),
            raised: c(0x17171B),
            muted: c(0x1D1D22),
            text: c(0xEDEDF0),
            text2: c(0xB4B4BE),
            text3: c(0x9494A0),
            // 0x888892, not darker: the timestamp on a selected row needs 4.5:1 (WCAG AA).
            text4: c(0x888892),
            divider: a(0xFFFFFF, 0.06),
            border: a(0xFFFFFF, 0.10),
            hover: a(0xFFFFFF, 0.04),
            selected: a(0xFFFFFF, 0.07),
            nav_hover: a(0xFFFFFF, 0.04),
            nav_active: a(0xFFFFFF, 0.08),
            highlight: a(0xFFFFFF, 0.05),
            amber: c(0xF2A94A),
            live: c(0x3ECF8E),
            accent: c(0x55BDE0),
            bubble_in: c(0x1D1D22),
            bubble_out: c(0x123847),
            bubble_out_text: c(0xE9F6FB),
            primary: c(0xEDEDF0),
            primary_fg: c(0x0B0B0D),
            destructive: c(0xF47C7C),
            scrim: a(0x000000, 0.55),
        }
    }

    /// The theme for macOS Increase Contrast: each secondary text level moves one step
    /// up (text3 becomes what text2 was, and so on), and lines are twice as strong.
    pub fn high_contrast(mut self) -> Self {
        let stronger = |mut c: Hsla| {
            c.a = (c.a * 2.).min(1.);
            c
        };
        self.text4 = self.text3;
        self.text3 = self.text2;
        self.text2 = self.text;
        self.divider = stronger(self.divider);
        self.border = stronger(self.border);
        self
    }

    pub fn for_appearance(app: WindowAppearance) -> Self {
        match app {
            WindowAppearance::Dark | WindowAppearance::VibrantDark => Self::dark(),
            _ => Self::light(),
        }
    }

    pub fn get(cx: &App) -> Theme {
        cx.try_global::<Theme>().copied().unwrap_or_else(Theme::light)
    }
}

pub fn hex(s: &str) -> Hsla {
    let v = u32::from_str_radix(s.trim().trim_start_matches('#'), 16).unwrap_or(0x2383E2);
    rgb(v).into()
}

pub fn tint(s: &str, alpha: f32) -> Hsla {
    let mut h = hex(s);
    h.a = alpha;
    h
}

pub fn sender_hue(handle: &str) -> f32 {
    let mut hash: u32 = 2_166_136_261;
    for b in handle.bytes() {
        hash = (hash ^ u32::from(b)).wrapping_mul(16_777_619);
    }
    (hash % 360) as f32 / 360.0
}

/// A person's tint, as their avatar shows it: `(fill, text)`. Deep fill and light text
/// in dark mode, pale fill and dark text in light mode. Sender names use the text color.
pub fn sender_tint(handle: &str, dark: bool) -> (Hsla, Hsla) {
    let h = sender_hue(handle);
    if dark {
        (gpui_kit::hsla(h, 0.32, 0.22, 1.), gpui_kit::hsla(h, 0.6, 0.8, 1.))
    } else {
        (gpui_kit::hsla(h, 0.5, 0.9, 1.), gpui_kit::hsla(h, 0.45, 0.3, 1.))
    }
}

#[cfg(test)]
mod tests {
    use ::core::prelude::v1::test;

    use super::Theme;

    #[test]
    fn high_contrast_moves_text_up_one_step_and_strengthens_lines() {
        for base in [Theme::light(), Theme::dark()] {
            let high = base.high_contrast();
            assert_eq!(high.text, base.text);
            assert_eq!(high.text2, base.text);
            assert_eq!(high.text3, base.text2);
            assert_eq!(high.text4, base.text3);
            assert!(high.border.a > base.border.a && high.border.a <= 1.);
            assert!(high.divider.a > base.divider.a && high.divider.a <= 1.);
            assert_eq!(high.page, base.page);
        }
    }
}
