//! The user's appearance choice: light, dark or the system's setting, which dark and
//! which light theme to use, and an accent color. Saved in `NSUserDefaults` as one
//! short string, for example `system;graphite;paper;blue`.

use gpui_kit::{App, Global, Hsla, Window, WindowAppearance, rgb};

use crate::theme::Theme;

pub const DEFAULTS_KEY: &str = "appearance.theme";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Mode {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum DarkTheme {
    #[default]
    Black,
    Graphite,
    Slate,
    Dusk,
    Forest,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum LightTheme {
    #[default]
    White,
    Paper,
    Mist,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Accent {
    /// The app's own cyan.
    #[default]
    Sky,
    Mono,
    Blue,
    Teal,
    Green,
    Orange,
    Pink,
}

/// The picture behind the home screen. Chats and assistant replies show a
/// quiet version of the same picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Backdrop {
    #[default]
    Moonlight,
    Aurora,
    Quiet,
    Off,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Appearance {
    pub mode: Mode,
    pub dark: DarkTheme,
    pub light: LightTheme,
    pub accent: Accent,
    pub backdrop: Backdrop,
}

impl Global for Appearance {}

impl Mode {
    pub const ALL: [Mode; 3] = [Mode::System, Mode::Light, Mode::Dark];

    pub fn label(self) -> &'static str {
        match self {
            Mode::System => "System",
            Mode::Light => "Light",
            Mode::Dark => "Dark",
        }
    }

    fn raw(self) -> &'static str {
        match self {
            Mode::System => "system",
            Mode::Light => "light",
            Mode::Dark => "dark",
        }
    }
}

impl DarkTheme {
    pub const ALL: [DarkTheme; 5] = [DarkTheme::Black, DarkTheme::Graphite, DarkTheme::Slate, DarkTheme::Dusk, DarkTheme::Forest];

    pub fn label(self) -> &'static str {
        match self {
            DarkTheme::Black => "Black",
            DarkTheme::Graphite => "Graphite",
            DarkTheme::Slate => "Slate",
            DarkTheme::Dusk => "Dusk",
            DarkTheme::Forest => "Forest",
        }
    }

    fn raw(self) -> &'static str {
        match self {
            DarkTheme::Black => "black",
            DarkTheme::Graphite => "graphite",
            DarkTheme::Slate => "slate",
            DarkTheme::Dusk => "dusk",
            DarkTheme::Forest => "forest",
        }
    }
}

impl LightTheme {
    pub const ALL: [LightTheme; 3] = [LightTheme::White, LightTheme::Paper, LightTheme::Mist];

    pub fn label(self) -> &'static str {
        match self {
            LightTheme::White => "White",
            LightTheme::Paper => "Paper",
            LightTheme::Mist => "Mist",
        }
    }

    fn raw(self) -> &'static str {
        match self {
            LightTheme::White => "white",
            LightTheme::Paper => "paper",
            LightTheme::Mist => "mist",
        }
    }
}

impl Backdrop {
    pub const ALL: [Backdrop; 4] = [Backdrop::Moonlight, Backdrop::Aurora, Backdrop::Quiet, Backdrop::Off];

    pub fn label(self) -> &'static str {
        match self {
            Backdrop::Moonlight => "Moonlight",
            Backdrop::Aurora => "Aurora",
            Backdrop::Quiet => "Quiet",
            Backdrop::Off => "None",
        }
    }

    fn raw(self) -> &'static str {
        match self {
            Backdrop::Moonlight => "moonlight",
            Backdrop::Aurora => "aurora",
            Backdrop::Quiet => "quiet",
            Backdrop::Off => "off",
        }
    }
}

impl Accent {
    pub const ALL: [Accent; 7] = [Accent::Sky, Accent::Blue, Accent::Teal, Accent::Green, Accent::Orange, Accent::Pink, Accent::Mono];

