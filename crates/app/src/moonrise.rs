use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::*;

struct Bird {
    x: f64,
    y: f64,
    size: f64,
    speed: f64,
    phase: f64,
    flap_rate: f64,
    group: u64,
}

const CRATERS: [(f64, f64, f64); 5] = [(-0.3, -0.2, 0.22), (0.25, 0.1, 0.16), (-0.05, 0.4, 0.13), (0.35, -0.35, 0.1), (-0.45, 0.25, 0.09)];

fn bayer() -> Vec<f32> {
    let base = [[0usize, 2], [3, 1]];
    let mut b: Vec<Vec<usize>> = base.iter().map(|r| r.to_vec()).collect();
    let mut n = 2;
    while n < 8 {
        let next: Vec<Vec<usize>> = (0..n * 2)
            .map(|y| {
                (0..n * 2)
                    .map(|x| {
                        let inner = b.get(y % n).and_then(|r| r.get(x % n)).copied().unwrap_or(0);
                        let outer = base.get(y / n).and_then(|r| r.get(x / n)).copied().unwrap_or(0);
                        4 * inner + outer
                    })
                    .collect()
            })
            .collect();
        b = next;
        n *= 2;
    }
    b.into_iter().flatten().map(|v| (v as f32 + 0.5) / 64.).collect()
}

fn hash(x: f64, y: f64) -> f64 {
    let h = (x * 127.1 + y * 311.7).sin() * 43758.5453;
    h - h.floor()
}

pub struct Sky {
    cols: usize,
    rows: usize,
    buf: Vec<f32>,
    stars: Vec<Option<u8>>,
    birds: Vec<Bird>,
    next_group: u64,
    big_x: Option<f64>,
    last: Option<f64>,
    energy: f64,
    rng: u64,
    bayer: Vec<f32>,
    line: Vec<u8>,
    grid_line: Vec<u8>,
    painted: Option<Painted>,
}

type PaintKey = (u32, u32, u32, u64, u64, bool);

pub struct Painted {
    key: PaintKey,
    pub image: Arc<RenderImage>,
    pub width: usize,
    pub height: usize,
}

pub struct Frame {
    pub pixels: Vec<u8>,
    pub width: usize,
    pub height: usize,
}

impl Default for Sky {
    fn default() -> Self {
        Self::new()
    }
}

