#![allow(clippy::unwrap_used)]
use std::time::Instant;
use birdsong_core::*;

fn main() {
    let path = std::env::args().nth(1).unwrap();
    let t = Instant::now();
    let s = Store::open(&path).unwrap();
    println!("open {:?}", t.elapsed());
    let t = Instant::now();
    let feed = s.feed(&FeedQuery { limit: 500, ..Default::default() }).unwrap();
    println!("feed {} rows {:?}", feed.len(), t.elapsed());
    let t = Instant::now();
    let feed = s.feed(&FeedQuery { limit: 500, ..Default::default() }).unwrap();
    println!("feed warm {} rows {:?}", feed.len(), t.elapsed());
    if let Some(f) = feed.first() {
        let t = Instant::now();
        let c = s.conversation(&f.conversation.id).unwrap().unwrap();
        println!("conversation {} msgs {:?}", c.1.len(), t.elapsed());
    }
    for q in ["meeting", "invoice", "the"] {
        let t = Instant::now();
        let hits = s.search(q, 60).unwrap();
        println!("search {} hits {:?}", hits.len(), t.elapsed());
    }
    let t = Instant::now();
    println!("counts {:?} {:?}", s.counts().unwrap(), t.elapsed());
}
