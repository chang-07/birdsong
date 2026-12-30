//! The picture behind the home screen: a smooth night (or dawn) sky with a soft
//! moon and birds, slow color fields, or an almost flat page. Everything is drawn
//! on the GPU from gradients, blurred shadows and paths, so it stays sharp at any
//! size and costs little to redraw. Chats and assistant replies use
//! [`ambient`], a still and quieter version of the same picture.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use gpui_kit::*;

use crate::appearance::Backdrop;
use crate::theme::Theme;

/// One bird. `x` and `y` are fractions of the width and height; `size` is the
/// half wingspan in points.
struct Bird {
    x: f64,
    y: f64,
    size: f64,
    speed: f64,
    phase: f64,
    flap_rate: f64,
    group: u64,
}

const CRATERS: [(f32, f32, f32); 4] = [(-0.3, -0.2, 0.22), (0.25, 0.1, 0.16), (-0.05, 0.4, 0.13), (0.35, -0.35, 0.1)];
/// Where the moon (or the dawn sun) sits, as fractions of the width and height.
const MOON: (f32, f32) = (0.76, 0.26);
const STARS: usize = 140;

fn hash(x: f64, y: f64) -> f64 {
    let h = (x * 127.1 + y * 311.7).sin() * 43758.5453;
    h - h.floor()
}

/// The moving part of the sky: the birds and how lively they are.
pub struct Sky {
    birds: Vec<Bird>,
    next_group: u64,
    big_x: Option<f64>,
    last: Option<f64>,
    energy: f64,
    rng: u64,
}

impl Default for Sky {
    fn default() -> Self {
        Self::new()
    }
}

impl Sky {
    pub fn new() -> Self {
        Self { birds: vec![], next_group: 0, big_x: None, last: None, energy: 0., rng: 0x9E37_79B9_7F4A_7C15 }
    }

    fn random(&mut self) -> f64 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        (self.rng >> 11) as f64 / (1u64 << 53) as f64
    }

    fn uniform(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.random()
    }

    fn spawn_group(&mut self, start: Option<f64>) {
        let depth = self.random();
        let s = 4. + 4. * depth;
        let n = 3 + (self.random() * 4.) as usize;
        let y = 0.08 + self.uniform(0., 0.45);
        let v = 0.022 * (0.55 + depth * 0.7);
        let group = self.next_group;
        self.next_group += 1;
        for j in 0..n {
            let side = if j == 0 { 0. } else { (if j % 2 == 1 { 1. } else { -1. }) * (j as f64 / 2.).ceil() };
            let size = s * self.uniform(0.9, 1.1);
            let phase = self.uniform(0., std::f64::consts::TAU);
            let flap = 4.5 + self.uniform(0., 1.5) - depth;
            let jitter = self.uniform(-0.004, 0.004);
            self.birds.push(Bird {
                x: start.unwrap_or(-0.05) - side.abs() * 0.012,
                y: y + side * 0.018 + jitter,
                size,
                speed: v,
                phase,
                flap_rate: flap,
                group,
            });
        }
    }

    /// Moves the birds to time `t`; `target` is how lively the sky should be (0 to 1).
    pub fn step(&mut self, t: f64, target: f64) {
        let dt = self.last.map_or(1. / 30., |l| (t - l).clamp(0., 0.05));
        self.last = Some(t);
        self.energy += (target - self.energy) * (dt * 3.).min(1.);
        let e = self.energy;
        if self.birds.is_empty() {
            for _ in 0..3 {
                let start = self.uniform(0.05, 0.95);
                self.spawn_group(Some(start));
            }
        }
        let sp = 1. + e * 1.6;
        for b in &mut self.birds {
            b.x += b.speed * dt * sp;
        }
        // A flock is gone once its last bird has left; then one new flock comes in.
        // (Counting a flock per bird that leaves would multiply the flocks.)
        let still: HashSet<u64> = self.birds.iter().filter(|b| b.x <= 1.08).map(|b| b.group).collect();
        let gone: HashSet<u64> = self.birds.iter().map(|b| b.group).filter(|g| !still.contains(g)).collect();
        if !gone.is_empty() {
            self.birds.retain(|b| still.contains(&b.group));
            for _ in &gone {
                self.spawn_group(None);
            }
        }
        let want = 3 + (e * 3.).round() as usize;
        let groups: HashSet<u64> = self.birds.iter().map(|b| b.group).collect();
        if groups.len() < want && self.random() < dt * 0.6 {
            self.spawn_group(None);
        }
        let mut x = self.big_x.unwrap_or(0.3);
        x += dt / 40. * (1. + e * 1.4);
        if x > 1.15 {
            x = -0.15;
        }
        self.big_x = Some(x);
    }
}