    pub fn label(self) -> &'static str {
        match self {
            Accent::Sky => "Sky",
            Accent::Mono => "Mono",
            Accent::Blue => "Blue",
            Accent::Teal => "Teal",
            Accent::Green => "Green",
            Accent::Orange => "Orange",
            Accent::Pink => "Pink",
        }
    }

    fn raw(self) -> &'static str {
        match self {
            Accent::Sky => "sky",
            Accent::Mono => "mono",
            Accent::Blue => "blue",
            Accent::Teal => "teal",
            Accent::Green => "green",
            Accent::Orange => "orange",
            Accent::Pink => "pink",
        }
    }

    /// The accent's color on a dark or a light theme. The light colors are links on
    /// Paper and Mist too, so each keeps 4.5:1 there (WCAG AA). `None` for Mono, which uses the
    /// theme's own text color.
    pub fn color(self, dark: bool) -> Option<Hsla> {
        let v = match (self, dark) {
            (Accent::Mono, _) => return None,
            (Accent::Sky, true) => 0x55BDE0,
            (Accent::Sky, false) => 0x0B7499,
            (Accent::Blue, true) => 0x3B8EFF,
            (Accent::Blue, false) => 0x0A6BEE,
            (Accent::Teal, true) => 0x2DC2B4,
            (Accent::Teal, false) => 0x0D8073,
            (Accent::Green, true) => 0x3CCB7F,
            (Accent::Green, false) => 0x11833C,
            (Accent::Orange, true) => 0xFF8A3D,
            (Accent::Orange, false) => 0xC34B0A,
            (Accent::Pink, true) => 0xF0679A,
            (Accent::Pink, false) => 0xD03269,
        };
        Some(rgb(v).into())
    }
}

impl Appearance {
    pub fn encode(self) -> String {
        format!("{};{};{};{};{}", self.mode.raw(), self.dark.raw(), self.light.raw(), self.accent.raw(), self.backdrop.raw())
    }

    /// Reads a saved choice. Parts it does not know keep their defaults.
    pub fn decode(s: &str) -> Self {
        let mut a = Appearance::default();
        let mut parts = s.split(';').map(str::trim);
        if let Some(m) = parts.next().and_then(|p| Mode::ALL.into_iter().find(|v| v.raw() == p)) {
            a.mode = m;
        }
        if let Some(d) = parts.next().and_then(|p| DarkTheme::ALL.into_iter().find(|v| v.raw() == p)) {
            a.dark = d;
        }
        if let Some(l) = parts.next().and_then(|p| LightTheme::ALL.into_iter().find(|v| v.raw() == p)) {
            a.light = l;
        }
        if let Some(c) = parts.next().and_then(|p| Accent::ALL.into_iter().find(|v| v.raw() == p)) {
            a.accent = c;
        }
        if let Some(b) = parts.next().and_then(|p| Backdrop::ALL.into_iter().find(|v| v.raw() == p)) {
            a.backdrop = b;
        }
        a
    }

    pub fn is_dark(self, system: WindowAppearance) -> bool {
        match self.mode {
            Mode::Dark => true,
            Mode::Light => false,
            Mode::System => matches!(system, WindowAppearance::Dark | WindowAppearance::VibrantDark),
        }
    }

    pub fn theme(self, system: WindowAppearance) -> Theme {
        let base = if self.is_dark(system) { dark(self.dark) } else { light(self.light) };
        with_accent(base, self.accent)
    }

    pub fn get(cx: &App) -> Self {
        cx.try_global::<Appearance>().copied().unwrap_or_default()
    }
}

fn c(v: u32) -> Hsla {
    rgb(v).into()
}

/// The surfaces and text of one theme; the rest of [`Theme`] follows from these.
struct Surfaces {
    page: u32,
    sidebar: u32,
    field: u32,
    raised: u32,
    muted: u32,
    text: u32,
    text2: u32,
    text3: u32,
    text4: u32,
    divider: u32,
    border: u32,
    hover: u32,
    selected: u32,
    bubble_in: u32,
}

fn build(s: &Surfaces, dark: bool) -> Theme {
    let base = if dark { Theme::dark() } else { Theme::light() };
    Theme {
        page: c(s.page),
        sidebar: c(s.sidebar),
        field: c(s.field),
        raised: c(s.raised),
        muted: c(s.muted),
        text: c(s.text),
        text2: c(s.text2),
        text3: c(s.text3),
        text4: c(s.text4),
        divider: c(s.divider),
        border: c(s.border),
        hover: c(s.hover),
        selected: c(s.selected),
        bubble_in: c(s.bubble_in),
        ..base
    }
}

