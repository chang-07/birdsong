//! A scripted workload for measuring memory and CPU, built only with `--features bench`.
//!
//! `BIRDSONG_BENCH_OUT=<file>` makes the first window run the script below and append
//! one JSON line per phase to that file, then quit. Each line carries the process's
//! physical footprint (what Activity Monitor shows as Memory), its lifetime peak, CPU
//! time used since the previous phase, and idle wakeups. `scripts/bench-m2.sh` drives it
//! on chang-m2 against a generated data dir.

use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use gpui_kit::*;

use crate::model::Model;

#[derive(Clone, Copy, Default)]
struct Sample {
    footprint: u64,
    peak: u64,
    cpu_us: u64,
    wakeups: u64,
}

fn sample() -> Sample {
    let mut s = Sample::default();
    unsafe {
        let mut info: libc::rusage_info_v4 = std::mem::zeroed();
        if libc::proc_pid_rusage(libc::getpid(), libc::RUSAGE_INFO_V4, (&raw mut info).cast()) == 0 {
            s.footprint = info.ri_phys_footprint;
            s.peak = info.ri_lifetime_max_phys_footprint;
            s.wakeups = info.ri_pkg_idle_wkups + info.ri_interrupt_wkups;
        }
        let mut ru: libc::rusage = std::mem::zeroed();
        if libc::getrusage(libc::RUSAGE_SELF, &mut ru) == 0 {
            let us = |t: libc::timeval| t.tv_sec as u64 * 1_000_000 + t.tv_usec as u64;
            s.cpu_us = us(ru.ru_utime) + us(ru.ru_stime);
        }
    }
    s
}

/// Workspace renders and new sky frames, so a phase shows what keeps the app drawing.
pub static FRAMES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub static SKY_FRAMES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

struct Log {
    out: PathBuf,
    start: Instant,
    last: Sample,
    last_at: Instant,
    frames: (u64, u64),
}

impl Log {
    fn phase(&mut self, name: &str, extra: &str) {
        let now = sample();
        let frames = (FRAMES.load(std::sync::atomic::Ordering::Relaxed), SKY_FRAMES.load(std::sync::atomic::Ordering::Relaxed));
        let wall = self.last_at.elapsed().as_secs_f64();
        let cpu_ms = now.cpu_us.saturating_sub(self.last.cpu_us) as f64 / 1e3;
        let line = format!(
            "{{\"phase\":\"{name}\",\"t\":{:.2},\"footprint_mb\":{:.1},\"peak_mb\":{:.1},\"cpu_ms\":{cpu_ms:.1},\"cpu_pct\":{:.2},\"wakeups_per_s\":{:.1},\"images_mb\":{:.1},\"images\":{},\"renders_per_s\":{:.1},\"sky_per_s\":{:.1}{extra}}}\n",
            self.start.elapsed().as_secs_f64(),
            now.footprint as f64 / 1048576.0,
            now.peak as f64 / 1048576.0,
            cpu_ms / 10.0 / wall.max(1e-3),
            now.wakeups.saturating_sub(self.last.wakeups) as f64 / wall.max(1e-3),
            crate::image_lru::HELD.load(std::sync::atomic::Ordering::Relaxed) as f64 / 1048576.0,
            crate::image_lru::COUNT.load(std::sync::atomic::Ordering::Relaxed),
            frames.0.saturating_sub(self.frames.0) as f64 / wall.max(1e-3),
            frames.1.saturating_sub(self.frames.1) as f64 / wall.max(1e-3),
        );
        eprint!("bench {line}");
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&self.out) {
            let _ = f.write_all(line.as_bytes());
        }
        self.last = now;
        self.last_at = Instant::now();
        self.frames = frames;
    }
}

fn env_ms(key: &str, default: u64) -> u64 {
    std::env::var(key).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

pub fn run(out: PathBuf, window: AnyWindowHandle, model: Entity<Model>, cx: &mut App) {
    let launched = Instant::now();
    let mut log = Log { out, start: launched, last: sample(), last_at: launched, frames: (0, 0) };
    let visits = env_ms("BIRDSONG_BENCH_VISITS", 300) as usize;
    let idle = env_ms("BIRDSONG_BENCH_IDLE_MS", 30_000);
    cx.spawn(async move |cx| {
        let exec = cx.background_executor().clone();
        let frame = |cx: &mut AsyncApp| {
            let _ = window.update(cx, |_, w, cx| {
                w.refresh();
                w.draw(cx).clear(cx);
            });
        };
        // Launch: until the feed has loaded and a frame has been drawn.
        for _ in 0..400 {
            if model.read_with(cx, |m, _| !m.items.is_empty()) {
                break;
            }
            exec.timer(Duration::from_millis(25)).await;
        }
        frame(cx);
        log.phase("launch", "");
        exec.timer(Duration::from_millis(5_000)).await;
        log.phase("settle", "");

        exec.timer(Duration::from_millis(idle)).await;
        log.phase("idle_before", "");

        // Browse: open conversations one after another, drawing each, across every
        // workspace. This loads threads, avatars and previews the way scrolling would.
        let spaces = model.read_with(cx, |m, _| (0..).take_while(|i| m.spaces.nth(*i).is_some()).count());
        let mut opened = 0usize;
        let mut worst = Duration::ZERO;
        let t = Instant::now();
        'outer: for space in 0..spaces.max(1) {
            model.update(cx, |m, cx| m.show_space_at(space, cx));
            exec.timer(Duration::from_millis(600)).await;
            let ids: Vec<String> = model.read_with(cx, |m, _| m.items.iter().map(|i| i.conversation.id.clone()).collect());
            for id in ids {
                if opened >= visits {
                    break 'outer;
                }
                let one = Instant::now();
                model.update(cx, |m, cx| m.select(&id, cx));
                // Let the thread load off the main thread, then draw it.
                exec.timer(Duration::from_millis(15)).await;
                frame(cx);
                worst = worst.max(one.elapsed());
                opened += 1;
            }
        }
        let took = t.elapsed();
        log.phase(
            "browse",
            &format!(
                ",\"opened\":{opened},\"ms_per_open\":{:.2},\"worst_open_ms\":{:.1}",
                took.as_secs_f64() * 1e3 / opened.max(1) as f64,
                worst.as_secs_f64() * 1e3
            ),
        );

        exec.timer(Duration::from_millis(idle)).await;
        log.phase("idle_after", "");

        // Window closed but app still running (Birdsong keeps syncing in the background).
        let _ = window.update(cx, |_, w, _| w.remove_window());
        exec.timer(Duration::from_millis(idle)).await;
        log.phase("closed", "");
        cx.update(|cx| cx.quit());
    })
    .detach();
}