/// The colors of one sky, taken from the theme so each theme gets its own tint.
struct Palette {
    top: Hsla,
    bottom: Hsla,
    glow: Hsla,
    moon_light: Hsla,
    moon_dark: Hsla,
    star: Hsla,
    bird: Hsla,
    near_bird: Hsla,
}

fn mix(a: Hsla, b: Hsla, t: f32) -> Hsla {
    let (a, b) = (a.to_rgb(), b.to_rgb());
    Rgba { r: a.r + (b.r - a.r) * t, g: a.g + (b.g - a.g) * t, b: a.b + (b.b - a.b) * t, a: a.a + (b.a - a.a) * t }.into()
}

fn hex(v: u32) -> Hsla {
    rgb(v).into()
}

fn palette(t: &Theme) -> Palette {
    if t.dark {
        Palette {
            top: mix(t.page, hex(0x111829), 0.65),
            bottom: t.page,
            glow: hsla(0.62, 0.6, 0.9, 0.16),
            moon_light: hex(0xF4F3EE),
            moon_dark: hex(0xC4C3BD),
            star: hex(0xFFFFFF),
            bird: t.text.opacity(0.32),
            near_bird: hsla(0., 0., 0.02, 0.92),
        }
    } else {
        Palette {
            top: mix(t.page, hex(0xE6ECF6), 0.7),
            bottom: mix(t.page, hex(0xFBE7D4), 0.55),
            glow: hsla(0.09, 1., 0.8, 0.45),
            moon_light: hex(0xFFFBF2),
            moon_dark: hex(0xFFF1DA),
            star: hex(0xFFFFFF).opacity(0.),
            bird: t.text.opacity(0.42),
            near_bird: t.text.opacity(0.6),
        }
    }
}

/// A soft round glow: the blurred shadow of a dot.
fn glow(window: &mut Window, at: Point<Pixels>, radius: f32, color: Hsla) {
    let dot = Bounds::centered_at(at, size(px(2.), px(2.)));
    window.paint_drop_shadows(
        dot,
        Corners::all(px(1.)),
        &[BoxShadow { color, offset: point(px(0.), px(0.)), blur_radius: px(radius), spread_radius: px(radius * 0.35), inset: false }],
    );
}

/// A soft oval glow, for the color fields.
fn blob(window: &mut Window, at: Point<Pixels>, w: f32, h: f32, color: Hsla) {
    let shape = Bounds::centered_at(at, size(px(w), px(h)));
    window.paint_drop_shadows(
        shape,
        Corners::all(px(h / 2.)),
        &[BoxShadow { color, offset: point(px(0.), px(0.)), blur_radius: px(h * 0.9), spread_radius: px(0.), inset: false }],
    );
}

fn disc(window: &mut Window, at: Point<Pixels>, r: f32, background: impl Into<Background>) {
    window.paint_quad(quad(Bounds::centered_at(at, size(px(r * 2.), px(r * 2.))), px(r), background, px(0.), transparent_black(), BorderStyle::default()));
}

fn ring(window: &mut Window, at: Point<Pixels>, r: f32, color: Hsla) {
    window.paint_quad(quad(Bounds::centered_at(at, size(px(r * 2.), px(r * 2.))), px(r), transparent_black(), px(1.), color, BorderStyle::default()));
}

/// A bird as two curved wing strokes. `flap` runs from -1 (wings down) to 1 (up).
fn bird(window: &mut Window, at: Point<Pixels>, s: f32, flap: f32, color: Hsla) {
    let (x, y) = (at.x, at.y);
    let lift = px(flap * s * 0.42);
    let ctrl = px(s * 0.35 * flap + s * 0.15);
    let mut path = PathBuilder::stroke(px((s * 0.16).max(1.1)));
    path.move_to(point(x - px(s), y - lift));
    path.curve_to(point(x, y), point(x - px(s * 0.45), y - ctrl));
    path.curve_to(point(x + px(s), y - lift), point(x + px(s * 0.45), y - ctrl));
    if let Ok(p) = path.build() {
        window.paint_path(p, color);
    }
}

fn at(bounds: Bounds<Pixels>, fx: f32, fy: f32) -> Point<Pixels> {
    point(bounds.origin.x + bounds.size.width * fx, bounds.origin.y + bounds.size.height * fy)
}

