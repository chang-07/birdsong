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
/// Renders of the conversation list, which is a cached view.
pub static LIST_FRAMES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// When each workspace frame was rendered, while the scroll stretch records them.
static RECORDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static FRAME_TIMES: std::sync::Mutex<Vec<Instant>> = std::sync::Mutex::new(Vec::new());

/// Called at the top of `Workspace::render`.
pub fn mark_frame() {
    FRAMES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if RECORDING.load(std::sync::atomic::Ordering::Relaxed)
        && let Ok(mut times) = FRAME_TIMES.lock()
    {
        times.push(Instant::now());
    }
}

/// Frame-interval statistics for the scroll phase: how many frames came, the median
/// and tail intervals, and how many intervals were over 1.5x the median (a refresh
/// missed because no drawable or no main-thread time was free).
fn interval_stats(times: &[Instant]) -> String {
    let pairs = || times.windows(2).filter_map(|w| if let [a, b] = w { Some((*a, *b)) } else { None });
    let mut gaps: Vec<f64> = pairs().map(|(a, b)| (b - a).as_secs_f64() * 1e3).collect();
    let (Some(first), Some(last)) = (times.first(), times.last()) else { return ",\"frames\":0".into() };
    if gaps.is_empty() {
        return ",\"frames\":0".into();
    }
    gaps.sort_by(f64::total_cmp);
    let at = |q: f64| gaps.get(((gaps.len() - 1) as f64 * q).round() as usize).copied().unwrap_or_default();
    let median = at(0.5);
    let missed = gaps.iter().filter(|g| **g > median * 1.5).count();
    let span = (*last - *first).as_secs_f64();
    let long: Vec<String> = pairs()
        .filter(|(a, b)| (*b - *a).as_millis() > 50)
        .map(|(a, b)| format!("[{:.0},{:.0}]", (a - *first).as_secs_f64() * 1e3, (b - a).as_secs_f64() * 1e3))
        .collect();
    format!(
        ",\"frames\":{},\"fps\":{:.1},\"median_ms\":{median:.2},\"p95_ms\":{:.2},\"p99_ms\":{:.2},\"max_ms\":{:.1},\"missed\":{missed},\"missed_pct\":{:.2},\"long_gaps_at_ms\":[{}]",
        times.len(),
        (times.len() - 1) as f64 / span.max(1e-3),
        at(0.95),
        at(0.99),
        at(1.0),
        100.0 * missed as f64 / gaps.len() as f64,
        long.join(","),
    )
}

struct Log {
    out: PathBuf,
    start: Instant,
    last: Sample,
    last_at: Instant,
    frames: (u64, u64, u64),
}