pub fn dark(which: DarkTheme) -> Theme {
    let s = match which {
        DarkTheme::Black => return Theme::dark(),
        DarkTheme::Graphite => Surfaces {
            page: 0x1C1C1E,
            sidebar: 0x18181A,
            field: 0x2A2A2D,
            raised: 0x232326,
            muted: 0x2C2C2F,
            text: 0xECECEE,
            text2: 0xA8A8AD,
            text3: 0xA0A0A5,
            text4: 0x98989B,
            divider: 0x2B2B2E,
            border: 0x38383C,
            hover: 0x252528,
            selected: 0x303034,
            bubble_in: 0x2C2C2F,
        },
        DarkTheme::Slate => Surfaces {
            page: 0x0F141B,
            sidebar: 0x0C1016,
            field: 0x18202B,
            raised: 0x131922,
            muted: 0x1C2430,
            text: 0xE6EBF2,
            text2: 0x9DA8B7,
            text3: 0x8492A4,
            text4: 0x85909F,
            divider: 0x1C2430,
            border: 0x283343,
            hover: 0x151C26,
            selected: 0x1F2937,
            bubble_in: 0x1C2533,
        },
        DarkTheme::Dusk => Surfaces {
            page: 0x17120F,
            sidebar: 0x120E0C,
            field: 0x241D18,
            raised: 0x1C1613,
            muted: 0x2A221C,
            text: 0xF0E8E0,
            text2: 0xB3A69A,
            text3: 0x9B8E82,
            text4: 0x978D83,
            divider: 0x2A221C,
            border: 0x3A3029,
            hover: 0x201914,
            selected: 0x2F261F,
            bubble_in: 0x2B231D,
        },
        DarkTheme::Forest => Surfaces {
            page: 0x0E1411,
            sidebar: 0x0B100D,
            field: 0x18221C,
            raised: 0x121A15,
            muted: 0x1C2820,
            text: 0xE4EEE7,
            text2: 0x9CB0A3,
            text3: 0x8AA093,
            text4: 0x829489,
            divider: 0x1C2820,
            border: 0x283830,
            hover: 0x141D17,
            selected: 0x1F2C24,
            bubble_in: 0x1C2820,
        },
    };
    build(&s, true)
}

pub fn light(which: LightTheme) -> Theme {
    let s = match which {
        LightTheme::White => return Theme::light(),
        LightTheme::Paper => Surfaces {
            page: 0xFBF8F3,
            sidebar: 0xF3EEE6,
            field: 0xEFE9E0,
            raised: 0xFFFDF9,
            muted: 0xECE5DA,
            text: 0x1F1A15,
            text2: 0x5E554B,
            text3: 0x696055,
            text4: 0x6C635A,
            divider: 0xE8E0D4,
            border: 0xDDD3C5,
            hover: 0xF2ECE3,
            selected: 0xEAE2D6,
            bubble_in: 0xEFE8DD,
        },
        LightTheme::Mist => Surfaces {
            page: 0xF6F8FB,
            sidebar: 0xEDF1F6,
            field: 0xE9EEF4,
            raised: 0xFFFFFF,
            muted: 0xE4EAF1,
            text: 0x0F172A,
            text2: 0x4B5565,
            text3: 0x576174,
            text4: 0x606879,
            divider: 0xE1E7EF,
            border: 0xD3DCE7,
            hover: 0xEDF2F7,
            selected: 0xE2E9F2,
            bubble_in: 0xE6ECF3,
        },
    };
    build(&s, false)
}

fn mix(a: Hsla, b: Hsla, t: f32) -> Hsla {
    let (a, b) = (a.to_rgb(), b.to_rgb());
    gpui_kit::Rgba { r: a.r + (b.r - a.r) * t, g: a.g + (b.g - a.g) * t, b: a.b + (b.b - a.b) * t, a: 1. }.into()
}

/// Sets the one accent (unread, focus, the assistant) and your own bubbles, a soft
/// fill of the accent. Buttons stay neutral. Mono uses the theme's text color and
/// grey bubbles.
pub fn with_accent(mut t: Theme, accent: Accent) -> Theme {
    // Black and White with Sky are the app's own tuned palettes: keep them exact.
    let stock = (t.dark && t.page == Theme::dark().page) || (!t.dark && t.page == Theme::light().page);
    if accent == Accent::Sky && stock {
        return t;
    }
    t.primary = t.text;
    t.primary_fg = if t.dark { t.sidebar } else { gpui_kit::rgb(0xFFFFFF).into() };
    match accent.color(t.dark) {
        None => {
            t.accent = t.text;
            t.bubble_out = mix(t.page, t.text, if t.dark { 0.16 } else { 0.20 });
            t.bubble_out_text = t.text;
        }
        Some(color) => {
            t.accent = color;
            if t.dark {
                t.bubble_out = mix(t.page, color, 0.24);
                t.bubble_out_text = mix(gpui_kit::rgb(0xFFFFFF).into(), color, 0.08);
            } else {
                t.bubble_out = mix(t.page, color, 0.16);
                t.bubble_out_text = mix(gpui_kit::rgb(0x111111).into(), color, 0.35);
            }
        }
    }
    t
}