impl Sky {
    pub fn new() -> Self {
        Self {
            cols: 0,
            rows: 0,
            buf: vec![],
            stars: vec![],
            birds: vec![],
            next_group: 0,
            big_x: None,
            last: None,
            energy: 0.,
            rng: 0x9E37_79B9_7F4A_7C15,
            bayer: bayer(),
            line: vec![],
            grid_line: vec![],
            painted: None,
        }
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

    pub fn render(&mut self, width_px: f32, height_px: f32, scale: f32, t: f64, target: f64, dark: bool) -> Option<Frame> {
        if !(width_px > 10. && height_px > 10. && width_px.is_finite() && height_px.is_finite()) {
            return None;
        }
        let cell_pts = (width_px / scale / 460.).max(2.);
        let k = ((cell_pts * scale).round() as usize).max(1);
        let c = (width_px / k as f32).ceil() as usize;
        let r = (height_px / k as f32).ceil() as usize;
        if c != self.cols || r != self.rows {
            self.resize(c, r);
        }
        let dt = self.last.map_or(1. / 30., |l| (t - l).clamp(0., 0.05));
        self.last = Some(t);
        self.energy += (target - self.energy) * (dt * 3.).min(1.);
        self.fill_sky(t);
        self.step_birds(dt, t);
        Some(self.shade(dark, k))
    }

    fn resize(&mut self, c: usize, r: usize) {
        self.cols = c;
        self.rows = r;
        self.buf = vec![0.; c * r];
        self.stars = (0..r)
            .flat_map(|y| {
                (0..c).map(move |x| {
                    let (fx, fy) = (x as f64, y as f64);
                    (hash(fx, fy) > 0.994).then(|| ((hash(fy, fx) * 30.) as u8) & 7)
                })
            })
            .collect();
        self.birds.clear();
        self.big_x = None;
    }

    fn fill_sky(&mut self, t: f64) {
        let (cols, rows, e) = (self.cols, self.rows, self.energy);
        let (mx, my) = (cols as f64 * 0.74, rows as f64 * 0.30);
        let radius = rows as f64 * 0.17 * (1. + e * 0.06);
        let reach = radius * 4.;
        let pulse: Vec<f64> = (0..8).map(|i| 0.55 + 0.4 * (t * 2. + i as f64 * 3.7).sin()).collect();
        for (y, (row, stars)) in self.buf.chunks_exact_mut(cols).zip(self.stars.chunks_exact(cols)).enumerate() {
            let dy = y as f64 - my;
            let sky = 0.10 * (1. - y as f64 / rows as f64);
            for (x, (cell, star)) in row.iter_mut().zip(stars).enumerate() {
                let mut v = sky;
                if let Some(p) = star {
                    v += pulse.get(*p as usize).copied().unwrap_or(0.);
                }
                let dx = x as f64 - mx;
                if dx.abs() < reach && dy.abs() < reach {
                    let d = (dx * dx + dy * dy).sqrt();
                    if d < radius {
                        let mut m = 0.95 - 0.35 * (d / radius).powi(3);
                        for (cx, cy, cr) in CRATERS {
                            let (qx, qy) = (dx / radius - cx, dy / radius - cy);
                            let q = (qx * qx + qy * qy).sqrt() / cr;
                            if q < 1. {
                                m -= 0.22 * (1. - q * q);
                            }
                        }
                        v = m;
                    } else {
                        v += 0.32 * (-(d - radius) / (radius * 0.55)).exp();
                    }
                }
                *cell = v.clamp(0., 1.) as f32;
            }
        }
    }

    fn spawn_group(&mut self, start: Option<f64>) {
        let depth = self.random();
        let s = 5. + 7. * depth;
        let n = 3 + (self.random() * 5.) as usize;
        let y = self.rows as f64 * (0.08 + self.uniform(0., 0.62));
        let v = 20. * (0.55 + depth * 0.7) * self.cols as f64 / 200.;
        let group = self.next_group;
        self.next_group += 1;
        for j in 0..n {
            let side = if j == 0 { 0. } else { (if j % 2 == 1 { 1. } else { -1. }) * (j as f64 / 2.).ceil() };
            let jitter = self.uniform(-0.5, 0.5);
            let size = s * self.uniform(0.9, 1.1);
            let phase = self.uniform(0., std::f64::consts::TAU);
            let flap = 5.5 + self.uniform(0., 2.) - depth * 1.5;
            self.birds.push(Bird {
                x: start.unwrap_or(-s * 3.) - side.abs() * s * 2.2,
                y: y + side * s * 1.3 + jitter * s * 0.6,
                size,
                speed: v,
                phase,
                flap_rate: flap,
                group,
            });
        }
    }

    fn step_birds(&mut self, dt: f64, t: f64) {
        let e = self.energy;
        let cols = self.cols as f64;
        if self.birds.is_empty() {
            for _ in 0..3 {
                let start = self.uniform(0., cols);
                self.spawn_group(Some(start));
            }
        }
        let sp = 1. + e * 1.6;
        let mut cuts = Vec::with_capacity(self.birds.len() + 1);
        for b in &mut self.birds {
            b.x += b.speed * dt * sp;
            b.y += (t * 0.9 + b.phase).sin() * b.size * 0.012;
            cuts.push((b.x, b.y, b.size, (t * b.flap_rate * (1. + e * 0.6) + b.phase).sin()));
        }
        for (x, y, s, flap) in cuts {
            self.cut(x, y, s, flap);
        }
        let gone: HashSet<u64> = self.birds.iter().filter(|b| b.x - b.size * 4. > cols).map(|b| b.group).collect();
        if !gone.is_empty() {
            self.birds.retain(|b| b.x - b.size * 4. <= cols);
            for _ in &gone {
                self.spawn_group(None);
            }
        }
        let want = 3 + (e * 3.).round() as usize;
        let groups: HashSet<u64> = self.birds.iter().map(|b| b.group).collect();
        if groups.len() < want && self.random() < dt * 0.6 {
            self.spawn_group(None);
        }
        let s = self.rows as f64 * 0.13;
        let mut x = self.big_x.unwrap_or(cols * 0.3);
        x += dt * cols / 36. * (1. + e * 1.4);
        if x - s * 2. > cols {
            x = -s * 2.;
        }
        self.big_x = Some(x);
        let y = self.rows as f64 * (0.30 + 0.05 * (t * 0.4).sin());
        self.cut(x, y, s, (t * 2.2 * (1. + e * 0.8)).sin());
    }

    fn cut(&mut self, cx: f64, cy: f64, s: f64, flap: f64) {
        let (cols, rows) = (self.cols as f64, self.rows as f64);
        let x0 = (cx - s - 1.).floor().max(0.);
        let x1 = (cx + s + 1.).ceil().min(cols - 1.);
        let y0 = (cy - s * 0.75).floor().max(0.);
        let y1 = (cy + s * 0.6).ceil().min(rows - 1.);
        if x0 > x1 || y0 > y1 {
            return;
        }
        for y in y0 as usize..=y1 as usize {
            for x in x0 as usize..=x1 as usize {
                let dx = x as f64 + 0.5 - cx;
                let dy = y as f64 + 0.5 - cy;
                let u = dx.abs() / s;
                let mut inside = false;
                if u <= 1. {
                    let yc = -flap * s * 0.42 * u.powf(1.3) - (1. - flap * flap) * s * 0.10 * (std::f64::consts::PI * u).sin() + s * 0.04;
                    let th = s * 0.17 * (1. - u).powf(0.6) + 0.55;
                    inside = (dy - yc).abs() < th / 2.;
                }
                if !inside {
                    let (bx, by) = (dx / (s * 0.11), (dy - s * 0.06) / (s * 0.21));
                    let (hx, hy) = (dx / (s * 0.075), (dy + s * 0.13) / (s * 0.075));
                    inside = bx * bx + by * by < 1. || hx * hx + hy * hy < 1.;
                }
                if inside && let Some(v) = self.buf.get_mut(y * self.cols + x) {
                    *v = -1.;
                }
            }
        }
    }

    fn shade(&mut self, dark: bool, k: usize) -> Frame {
        let bg: [f32; 3] = if dark { [6., 6., 8.] } else { [250., 250., 250.] };
        let ink: [f32; 3] = if dark { [228., 228., 228.] } else { [72., 72., 78.] };
        let grid_rgb: f32 = if dark { 0. } else { 255. };
        let levels = 4f32;
        let grid = k >= 4;
        let blend = |v: f32| (v * 0.4 + grid_rgb * 0.6) as u8;
        let palette: [([u8; 4], [u8; 4]); 5] = std::array::from_fn(|level| {
            let shade = level as f32 / levels * 0.85;
            let r = bg[0] + (ink[0] - bg[0]) * shade;
            let g = bg[1] + (ink[1] - bg[1]) * shade;
            let b = bg[2] + (ink[2] - bg[2]) * shade;
            ([b as u8, g as u8, r as u8, 255], [blend(b), blend(g), blend(r), 255])
        });
        let (cols, rows) = (self.cols, self.rows);
        let width = cols * k;
        let stride = width * 4;
        let Self { buf, bayer, line, grid_line, .. } = self;
        line.resize(stride, 255);
        grid_line.resize(stride, 255);
        let mut pixels = Vec::with_capacity(stride * rows * k);
        for (y, row) in buf.chunks_exact(cols).enumerate() {
            let dither = bayer.get((y & 7) * 8..(y & 7) * 8 + 8).unwrap_or_default();
            for (x, (v, (px, gpx))) in row.iter().zip(line.chunks_exact_mut(k * 4).zip(grid_line.chunks_exact_mut(k * 4))).enumerate() {
                let level = if *v > 0. { (v * levels + dither.get(x & 7).copied().unwrap_or(0.5)).floor().min(levels) as usize } else { 0 };
                let (fill, edge) = palette.get(level).copied().unwrap_or_default();
                let cell = px.as_chunks_mut::<4>().0;
                cell.fill(fill);
                if grid && x + 1 < cols
                    && let Some(last) = cell.last_mut()
                {
                    *last = edge;
                }
                gpx.as_chunks_mut::<4>().0.fill(edge);
            }
            let last_row = grid && y + 1 < rows;
            for py in 0..k {
                pixels.extend_from_slice(if last_row && py + 1 == k { grid_line } else { line });
            }
        }
        Frame { pixels, width, height: rows * k }
    }

    pub fn paint(&mut self, width_px: f32, height_px: f32, scale: f32, t: f64, target: f64, dark: bool) -> Option<(&Painted, Option<Arc<RenderImage>>)> {
        let key = (width_px.to_bits(), height_px.to_bits(), scale.to_bits(), t.to_bits(), target.to_bits(), dark);
        let mut stale = None;
        if self.painted.as_ref().is_none_or(|p| p.key != key) {
            let frame = self.render(width_px, height_px, scale, t, target, dark)?;
            #[cfg(feature = "bench")]
            crate::bench::SKY_FRAMES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let buffer = image::RgbaImage::from_raw(frame.width as u32, frame.height as u32, frame.pixels)?;
            let image = Arc::new(RenderImage::new([image::Frame::new(buffer)]));
            stale = self.painted.replace(Painted { key, image, width: frame.width, height: frame.height }).map(|p| p.image);
        }
        self.painted.as_ref().map(|p| (p, stale))
    }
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

pub fn background(sky: Rc<RefCell<Sky>>, time: f64, energy: f64, dark: bool) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let scale = window.scale_factor();
            let w = bounds.size.width.to_f64() as f32 * scale;
            let h = bounds.size.height.to_f64() as f32 * scale;
            let mut sky = sky.borrow_mut();
            let Some((painted, stale)) = sky.paint(w, h, scale, time, energy, dark) else { return };
            let image_bounds = Bounds::new(bounds.origin, size(px(painted.width as f32 / scale), px(painted.height as f32 / scale)));
            let _ = window.paint_image(bounds, image_bounds, Corners::default(), painted.image.clone(), 0, false);
            if let Some(old) = stale {
                let _ = window.drop_image(old);
            }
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
    fn renders_device_sized_frames() {
        let mut sky = Sky::new();
        let frame = sky.render(2000., 1200., 2., 14., 0., true);
        let frame = frame.into_iter().next();
        assert!(frame.is_some());
        if let Some(f) = frame {
            assert!(f.width >= 2000 && f.height >= 1200);
            assert_eq!(f.pixels.len(), f.width * f.height * 4);
            assert!(f.pixels.as_chunks::<4>().0.iter().any(|p| p[0] > 100));
        }
        assert!(sky.render(5., 5., 2., 14., 0., true).is_none());
    }

    #[test]
    fn a_still_sky_reuses_its_image() {
        let mut sky = Sky::new();
        let first = sky.paint(800., 600., 2., 14., 0., true).map(|(p, stale)| (p.image.clone(), stale.is_none()));
        let again = sky.paint(800., 600., 2., 14., 0., true).map(|(p, stale)| (p.image.clone(), stale.is_none()));
        let moved = sky.paint(800., 600., 2., 14.1, 0., true).map(|(p, stale)| (p.image.clone(), stale.is_some()));
        assert!(matches!((&first, &again, &moved), (Some((_, true)), Some((_, true)), Some((_, true)))));
        if let (Some((a, _)), Some((b, _)), Some((c, _))) = (first, again, moved) {
            assert!(Arc::ptr_eq(&a, &b));
            assert!(!Arc::ptr_eq(&a, &c));
        }
    }

    #[test]
    #[ignore]
    fn bench_sky_frame() {
        let mut sky = Sky::new();
        let n = 120;
        let t = std::time::Instant::now();
        let mut bytes = 0;
        for i in 0..n {
            bytes += sky.paint(2880., 1800., 2., 14. + i as f64 / 15., 0., true).map_or(0, |(p, _)| p.width * p.height * 4);
        }
        let animated = t.elapsed().as_secs_f64() * 1e3 / n as f64;
        let t = std::time::Instant::now();
        for _ in 0..n {
            bytes += sky.paint(2880., 1800., 2., 99., 0., true).map_or(0, |(p, _)| p.width);
        }
        let still = t.elapsed().as_secs_f64() * 1e3 / n as f64;
        eprintln!("sky 2880x1800: animated {animated:.2} ms/frame, still {still:.4} ms/frame ({bytes})");
    }

    #[test]
    fn bayer_is_a_permutation() {
        let mut v: Vec<u32> = bayer().iter().map(|b| (b * 64. - 0.5).round() as u32).collect();
        v.sort_unstable();
        assert_eq!(v, (0..64).collect::<Vec<_>>());
    }
}
