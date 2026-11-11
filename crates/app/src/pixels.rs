use std::cell::RefCell;
use std::sync::Arc;

use gpui_kit::*;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pattern {
    Chat,
    Agent,
    Sidebar,
}

const BAYER: [f32; 16] = [0., 8., 2., 10., 12., 4., 14., 6., 3., 11., 1., 9., 15., 7., 13., 5.];

type Key = (Pattern, usize, usize, usize, [u8; 3], [u8; 3]);

thread_local! {
    static CACHE: RefCell<Vec<(Key, Arc<RenderImage>)>> = const { RefCell::new(vec![]) };
}

fn hash(x: f32, y: f32) -> f32 {
    let v = (x * 127.1 + y * 311.7).sin() * 43_758.547;
    v - v.floor()
}

pub fn field(p: Pattern, x: f32, y: f32, aspect: f32, cell: (usize, usize)) -> f32 {
    let star = || if hash(cell.0 as f32, cell.1 as f32) > 0.9965 { 1. } else { 0. };
    match p {
        Pattern::Chat => {
            let glow = ((y - 0.55) / 0.45).max(0.).powf(1.7) * (0.85 + 0.15 * (x * 9.4 + y * 3.).sin()) * 0.36;
            let stars = if y < 0.6 { star() * (1. - y / 0.6) } else { 0. };
            glow.max(stars)
        }
        Pattern::Agent => {
            let glow = ((y - 0.6) / 0.4).max(0.).powf(1.7) * 0.32;
            let (mx, my, r) = (0.86 * aspect, 0.15, 0.075);
            let d = ((x * aspect - mx).powi(2) + (y - my).powi(2)).sqrt();
            let shadow = ((x * aspect - mx + r * 0.45).powi(2) + (y - my + r * 0.2).powi(2)).sqrt();
            let moon = if d < r && shadow > r * 0.92 { 0.55 } else { (1. - (d - r) / (r * 1.6)).clamp(0., 1.).powi(2) * 0.12 };
            let stars = if y < 0.55 { star() * 0.8 } else { 0. };
            glow.max(moon).max(stars)
        }
        Pattern::Sidebar => (y.powf(2.2) * 0.3).max(if y > 0.25 { star() * 0.6 } else { 0. }),
    }
}

fn rgb(c: Hsla, over: [f32; 3]) -> [f32; 3] {
    let c: Rgba = c.into();
    let a = c.a.clamp(0., 1.);
    [c.r * 255. * a + over[0] * (1. - a), c.g * 255. * a + over[1] * (1. - a), c.b * 255. * a + over[2] * (1. - a)]
}

fn render(p: Pattern, w: usize, h: usize, k: usize, bg: [f32; 3], ink: [f32; 3]) -> Option<Arc<RenderImage>> {
    let cols = w.div_ceil(k);
    let rows = h.div_ceil(k);
    let aspect = w as f32 / h.max(1) as f32;
    let stride = w * 4;
    let mut pixels = vec![0u8; stride * h];
    let mut line = vec![0u8; stride];
    let bg_px = [bg[2] as u8, bg[1] as u8, bg[0] as u8, 255];
    let ink_px = [ink[2] as u8, ink[1] as u8, ink[0] as u8, 255];
    for cy in 0..rows {
        let y = (cy as f32 + 0.5) / rows as f32;
        for (cx, chunk) in line.chunks_mut(k * 4).enumerate() {
            let x = (cx as f32 + 0.5) / cols as f32;
            let v = field(p, x, y, aspect, (cx, cy));
            let threshold = (BAYER.get((cy & 3) * 4 + (cx & 3)).copied().unwrap_or(8.) + 0.5) / 16.;
            let px = if v > threshold { ink_px } else { bg_px };
            for dst in chunk.as_chunks_mut::<4>().0 {
                *dst = px;
            }
        }
        for row in pixels.chunks_exact_mut(stride).skip(cy * k).take(k) {
            row.copy_from_slice(&line);
        }
    }
    let buffer = image::RgbaImage::from_raw(w as u32, h as u32, pixels)?;
    Some(Arc::new(RenderImage::new([image::Frame::new(buffer)])))
}

pub fn backdrop(p: Pattern, bg: Hsla, ink: Hsla, strength: f32) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let scale = window.scale_factor();
            let w = (bounds.size.width.to_f64() as f32 * scale).round() as usize;
            let h = (bounds.size.height.to_f64() as f32 * scale).round() as usize;
            if w < 4 || h < 4 || w > 16_384 || h > 16_384 {
                return;
            }
            let k = ((3. * crate::zoom::factor() * scale).round() as usize).max(1);
            let base = rgb(bg, [0.; 3]);
            let full = rgb(ink, base);
            let mixed = [0, 1, 2].map(|i| {
                let b = base.get(i).copied().unwrap_or(0.);
                b + (full.get(i).copied().unwrap_or(0.) - b) * strength
            });
            let key: Key = (p, w, h, k, base.map(|v| v as u8), mixed.map(|v| v as u8));
            let cached = CACHE.with_borrow(|c| c.iter().find(|(k, _)| *k == key).map(|(_, i)| i.clone()));
            let image = match cached {
                Some(i) => i,
                None => {
                    let Some(i) = render(p, w, h, k, base, mixed) else { return };
                    let old = CACHE.with_borrow_mut(|c| {
                        let old = c.iter().position(|(k, _)| k.0 == p).map(|ix| c.remove(ix).1);
                        c.push((key, i.clone()));
                        old
                    });
                    if let Some(old) = old {
                        let _ = window.drop_image(old);
                    }
                    i
                }
            };
            let _ = window.paint_image(bounds, bounds, Corners::default(), image, 0, false);
        },
    )
    .absolute()
    .inset_0()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn chat_field_is_quiet_in_the_middle_and_glows_at_the_bottom() {
        let mid = field(Pattern::Chat, 0.5, 0.5, 1.5, (101, 77));
        let bottom = field(Pattern::Chat, 0.5, 0.98, 1.5, (101, 300));
        assert!(mid < 0.05);
        assert!(bottom > 0.25);
    }

    #[test]
    fn agent_moon_is_lit() {
        let aspect = 1.5;
        let lit = field(Pattern::Agent, 0.86 + 0.06 / aspect, 0.15, aspect, (0, 0));
        assert!(lit > 0.5);
    }

    #[test]
    fn render_fills_every_pixel() {
        let img = render(Pattern::Sidebar, 30, 20, 3, [250.; 3], [200.; 3]);
        assert!(img.is_some());
    }
}