/// Makes the gpui-component widgets (inputs, popovers, scrollbars) match the theme.
fn sync_kit(theme: &Theme, cx: &mut App) {
    use gpui_kit::component::theme::{Theme as Kit, ThemeMode};
    Kit::change(if theme.dark { ThemeMode::Dark } else { ThemeMode::Light }, None, cx);
    // `update` (not `global_mut` + `sync_base`) also moves the tokens that
    // tooltips, switches and notifications read.
    Kit::update(cx, |k| {
    k.background = theme.page;
    k.foreground = theme.text;
    k.border = theme.border;
    k.input = theme.border;
    k.popover = theme.raised;
    k.popover_foreground = theme.text;
    k.muted = theme.muted;
    k.muted_foreground = theme.text3;
    k.accent = theme.hover;
    k.accent_foreground = theme.text;
    k.primary = theme.primary;
    k.primary_foreground = theme.primary_fg;
    k.ring = theme.border;
    k.caret = theme.text;
    k.list_hover = theme.hover;
    k.list_active = theme.selected;
    let mut sel = theme.accent;
    sel.a = 0.28;
    k.selection = sel;
    k.overlay = theme.scrim;
    k.window_border = theme.border;
    });
}

/// Sets the theme for this window's appearance and refreshes every window.
pub fn apply(window: &Window, cx: &mut App) {
    let theme = Appearance::get(cx).theme(window.appearance());
    set(theme, cx);
}

/// Sets an explicit theme (the snapshot runs use this). With macOS Increase Contrast
/// on, the stronger text and line tokens are used.
pub fn set(theme: Theme, cx: &mut App) {
    let theme = if crate::a11y::display(cx).increase_contrast { theme.high_contrast() } else { theme };
    sync_kit(&theme, cx);
    cx.set_global(theme);
    cx.refresh_windows();
}

/// Saves and applies a new choice.
pub fn choose(choice: Appearance, cx: &mut App) {
    cx.set_global(choice);
    save(choice);
    // Not a window's appearance: inside a click handler gpui has taken that
    // window out, so a lookup fails and System mode used to fall back to Dark.
    let theme = choice.theme(cx.window_appearance());
    set(theme, cx);
}

pub fn install(cx: &mut App) {
    cx.set_global(load().map(|s| Appearance::decode(&s)).unwrap_or_default());
}

#[cfg(target_os = "macos")]
fn load() -> Option<String> {
    use objc2_foundation::{NSString, NSUserDefaults};
    if std::env::var_os("BIRDSONG_SNAPSHOT_DIR").is_some() {
        return None;
    }
    NSUserDefaults::standardUserDefaults().stringForKey(&NSString::from_str(DEFAULTS_KEY)).map(|s| s.to_string())
}

#[cfg(target_os = "macos")]
fn save(choice: Appearance) {
    use objc2_foundation::{NSString, NSUserDefaults};
    if std::env::var_os("BIRDSONG_SNAPSHOT_DIR").is_some() {
        return;
    }
    let value = NSString::from_str(&choice.encode());
    // SAFETY: an NSString is a property-list object, which is what NSUserDefaults stores.
    unsafe { NSUserDefaults::standardUserDefaults().setObject_forKey(Some(&value), &NSString::from_str(DEFAULTS_KEY)) };
}

#[cfg(not(target_os = "macos"))]
fn load() -> Option<String> {
    None
}

