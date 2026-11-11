#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]
mod common;
use common::*;

#[test]
#[ignore]
fn dump_fixture() {
    let home = std::path::PathBuf::from(std::env::var("FIXTURE_HOME").unwrap());
    let now = chrono::Utc::now().timestamp_millis();
    build_all(&home, now, 9);
}

#[test]
#[ignore]
fn tls_smoke() {
    let mut c = birdsong_cli::net::LineConnection::open("imap.gmail.com", 993, true).unwrap();
    println!("greeting: {}", c.read_line().unwrap());
    let r = birdsong_cli::http::request("GET", "https://www.googleapis.com/calendar/v3/users/me/calendarList", &[], None, std::time::Duration::from_secs(20)).unwrap();
    println!("https status {} body {}", r.status, String::from_utf8_lossy(&r.body).chars().take(80).collect::<String>());
    let bad = birdsong_cli::net::LineConnection::open("expired.badssl.com", 443, true);
    println!("expired cert: {:?}", bad.err());
}
