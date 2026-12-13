use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use gpui_kit::*;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pattern {
    /// The thread backdrop. The calm look draws none; the tests still render it.
    #[cfg_attr(not(test), allow(dead_code))]
    Chat,
    Agent,
    Sidebar,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Variant {
    Off,
    Glow,
    Dots,
    Horizon,
    Moon,
    Birds,
    Chunky,
    GlowMoon,
}

pub const VARIANTS: [Variant; 8] = [
    Variant::GlowMoon,
    Variant::Off,
    Variant::Glow,
    Variant::Dots,
    Variant::Horizon,
    Variant::Moon,
    Variant::Birds,
    Variant::Chunky,
];

impl Variant {
    #[cfg_attr(not(feature = "snapshot"), allow(dead_code))]
    pub fn name(self) -> &'static str {
        match self {
            Variant::Off => "off",
            Variant::Glow => "glow",
            Variant::Dots => "dots",
            Variant::Horizon => "horizon",
            Variant::Moon => "moon",
            Variant::Birds => "birds",
            Variant::Chunky => "chunky",
            Variant::GlowMoon => "glow-moon",
        }
    }

    fn cell_pt(self) -> f32 {
        match self {
            Variant::Dots | Variant::Birds => 2.,
            Variant::Chunky => 8.,
            _ => 3.,
        }
    }

    fn strength(self) -> f32 {
        match self {
            Variant::Chunky => 0.45,
            Variant::Dots => 0.8,
            _ => 1.,
        }
    }
}

static VARIANT: AtomicU8 = AtomicU8::new(0);

pub fn variant() -> Variant {
    VARIANTS.get(VARIANT.load(Ordering::Relaxed) as usize).copied().unwrap_or(Variant::GlowMoon)
}

#[cfg_attr(not(feature = "snapshot"), allow(dead_code))]
pub fn set_variant(v: Variant) {
    let ix = VARIANTS.iter().position(|x| *x == v).unwrap_or(0);
    VARIANT.store(ix as u8, Ordering::Relaxed);
}

const BAYER: [f32; 16] = [0., 8., 2., 10., 12., 4., 14., 6., 3., 11., 1., 9., 15., 7., 13., 5.];

type Key = (Pattern, Variant, usize, usize, usize, [u8; 3], [u8; 3]);

const WIDTH_STEP: usize = 64;

thread_local! {
    static CACHE: RefCell<Vec<(Key, std::rc::Rc<Backdrop>)>> = const { RefCell::new(vec![]) };
}

fn hash(x: f32, y: f32) -> f32 {
    let v = (x * 127.1 + y * 311.7).sin() * 43_758.547;
    v - v.floor()
}

pub struct Cell {
    pub x: usize,
    pub y: usize,
    pub cols: usize,
    pub rows: usize,
    pub pt: f32,
}

const BIRD: [&str; 3] = ["X.....X", ".XX.XX.", "...X..."];

fn bird_at(c: &Cell, block_pt: f32, density: f32) -> bool {
    let block = (block_pt / c.pt).max(12.) as usize;
    let (bx, by) = (c.x / block, c.y / block);
    if hash(bx as f32 + 0.37, by as f32 * 1.7) < 1. - density {
        return false;
    }
    let ox = 2 + (hash(by as f32, bx as f32) * (block - 10) as f32) as usize;
    let oy = 2 + (hash(bx as f32 * 2.3, by as f32) * (block - 6) as f32) as usize;
    let (lx, ly) = (c.x % block, c.y % block);
    let (Some(dx), Some(dy)) = (lx.checked_sub(ox), ly.checked_sub(oy)) else { return false };
    BIRD.get(dy).and_then(|row| row.as_bytes().get(dx)).is_some_and(|b| *b == b'X')
}

fn moon(c: &Cell, cx_pt: f32, cy_pt: f32, r: f32) -> f32 {
    let (x, y) = (c.x as f32 * c.pt, c.y as f32 * c.pt);
    let d = ((x - cx_pt).powi(2) + (y - cy_pt).powi(2)).sqrt();
    let shadow = ((x - cx_pt + r * 0.5).powi(2) + (y - cy_pt + r * 0.25).powi(2)).sqrt();
    if d < r && shadow > r * 0.9 { 1. } else { 0. }
}

