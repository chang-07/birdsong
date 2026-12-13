use gpui_kit::{App, Global, Hsla, WindowAppearance, rgb, rgba};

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
    /// Sidebar row hover and active fills: neutral, so the active row does not read as content selection.
    pub nav_hover: Hsla,
    pub nav_active: Hsla,
    pub highlight: Hsla,
    pub amber: Hsla,
    pub live: Hsla,
    pub ai: Hsla,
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
            sidebar: c(0xF7F7F7),
            field: c(0xF4F4F4),
            raised: c(0xFFFFFF),
            muted: c(0xF0F0F0),
            text: c(0x0A0A0A),
            text2: c(0x5C5C5C),
            text3: c(0x707070),
            text4: c(0xB0B0B0),
            divider: c(0xEBEBEB),
            border: c(0xDEDEDE),
            hover: c(0xF5F5F5),
            selected: c(0xEDEDED),
            nav_hover: c(0xEEEEEF),
            nav_active: c(0xE6E6E8),
            highlight: a(0x000000, 0.05),
            amber: c(0xB7791F),
            live: c(0x16A34A),
            ai: c(0x6D5BD0),
            bubble_in: c(0xF0F0F0),
            bubble_out: c(0x0A0A0A),
            bubble_out_text: c(0xFFFFFF),
            primary: c(0x0A0A0A),
            primary_fg: c(0xFFFFFF),
            destructive: c(0xDC2626),
            scrim: rgba(0x00000059).into(),
        }
    }

    pub fn dark() -> Self {
        Self {
            dark: true,
            page: c(0x000000),
            sidebar: c(0x0A0A0A),
            field: c(0x141414),
            raised: c(0x0B0B0B),
            muted: c(0x1A1A1A),
            text: c(0xECECEC),
            text2: c(0xA3A3A3),
            text3: c(0x7A7A7A),
            text4: c(0x4D4D4D),
            divider: c(0x1C1C1C),
            border: c(0x262626),
            hover: c(0x111111),
            selected: c(0x1A1A1A),
            nav_hover: c(0x161617),
            nav_active: c(0x222324),
            highlight: a(0xFFFFFF, 0.055),
            amber: c(0xF5B544),
            live: c(0x34D399),
            ai: c(0xBBA8FF),
            bubble_in: c(0x1A1A1A),
            bubble_out: c(0xF5F5F5),
            bubble_out_text: c(0x0A0A0A),
            primary: c(0xF5F5F5),
            primary_fg: c(0x000000),
            destructive: c(0xF87171),
            scrim: rgba(0x0000008C).into(),
        }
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

pub fn sender_color(handle: &str) -> Hsla {
    let (h, s, v) = (sender_hue(handle), 0.48_f32, 0.86_f32);
    let l = v * (1.0 - s / 2.0);
    let sl = if l == 0.0 || l == 1.0 { 0.0 } else { (v - l) / l.min(1.0 - l) };
    gpui_kit::hsla(h, sl, l, 1.0)
}