fn paint_moonlight(window: &mut Window, bounds: Bounds<Pixels>, theme: &Theme, sky: &Sky, time: f64) {
    let p = palette(theme);
    let h = bounds.size.height.to_f64() as f32;
    window.paint_quad(fill(bounds, linear_gradient(180., linear_color_stop(p.top, 0.), linear_color_stop(p.bottom, 1.))));
    if theme.dark {
        for i in 0..STARS {
            let (fx, fy) = (hash(i as f64, 1.3), hash(2.7, i as f64));
            let fy = fy * 0.8;
            let twinkle = 0.35 + 0.4 * ((time * 1.4 + i as f64 * 2.1).sin() * 0.5 + 0.5);
            let fade = 1. - fy / 0.8;
            let r = if hash(i as f64, 9.1) > 0.9 { 1.0 } else { 0.6 };
            disc(window, at(bounds, fx as f32, fy as f32), r, p.star.opacity((twinkle * fade) as f32));
        }
    }
    let r = (h * 0.085).clamp(20., 58.);
    // On a narrow page the moon moves right, so it stays clear of the greeting.
    let w = bounds.size.width.to_f64() as f32;
    let x = (MOON.0 * w).max(w / 2. + 175. * crate::zoom::factor() + r).min(w - r - 12.);
    let moon = at(bounds, x / w.max(1.), MOON.1);
    let lively = sky.energy as f32;
    glow(window, moon, r * 4.5 * (1. + lively * 0.08), p.glow);
    disc(window, moon, r, linear_gradient(135., linear_color_stop(p.moon_light, 0.2), linear_color_stop(p.moon_dark, 1.)));
    if theme.dark {
        for (cx, cy, cr) in CRATERS {
            disc(window, point(moon.x + px(cx * r), moon.y + px(cy * r)), cr * r, hsla(0., 0., 0., 0.07));
        }
    }
    paint_birds(window, bounds, sky, time, p.bird);
    // One near bird crosses in front of the moon.
    if let Some(x) = sky.big_x {
        let s = (h * 0.05).clamp(12., 30.);
        let y = MOON.1 + 0.04 * (time * 0.4).sin() as f32;
        let flap = (time * 2.2 * (1. + sky.energy * 0.8)).sin() as f32;
        bird(window, at(bounds, x as f32, y), s, flap, p.near_bird);
    }
}

fn paint_birds(window: &mut Window, bounds: Bounds<Pixels>, sky: &Sky, time: f64, color: Hsla) {
    for b in &sky.birds {
        let y = b.y + (time * 0.9 + b.phase).sin() * 0.002;
        let flap = (time * b.flap_rate * (1. + sky.energy * 0.6) + b.phase).sin() as f32;
        bird(window, at(bounds, b.x as f32, y as f32), b.size as f32, flap, color);
    }
}

/// The accent, or a cool blue and teal pair for Mono.
fn field_colors(theme: &Theme) -> [Hsla; 3] {
    let mono = theme.accent == theme.text || theme.accent.s < 0.1;
    let main = if mono { hex(if theme.dark { 0x3B6FD8 } else { 0x7FA7F0 }) } else { theme.accent };
    let second = Hsla { h: (main.h + 0.08).fract(), ..main };
    let third = Hsla { h: (main.h + 0.92).fract(), ..main };
    [main, second, third]
}

fn paint_aurora(window: &mut Window, bounds: Bounds<Pixels>, theme: &Theme, time: f64, strength: f32) {
    let (w, h) = (bounds.size.width.to_f64() as f32, bounds.size.height.to_f64() as f32);
    let [a, b, c] = field_colors(theme);
    let alpha = if theme.dark { 0.42 } else { 0.28 } * strength;
    let drift = |speed: f64, phase: f64| (time * speed + phase).sin() as f32;
    blob(window, at(bounds, 0.25 + 0.05 * drift(0.05, 0.), 0.22 + 0.04 * drift(0.04, 1.)), w * 0.55, h * 0.45, a.opacity(alpha));
    blob(window, at(bounds, 0.75 + 0.05 * drift(0.04, 2.), 0.35 + 0.05 * drift(0.05, 3.)), w * 0.5, h * 0.5, b.opacity(alpha * 0.7));
    blob(window, at(bounds, 0.55 + 0.06 * drift(0.03, 4.), 0.95), w * 0.7, h * 0.4, c.opacity(alpha * 0.6));
}