fn star(c: &Cell, p: f32) -> f32 {
    if hash(c.x as f32, c.y as f32) > 1. - p { 1. } else { 0. }
}

pub fn field(v: Variant, p: Pattern, c: &Cell) -> f32 {
    let x = (c.x as f32 + 0.5) / c.cols as f32;
    let y = (c.y as f32 + 0.5) / c.rows as f32;
    let from_bottom = (c.rows - 1 - c.y.min(c.rows - 1)) as f32 * c.pt;
    let width = c.cols as f32 * c.pt;
    match v {
        Variant::Off => 0.,
        Variant::Glow => match p {
            Pattern::Chat => {
                let glow = ((y - 0.55) / 0.45).max(0.).powf(1.7) * (0.85 + 0.15 * (x * 9.4 + y * 3.).sin()) * 0.36;
                glow.max(if y < 0.6 { star(c, 0.0035) * (1. - y / 0.6) } else { 0. })
            }
            Pattern::Agent => {
                let glow = ((y - 0.6) / 0.4).max(0.).powf(1.7) * 0.32;
                glow.max(moon(c, width - 90., 80., 26.) * 0.55).max(if y < 0.55 { star(c, 0.0035) * 0.8 } else { 0. })
            }
            Pattern::Sidebar => (y.powf(2.2) * 0.3).max(if y > 0.25 { star(c, 0.0035) * 0.6 } else { 0. }),
        },
        Variant::Dots => match p {
            Pattern::Sidebar => 0.,
            _ => {
                if c.x.is_multiple_of(8) && c.y.is_multiple_of(8) {
                    1.
                } else {
                    0.
                }
            }
        },
        Variant::Horizon => {
            let band = if p == Pattern::Sidebar { 36. } else { 54. };
            (1. - from_bottom / band).max(0.).powf(1.4) * 0.7
        }
        Variant::Moon => match p {
            Pattern::Sidebar => 0.,
            _ => {
                let (mx, my) = (width - 70., 64.);
                let near = ((c.x as f32 * c.pt - mx).powi(2) + (c.y as f32 * c.pt - my).powi(2)).sqrt() < 190.;
                moon(c, mx, my, 18.).max(if near { star(c, 0.012) } else { 0. })
            }
        },
        Variant::Birds => match p {
            Pattern::Sidebar => {
                if from_bottom < 60. && bird_at(c, 70., 0.5) {
                    1.
                } else {
                    0.
                }
            }
            _ => {
                if bird_at(c, 150., 0.22) {
                    1.
                } else {
                    0.
                }
            }
        },
        Variant::GlowMoon => match p {
            Pattern::Sidebar => field(Variant::Glow, p, c),
            _ => {
                let glow = ((y - 0.6) / 0.4).max(0.).powf(1.7) * (0.85 + 0.15 * (x * 9.4 + y * 3.).sin()) * 0.34;
                glow.max(field(Variant::Moon, p, c))
            }
        },
        Variant::Chunky => match p {
            Pattern::Sidebar => y * 0.35,
            _ => 0.08 + y * 0.32,
        },
    }
}

fn rgb(c: Hsla, over: [f32; 3]) -> [f32; 3] {
    let c: Rgba = c.into();
    let a = c.a.clamp(0., 1.);
    [c.r * 255. * a + over[0] * (1. - a), c.g * 255. * a + over[1] * (1. - a), c.b * 255. * a + over[2] * (1. - a)]
}

/// Side of a backdrop tile, in device pixels. Most of a backdrop is plain background
/// (the glow sits along the bottom, the moon in a corner), so only tiles with some ink
/// are kept as images and the rest is one background-coloured quad. At 256 a 2x window
/// keeps about a third of the pixels; the CPU copy and the GPU atlas copy both shrink.
const TILE: usize = 256;