impl Log {
    fn phase(&mut self, name: &str, extra: &str) {
        let now = sample();
        let frames = (
            FRAMES.load(std::sync::atomic::Ordering::Relaxed),
            SKY_FRAMES.load(std::sync::atomic::Ordering::Relaxed),
            LIST_FRAMES.load(std::sync::atomic::Ordering::Relaxed),
        );
        let wall = self.last_at.elapsed().as_secs_f64();
        let cpu_ms = now.cpu_us.saturating_sub(self.last.cpu_us) as f64 / 1e3;
        let line = format!(
            "{{\"phase\":\"{name}\",\"t\":{:.2},\"footprint_mb\":{:.1},\"peak_mb\":{:.1},\"cpu_ms\":{cpu_ms:.1},\"cpu_pct\":{:.2},\"wakeups_per_s\":{:.1},\"images_mb\":{:.1},\"images\":{},\"renders_per_s\":{:.1},\"sky_per_s\":{:.1},\"list_renders_per_s\":{:.1}{extra}}}\n",
            self.start.elapsed().as_secs_f64(),
            now.footprint as f64 / 1048576.0,
            now.peak as f64 / 1048576.0,
            cpu_ms / 10.0 / wall.max(1e-3),
            now.wakeups.saturating_sub(self.last.wakeups) as f64 / wall.max(1e-3),
            crate::image_lru::HELD.load(std::sync::atomic::Ordering::Relaxed) as f64 / 1048576.0,
            crate::image_lru::COUNT.load(std::sync::atomic::Ordering::Relaxed),
            frames.0.saturating_sub(self.frames.0) as f64 / wall.max(1e-3),
            frames.1.saturating_sub(self.frames.1) as f64 / wall.max(1e-3),
            frames.2.saturating_sub(self.frames.2) as f64 / wall.max(1e-3),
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

pub fn run(out: PathBuf, window: AnyWindowHandle, model: Entity<Model>, view: Entity<crate::workspace::Workspace>, cx: &mut App) {
    let launched = Instant::now();
    let mut log = Log { out, start: launched, last: sample(), last_at: launched, frames: (0, 0, 0) };
    let visits = env_ms("BIRDSONG_BENCH_VISITS", 300) as usize;
    let cycles = env_ms("BIRDSONG_BENCH_CYCLES", 1).max(1);
    let idle = env_ms("BIRDSONG_BENCH_IDLE_MS", 30_000);
    let scroll = env_ms("BIRDSONG_BENCH_SCROLL_MS", 0);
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
        // BIRDSONG_BENCH_FOCUS_COMPOSER=1 puts the caret in the composer, as when Chang
        // was typing, so the idle phases include its blink.
        // BIRDSONG_BENCH_HOME=1 opens the assistant home screen, sky and all, so the
        // settle and idle_before phases measure it.
        if std::env::var_os("BIRDSONG_BENCH_HOME").is_some() {
            cx.update(|cx| crate::assistant::new_ask(&model, cx));
        }
        if std::env::var_os("BIRDSONG_BENCH_FOCUS_COMPOSER").is_some() {
            let _ = window.update(cx, |_, w, cx| view.update(cx, |ws, cx| ws.bench_focus_composer(w, cx)));
        }
        exec.timer(Duration::from_millis(5_000)).await;
        log.phase("settle", "");

        exec.timer(Duration::from_millis(idle)).await;
        log.phase("idle_before", "");

        // Browse: open conversations one after another, drawing each, across every
        // workspace. This loads threads, avatars and previews the way scrolling would.
        let spaces = model.read_with(cx, |m, _| (0..).take_while(|i| m.spaces.nth(*i).is_some()).count());
        // BIRDSONG_BENCH_CYCLES=<n> repeats the browse pass n times, logging each but the
        // last as a "cycle" phase, to see whether memory levels off or keeps climbing.
        for cycle in 0..cycles {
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
                if cycle + 1 == cycles { "browse" } else { "cycle" },
                &format!(
                    ",\"opened\":{opened},\"ms_per_open\":{:.2},\"worst_open_ms\":{:.1}",
                    took.as_secs_f64() * 1e3 / opened.max(1) as f64,
                    worst.as_secs_f64() * 1e3
                ),
            );
        }

        // Scroll (opt-in): scroll the open thread the way a fast trackpad flick does,
        // an event every 8 ms, reversing every 2 s, and let the display link pace
        // the frames. Logs the intervals between rendered frames.
        if scroll > 0 {
            exec.timer(Duration::from_millis(1_000)).await;
            log.phase("pre_scroll", "");
            if let Ok(mut times) = FRAME_TIMES.lock() {
                times.clear();
            }
            RECORDING.store(true, std::sync::atomic::Ordering::Relaxed);
            let t = Instant::now();
            let thread_len = |cx: &mut AsyncApp| model.read_with(cx, |m, _| m.thread.as_ref().map_or(0, |(_, msgs)| msgs.len()));
            let mut len = thread_len(cx);
            let mut grew = vec![format!("[0,{len}]")];
            while t.elapsed() < Duration::from_millis(scroll) {
                let now = thread_len(cx);
                if now != len {
                    len = now;
                    grew.push(format!("[{},{len}]", t.elapsed().as_millis()));
                }
                let up = (t.elapsed().as_millis() / 2_000).is_multiple_of(2);
                view.update(cx, |w, cx| w.bench_scroll(px(if up { -14. } else { 14. }), cx));
                exec.timer(Duration::from_millis(8)).await;
            }
            RECORDING.store(false, std::sync::atomic::Ordering::Relaxed);
            let times = FRAME_TIMES.lock().map(|mut t| std::mem::take(&mut *t)).unwrap_or_default();
            log.phase("scroll", &format!("{},\"thread_len_at_ms\":[{}]", interval_stats(&times), grew.join(",")));
        }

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