#[cfg(not(target_os = "macos"))]
fn save(_: Appearance) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_tolerates_unknown_parts() {
        let a = Appearance { mode: Mode::Dark, dark: DarkTheme::Slate, light: LightTheme::Paper, accent: Accent::Teal, backdrop: Backdrop::Aurora };
        assert_eq!(Appearance::decode(&a.encode()), a);
        assert_eq!(Appearance::decode(""), Appearance::default());
        let partial = Appearance::decode("light;nope;mist");
        assert_eq!(partial.mode, Mode::Light);
        assert_eq!(partial.dark, DarkTheme::Black);
        assert_eq!(partial.light, LightTheme::Mist);
        assert_eq!(partial.accent, Accent::Sky);
        // A choice saved before backdrops existed keeps the default backdrop.
        assert_eq!(Appearance::decode("dark;slate;paper;teal").backdrop, Backdrop::Moonlight);
    }

    #[test]
    fn defaults_match_the_original_black_and_white() {
        let d = Appearance::default();
        let t = d.theme(WindowAppearance::Dark);
        assert_eq!(t.page, Theme::dark().page);
        assert_eq!(t.primary, Theme::dark().primary);
        let l = d.theme(WindowAppearance::Light);
        assert_eq!(l.page, Theme::light().page);
        assert_eq!(l.bubble_out, Theme::light().bubble_out);
    }

    #[test]
    fn mode_overrides_the_system() {
        let mut d = Appearance { mode: Mode::Light, ..Appearance::default() };
        assert!(!d.theme(WindowAppearance::Dark).dark);
        d.mode = Mode::Dark;
        assert!(d.theme(WindowAppearance::Light).dark);
    }

    #[test]
    fn accent_colors_unread_and_own_bubbles_not_buttons() {
        let t = with_accent(dark(DarkTheme::Graphite), Accent::Blue);
        assert_ne!(t.accent, Theme::dark().accent);
        assert_ne!(t.bubble_out, Theme::dark().bubble_out);
        assert_eq!(t.primary, t.text);
        let stock = with_accent(Theme::light(), Accent::Sky);
        assert_eq!(stock.bubble_out, Theme::light().bubble_out);
        assert_eq!(stock.primary_fg, Theme::light().primary_fg);
        let mono = with_accent(light(LightTheme::Paper), Accent::Mono);
        assert_eq!(mono.accent, mono.text);
    }

    /// WCAG relative luminance of a color laid over `bg` (fills such as `selected` carry alpha).
    fn luminance(c: Hsla, bg: Hsla) -> f32 {
        let (f, b) = (c.to_rgb(), bg.to_rgb());
        let lin = |v: f32| if v <= 0.040_45 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
        let ch = |fv: f32, bv: f32| lin(bv + (fv - bv) * f.a);
        0.2126 * ch(f.r, b.r) + 0.7152 * ch(f.g, b.g) + 0.0722 * ch(f.b, b.b)
    }

    fn contrast(fg: Hsla, bg: Hsla, page: Hsla) -> f32 {
        let bg_l = luminance(bg, page);
        let bg_flat: Hsla = {
            let (p, b) = (page.to_rgb(), bg.to_rgb());
            gpui_kit::Rgba { r: p.r + (b.r - p.r) * b.a, g: p.g + (b.g - p.g) * b.a, b: p.b + (b.b - p.b) * b.a, a: 1. }.into()
        };
        let fg_l = luminance(fg, bg_flat);
        let (hi, lo) = if fg_l > bg_l { (fg_l, bg_l) } else { (bg_l, fg_l) };
        (hi + 0.05) / (lo + 0.05)
    }

    fn every_theme() -> Vec<(String, Theme)> {
        let mut out = vec![];
        for accent in Accent::ALL {
            for d in DarkTheme::ALL {
                out.push((format!("{} {}", d.label(), accent.label()), with_accent(dark(d), accent)));
            }
            for l in LightTheme::ALL {
                out.push((format!("{} {}", l.label(), accent.label()), with_accent(light(l), accent)));
            }
        }
        out
    }

    #[test]
    fn text_meets_wcag_aa_on_every_theme() {
        let mut low = vec![];
        for (name, t) in every_theme() {
            let surfaces = [
                ("page", t.page),
                ("sidebar", t.sidebar),
                ("field", t.field),
                ("raised", t.raised),
                ("muted", t.muted),
                ("bubble_in", t.bubble_in),
                ("hover", t.hover),
                ("selected", t.selected),
            ];
            for (fg_name, fg) in [("text", t.text), ("text2", t.text2), ("text3", t.text3), ("text4", t.text4)] {
                for (bg_name, bg) in surfaces {
                    let c = contrast(fg, bg, t.page);
                    if c < 4.5 {
                        low.push(format!("{name}: {fg_name} on {bg_name} {c:.2}"));
                    }
                }
            }
            // Accent links sit on the page and on raised cards.
            for (bg_name, bg) in [("page", t.page), ("raised", t.raised)] {
                let c = contrast(t.accent, bg, t.page);
                if c < 4.5 {
                    low.push(format!("{name}: accent on {bg_name} {c:.2}"));
                }
            }
            if !t.dark {
                // Warnings: amber text on a 12% amber tint over a card.
                let flat = {
                    let (r, a) = (t.raised.to_rgb(), t.amber.to_rgb());
                    let m = |x: f32, y: f32| x + (y - x) * 0.12;
                    let v: Hsla = gpui_kit::Rgba { r: m(r.r, a.r), g: m(r.g, a.g), b: m(r.b, a.b), a: 1. }.into();
                    v
                };
                let c = contrast(t.amber, flat, t.page);
                if c < 4.5 {
                    low.push(format!("{name}: amber on its tint {c:.2}"));
                }
            }
        }
        assert!(low.is_empty(), "below 4.5:1: {low:#?}");
    }

}