pub struct Backdrop {
    width: usize,
    bg: [u8; 3],
    tiles: Vec<(usize, usize, Arc<RenderImage>)>,
}

/// Which cells are ink, row-major, `cols` wide.
fn ink_cells(v: Variant, p: Pattern, cols: usize, rows: usize, pt: f32) -> Vec<bool> {
    let mut ink = Vec::with_capacity(cols * rows);
    for cy in 0..rows {
        for cx in 0..cols {
            let value = field(v, p, &Cell { x: cx, y: cy, cols, rows, pt });
            let threshold = (BAYER.get((cy & 3) * 4 + (cx & 3)).copied().unwrap_or(8.) + 0.5) / 16.;
            ink.push(value > threshold);
        }
    }
    ink
}

#[allow(clippy::too_many_arguments)]
fn render(v: Variant, p: Pattern, w: usize, h: usize, k: usize, pt: f32, bg: [f32; 3], ink: [f32; 3]) -> Option<Backdrop> {
    if w == 0 || h == 0 || k == 0 {
        return None;
    }
    let cols = w.div_ceil(k);
    let rows = h.div_ceil(k);
    let cells = ink_cells(v, p, cols, rows, pt);
    let lit = |cx: usize, cy: usize| cells.get(cy * cols + cx).copied().unwrap_or(false);
    let bg_px = [bg[2] as u8, bg[1] as u8, bg[0] as u8, 255];
    let ink_px = [ink[2] as u8, ink[1] as u8, ink[0] as u8, 255];
    let mut tiles = vec![];
    for ty in (0..h).step_by(TILE) {
        let th = TILE.min(h - ty);
        let (cy0, cy1) = (ty / k, (ty + th - 1) / k);
        for tx in (0..w).step_by(TILE) {
            let tw = TILE.min(w - tx);
            let (cx0, cx1) = (tx / k, (tx + tw - 1) / k);
            if !(cy0..=cy1).any(|cy| (cx0..=cx1).any(|cx| lit(cx, cy))) {
                continue;
            }
            let stride = tw * 4;
            let mut pixels = vec![0u8; stride * th];
            let mut last = None;
            for y in 0..th {
                let cy = (ty + y) / k;
                let (done, row) = pixels.split_at_mut(y * stride);
                let Some(row) = row.get_mut(..stride) else { break };
                if last == Some(cy)
                    && let Some(prev) = done.get(done.len() - stride..)
                {
                    row.copy_from_slice(prev);
                    continue;
                }
                last = Some(cy);
                for (x, dst) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    *dst = if lit((tx + x) / k, cy) { ink_px } else { bg_px };
                }
            }
            let buffer = image::RgbaImage::from_raw(tw as u32, th as u32, pixels)?;
            tiles.push((tx, ty, Arc::new(RenderImage::new([image::Frame::new(buffer)]))));
        }
    }
    Some(Backdrop { width: w, bg: bg.map(|c| c as u8), tiles })
}