fn paint_quiet(window: &mut Window, bounds: Bounds<Pixels>, theme: &Theme, sky: &Sky, time: f64, birds: bool) {
    let h = bounds.size.height.to_f64() as f32;
    let moon = at(bounds, MOON.0, MOON.1 - 0.04);
    let r = (h * 0.07).clamp(18., 44.);
    glow(window, moon, r * 6., theme.text.opacity(if theme.dark { 0.06 } else { 0.05 }));
    ring(window, moon, r, theme.text.opacity(0.10));
    if birds && let Some(x) = sky.big_x {
        let flap = (time * 1.8).sin() as f32;
        bird(window, at(bounds, x as f32, MOON.1 + 0.08), 10., flap, theme.text.opacity(0.26));
        bird(window, at(bounds, x as f32 - 0.03, MOON.1 + 0.12), 7., (time * 1.8 + 1.3).sin() as f32, theme.text.opacity(0.18));
    }
}

/// The home screen sky. `time` runs only while the sky moves; `energy` (0 to 1)
/// makes the birds livelier while you type or the assistant works.
pub fn background(sky: Rc<RefCell<Sky>>, time: f64, energy: f64, theme: Theme, backdrop: Backdrop) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            #[cfg(feature = "bench")]
            crate::bench::SKY_FRAMES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let mut sky = sky.borrow_mut();
            sky.step(time, energy);
            match backdrop {
                Backdrop::Moonlight => paint_moonlight(window, bounds, &theme, &sky, time),
                Backdrop::Aurora => paint_aurora(window, bounds, &theme, time, 1.),
                Backdrop::Quiet => paint_quiet(window, bounds, &theme, &sky, time, true),
                Backdrop::Off => {}
            }
        },
    )
    .absolute()
    .inset_0()
}

/// A still, quieter version of the backdrop for chats and assistant replies, so
/// both views look like the home screen without pulling the eye from the text.
pub fn ambient(theme: Theme, backdrop: Backdrop) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let h = bounds.size.height.to_f64() as f32;
            match backdrop {
                Backdrop::Moonlight => {
                    let p = palette(&theme);
                    let top = Bounds::new(bounds.origin, size(bounds.size.width, bounds.size.height * 0.45));
                    window.paint_quad(fill(top, linear_gradient(180., linear_color_stop(p.top.opacity(0.7), 0.), linear_color_stop(p.top.opacity(0.), 1.))));
                    glow(window, at(bounds, 0.92, 0.0), (h * 0.35).clamp(120., 320.), p.glow.opacity(p.glow.a * 0.55));
                }
                Backdrop::Aurora => paint_aurora(window, bounds, &theme, 0., 0.35),
                Backdrop::Quiet => {
                    glow(window, at(bounds, 0.92, 0.0), (h * 0.35).clamp(120., 320.), theme.text.opacity(0.04));
                }
                Backdrop::Off => {}
            }
        },
    )
    .absolute()
    .inset_0()
}

#[cfg(target_os = "macos")]
pub fn reduce_motion() -> bool {
    // chang-m2, where benches run, has Reduce Motion on; BIRDSONG_BENCH_MOTION=1 lets
    // a bench measure the moving sky anyway.
    #[cfg(feature = "bench")]
    if std::env::var_os("BIRDSONG_BENCH_MOTION").is_some() {
        return false;
    }
    objc2_app_kit::NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
}

#[cfg(not(target_os = "macos"))]
pub fn reduce_motion() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn birds_fly_across_and_are_replaced() {
        let mut sky = Sky::new();
        sky.step(0., 0.);
        let groups = sky.birds.iter().map(|b| b.group).collect::<HashSet<_>>().len();
        assert_eq!(groups, 3);
        let mut t = 0.;
        for _ in 0..20_000 {
            t += 0.05;
            sky.step(t, 1.);
        }
        let groups = sky.birds.iter().map(|b| b.group).collect::<HashSet<_>>().len();
        assert!((3..=8).contains(&groups), "{groups} flocks");
        assert!(sky.birds.len() < 60);
        assert!(sky.next_group > 3, "groups that left were replaced");
        assert!(sky.big_x.is_some_and(|x| (-0.15..=1.15).contains(&x)));
    }

    #[test]
    fn energy_eases_toward_its_target() {
        let mut sky = Sky::new();
        let mut t = 0.;
        for _ in 0..200 {
            t += 0.05;
            sky.step(t, 1.);
        }
        assert!(sky.energy > 0.95);
    }

    #[test]
    fn mono_gets_a_colored_field() {
        let t = Theme::dark();
        let [a, ..] = field_colors(&t);
        assert!(a.s > 0.3);
    }
}
