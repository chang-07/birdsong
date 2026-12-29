//! Heap and time measurements of the data the model holds, run against a store
//! seeded by `crates/core/examples/perf.rs`:
//!
//! ```sh
//! PERF_DB=/tmp/perf.sqlite cargo run --release -p birdsong-core --example perf
//! PERF_DB=/tmp/perf.sqlite cargo test --release -p birdsong-app footprint -- --ignored --test-threads=1 --nocapture
//! ```
//!
//! A counting global allocator stands in for the system one in this test binary,
//! so "held" is the live heap a structure keeps and "allocs" the allocations made
//! building it. Run these alone (`--test-threads=1`, filtered), or other tests'
//! allocations land in the counts.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

use birdsong_core::{FeedFilter, Store};

use crate::model::THREAD_PAGE;

struct Counting;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static ALLOCS: AtomicU64 = AtomicU64::new(0);

// SAFETY: forwards every call to the system allocator unchanged and only counts.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: same contract as the caller's.
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            LIVE.fetch_add(layout.size(), Relaxed);
            ALLOCS.fetch_add(1, Relaxed);
        }
        p
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: same contract as the caller's.
        unsafe { System.dealloc(ptr, layout) };
        LIVE.fetch_sub(layout.size(), Relaxed);
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: same contract as the caller's.
        let p = unsafe { System.realloc(ptr, layout, new_size) };
        if !p.is_null() {
            LIVE.fetch_add(new_size, Relaxed);
            LIVE.fetch_sub(layout.size(), Relaxed);
            ALLOCS.fetch_add(1, Relaxed);
        }
        p
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

struct Cost {
    median: Duration,
    allocs: u64,
    held: usize,
}

/// Build `f`'s result `runs` times: the median time, and the allocations made
/// and heap still held by one result.
fn measure<T>(runs: usize, mut f: impl FnMut() -> T) -> Cost {
    let mut times = Vec::with_capacity(runs);
    for _ in 0..runs {
        let t = Instant::now();
        drop(std::hint::black_box(f()));
        times.push(t.elapsed());
    }
    times.sort();
    let (live, allocs) = (LIVE.load(Relaxed), ALLOCS.load(Relaxed));
    let kept = f();
    let cost = Cost {
        median: times.get(times.len() / 2).copied().unwrap_or_default(),
        allocs: ALLOCS.load(Relaxed) - allocs,
        held: LIVE.load(Relaxed).saturating_sub(live),
    };
    drop(kept);
    cost
}

fn report(label: &str, c: &Cost) {
    println!(
        "{label:<52} {:>9.3} ms  {:>8} allocs  {:>9.1} KiB held",
        c.median.as_secs_f64() * 1e3,
        c.allocs,
        c.held as f64 / 1024.
    );
}

fn store() -> Option<Store> {
    let Some(path) = std::env::var_os("PERF_DB") else {
        eprintln!("set PERF_DB to a store seeded by crates/core/examples/perf.rs");
        return None;
    };
    Store::open(path).ok()
}

fn sender(m: &birdsong_core::Message) -> (&str, &str, bool) {
    (m.sender_name.as_str(), m.sender_handle.as_str(), m.outbound)
}

#[test]
#[ignore]
fn footprint_feed() {
    let Some(store) = store() else { return };
    use crate::views::View;
    let runs = 20;
    report("feed snapshot, Inbox (unread)", &measure(runs, || crate::model::compute(&store, View::Inbox, FeedFilter::All, None, None, None, crate::model::FEED_PAGE)));
    report("feed snapshot, Chats", &measure(runs, || crate::model::compute(&store, View::Chats, FeedFilter::All, None, None, None, crate::model::FEED_PAGE)));
    report("feed snapshot, Mail", &measure(runs, || crate::model::compute(&store, View::Mail, FeedFilter::All, None, None, None, crate::model::FEED_PAGE)));
}

#[test]
#[ignore]
fn footprint_thread() {
    let Some(store) = store() else { return };
    let id = Store::identifier(&["demo-chat", "t1"]);
    let runs = 20;
    let full = store.conversation(&id).ok().flatten().map(|(_, m)| m.len()).unwrap_or(0);
    println!("conversation {id}: {full} messages, page {THREAD_PAGE}");

    // Opening the conversation: what the model loads and keeps.
    report("open: whole conversation (before)", &measure(runs, || store.conversation(&id)));
    report("open: newest page (after)", &measure(runs, || store.conversation_window(&id, None, THREAD_PAGE)));

    // An engine event touching the open conversation reloads it and compares
    // the result with what is shown.
    let shown_full = store.conversation(&id).ok().flatten();
    let shown_page = store.conversation_window(&id, None, THREAD_PAGE).ok().flatten().map(|p| (p.conversation, p.messages));
    report(
        "engine-event reload + compare (before)",
        &measure(runs, || {
            let next = store.conversation(&id).ok().flatten();
            std::hint::black_box(next != shown_full);
        }),
    );
    let from = shown_page.as_ref().and_then(|(_, m)| m.first()).map(|m| m.id.clone());
    report(
        "engine-event reload + compare (after)",
        &measure(runs, || {
            let next = store.conversation_window(&id, from.as_deref(), THREAD_PAGE).ok().flatten();
            let next = next.map(|p| crate::model::with_older(shown_page.as_ref(), p));
            std::hint::black_box(next != shown_page);
        }),
    );

    // The toolbar picks the three latest faces on every frame.
    let (all, page) = (shown_full.map(|t| t.1).unwrap_or_default(), shown_page.map(|t| t.1).unwrap_or_default());
    report(
        "toolbar faces per frame (before: all, take 3)",
        &measure(200, || crate::mention::people(all.iter().map(sender), usize::MAX).into_iter().take(3).count()),
    );
    report("toolbar faces per frame (after: stop at 3)", &measure(200, || crate::mention::people(page.iter().map(sender), 3).len()));

    // Bubble text the thread view prepares for each message drawn. Scrolling
    // through everything loaded fills it for every loaded message.
    let prepare = |msgs: &[birdsong_core::Message]| {
        let mut cache = crate::bubble::Cache::default();
        for m in msgs {
            cache.get(m);
        }
        cache
    };
    report("bubble cache, every loaded message (before)", &measure(5, || prepare(&all)));
    report("bubble cache, every loaded message (after)", &measure(5, || prepare(&page)));

    // Scrolling all the way back, a page at a time.
    let t = Instant::now();
    let mut loaded = page.clone();
    let mut pages = 0;
    while let Some(first) = loaded.first().map(|m| m.id.clone()) {
        let older = store.messages_before(&id, &first, THREAD_PAGE).unwrap_or_default();
        if older.is_empty() {
            break;
        }
        pages += 1;
        loaded.splice(0..0, older);
    }
    println!(
        "scroll back to the first message: {pages} pages, {:.1} ms in all, {} messages, matches full load: {}",
        t.elapsed().as_secs_f64() * 1e3,
        loaded.len(),
        loaded == all
    );
}