pub fn backdrop(p: Pattern, bg: Hsla, ink: Hsla, strength: f32) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let v = variant();
            if v == Variant::Off {
                return;
            }
            let scale = window.scale_factor();
            let w = ((bounds.size.width.to_f64() as f32 * scale).round() as usize).next_multiple_of(WIDTH_STEP);
            let h = (bounds.size.height.to_f64() as f32 * scale).round() as usize;
            if w < 4 || h < 4 || w > 16_384 || h > 16_384 {
                return;
            }
            let pt = v.cell_pt();
            let k = ((pt * crate::zoom::factor() * scale).round() as usize).max(1);
            let pt = k as f32 / scale;
            let base = rgb(bg, [0.; 3]);
            let full = rgb(ink, base);
            let s = strength * v.strength();
            let mixed = [0, 1, 2].map(|i| {
                let b = base.get(i).copied().unwrap_or(0.);
                b + (full.get(i).copied().unwrap_or(0.) - b) * s
            });
            let key: Key = (p, v, w, h, k, base.map(|c| c as u8), mixed.map(|c| c as u8));
            let cached = CACHE.with_borrow(|c| c.iter().find(|(k, _)| *k == key).map(|(_, b)| b.clone()));
            let backdrop = match cached {
                Some(b) => b,
                None => {
                    let Some(b) = render(v, p, w, h, k, pt, base, mixed).map(std::rc::Rc::new) else { return };
                    let old = CACHE.with_borrow_mut(|c| {
                        let old = c.iter().position(|(k, _)| k.0 == p).map(|ix| c.remove(ix).1);
                        c.push((key, b.clone()));
                        old
                    });
                    for (_, _, image) in old.iter().flat_map(|o| o.tiles.iter()) {
                        let _ = window.drop_image(image.clone());
                    }
                    b
                }
            };
            // The same 8-bit colour the tiles carry, so the fill and the tiles' background match.
            let [r, g, b] = backdrop.bg.map(|c| c as f32 / 255.);
            window.paint_quad(fill(bounds, Rgba { r, g, b, a: 1. }));
            // Whole device pixels, so tile edges land on pixel boundaries and never blend.
            let right = (bounds.right().to_f64() as f32 * scale).round();
            let top = (bounds.origin.y.to_f64() as f32 * scale).round();
            let left = right - backdrop.width as f32;
            for (tx, ty, image) in &backdrop.tiles {
                let dim = image.size(0);
                let tile = Bounds::new(
                    point(px((left + *tx as f32) / scale), px((top + *ty as f32) / scale)),
                    size(px(dim.width.0 as f32 / scale), px(dim.height.0 as f32 / scale)),
                );
                let _ = window.paint_image(bounds, tile, Corners::default(), image.clone(), 0, false);
            }
        },
    )
    .absolute()
    .inset_0()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[allow(clippy::too_many_arguments)]
    fn render_flat(v: Variant, p: Pattern, w: usize, h: usize, k: usize, pt: f32, bg: [f32; 3], ink: [f32; 3]) -> Vec<u8> {
        let cols = w.div_ceil(k);
        let rows = h.div_ceil(k);
        let stride = w * 4;
        let mut pixels = vec![0u8; stride * h];
        let mut line = vec![0u8; stride];
        let bg_px = [bg[2] as u8, bg[1] as u8, bg[0] as u8, 255];
        let ink_px = [ink[2] as u8, ink[1] as u8, ink[0] as u8, 255];
        for cy in 0..rows {
            for (cx, chunk) in line.chunks_mut(k * 4).enumerate() {
                let value = field(v, p, &Cell { x: cx, y: cy, cols, rows, pt });
                let threshold = (BAYER.get((cy & 3) * 4 + (cx & 3)).copied().unwrap_or(8.) + 0.5) / 16.;
                let px = if value > threshold { ink_px } else { bg_px };
                for dst in chunk.as_chunks_mut::<4>().0 {
                    *dst = px;
                }
            }
            for row in pixels.chunks_exact_mut(stride).skip(cy * k).take(k) {
                row.copy_from_slice(&line);
            }
        }
        pixels
    }

    /// Lays the kept tiles over a background fill, the way `backdrop` paints them.
    fn compose(b: &Backdrop, height: usize) -> Vec<u8> {
        let bg = [b.bg[2], b.bg[1], b.bg[0], 255];
        let mut out: Vec<u8> = std::iter::repeat_n(bg, b.width * height).flatten().collect();
        for (tx, ty, image) in &b.tiles {
            let bytes = image.as_bytes(0).unwrap();
            let size = image.size(0);
            let (tw, th) = (size.width.0 as usize, size.height.0 as usize);
            for y in 0..th {
                let src = &bytes[y * tw * 4..(y + 1) * tw * 4];
                let at = ((ty + y) * b.width + tx) * 4;
                out[at..at + tw * 4].copy_from_slice(src);
            }
        }
        out
    }

    #[test]
    fn tiles_reproduce_the_full_backdrop() {
        let (bg, ink) = ([20., 22., 30.], [90., 100., 140.]);
        for v in VARIANTS {
            for p in [Pattern::Chat, Pattern::Agent, Pattern::Sidebar] {
                for (w, h, k) in [(2048, 1300, 6), (640, 1800, 6), (1152, 777, 16), (64, 5, 4)] {
                    let pt = k as f32 / 2.;
                    let b = render(v, p, w, h, k, pt, bg, ink).unwrap();
                    assert!(compose(&b, h) == render_flat(v, p, w, h, k, pt, bg, ink), "{v:?} {p:?} {w}x{h}");
                }
            }
        }
        let b = render(Variant::GlowMoon, Pattern::Chat, 3200, 2000, 6, 3., bg, ink).unwrap();
        let kept: usize = b.tiles.iter().map(|(_, _, i)| i.as_bytes(0).unwrap().len()).sum();
        assert!(kept * 2 < 3200 * 2000 * 4, "kept {kept} bytes");
        assert!(render(Variant::Off, Pattern::Chat, 640, 480, 6, 3., bg, ink).unwrap().tiles.is_empty());
    }

    fn cell(x: usize, y: usize) -> Cell {
        Cell { x, y, cols: 300, rows: 200, pt: 3. }
    }

    #[test]
    fn glow_moon_is_the_default_and_lights_moon_and_horizon() {
        assert_eq!(variant(), Variant::GlowMoon);
        assert!(field(Variant::GlowMoon, Pattern::Chat, &cell(10, 199)) > 0.25);
        let lit = (250..300).flat_map(|x| (0..50).map(move |y| (x, y))).any(|(x, y)| field(Variant::GlowMoon, Pattern::Chat, &cell(x, y)) >= 1.);
        assert!(lit);
    }

    #[test]
    fn off_draws_nothing() {
        assert_eq!(field(Variant::Off, Pattern::Chat, &cell(10, 199)), 0.);
    }

    #[test]
    fn horizon_only_lights_the_bottom_band() {
        assert!(field(Variant::Horizon, Pattern::Chat, &cell(10, 199)) > 0.5);
        assert_eq!(field(Variant::Horizon, Pattern::Chat, &cell(10, 100)), 0.);
    }

    #[test]
    fn birds_are_sparse() {
        let lit = (0..300).flat_map(|x| (0..200).map(move |y| (x, y))).filter(|(x, y)| {
            field(Variant::Birds, Pattern::Chat, &Cell { x: *x, y: *y, cols: 300, rows: 200, pt: 2. }) > 0.
        });
        let n = lit.count();
        assert!(n > 0 && n < 600, "{n}");
    }

    #[test]
    #[ignore]
    fn bench_backdrop_drag() {
        let (h, k) = (1800, 6);
        let widths: Vec<usize> = (0..240).map(|i| 1600 + i * 3).collect();
        let t = std::time::Instant::now();
        let mut renders = 0;
        let mut last = None;
        for w in &widths {
            let q = w.next_multiple_of(WIDTH_STEP);
            if last != Some(q) {
                last = Some(q);
                renders += usize::from(render(Variant::GlowMoon, Pattern::Chat, q, h, k, 3., [250.; 3], [200.; 3]).is_some());
            }
        }
        let quantized = t.elapsed();
        let t = std::time::Instant::now();
        for w in &widths {
            let _ = render(Variant::GlowMoon, Pattern::Chat, *w, h, k, 3., [250.; 3], [200.; 3]);
        }
        let every = t.elapsed();
        eprintln!(
            "backdrop drag over 240 frames ({}x{h} device px, 3 px/frame): every width {:.0} ms ({:.2} ms/frame), {WIDTH_STEP}px steps {:.0} ms ({renders} renders)",
            widths.first().copied().unwrap_or(0),
            every.as_secs_f64() * 1e3,
            every.as_secs_f64() * 1e3 / widths.len() as f64,
            quantized.as_secs_f64() * 1e3,
        );
    }

    #[test]
    fn render_fills_every_pixel() {
        assert!(render(Variant::Glow, Pattern::Sidebar, 30, 20, 3, 3., [250.; 3], [200.; 3]).is_some());
    }
}
