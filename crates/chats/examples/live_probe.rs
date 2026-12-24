//! Sends one request to each live chat service with made-up credentials and
//! prints how the connector explains the answer. It needs no account and
//! writes nothing to disk: it checks DNS, TLS, the protocol layer and the
//! error mapping against the real servers.
//!
//!     cargo run -p birdsong-chats --example live_probe

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use birdsong_chats::{googlechat, slack, teams, telegram};

async fn timed<T>(name: &str, f: impl std::future::Future<Output = T>) -> Option<T> {
    match tokio::time::timeout(Duration::from_secs(30), f).await {
        Ok(v) => Some(v),
        Err(_) => {
            println!("{name}: TIMED OUT after 30 s");
            None
        }
    }
}

#[tokio::main]
async fn main() {
    if let Some(r) = timed("slack", slack::verify("xoxp-0000000000-0000000000-0000000000-00000000000000000000000000000000", None)).await {
        match r {
            Ok(ws) => println!("slack: UNEXPECTED success {}", ws.status_line()),
            Err(e) => println!("slack: {}", slack::api::describe(&e)),
        }
    }

    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let app = slack::SlackClient::new("xapp-1-A000-0000-fake");
    if let Some(r) = timed("slack socket", slack::socket::run_once(&app, &tx)).await {
        match r {
            Ok(()) => println!("slack socket: UNEXPECTED success"),
            Err(e) => println!("slack socket: {}", slack::api::describe(&e)),
        }
    }

    let graph = teams::graph::GraphClient::new(Arc::new(teams::graph::StaticToken("not-a-token".into()))).unwrap();
    if let Some(r) = timed("teams", teams::auth::verify(&graph)).await {
        match r {
            Ok(_) => println!("teams: UNEXPECTED success"),
            Err(e) => println!("teams: {e:#}"),
        }
    }

    let api = googlechat::api::Api::new(
        Arc::new(googlechat::api::HttpTransport::new()),
        Arc::new(googlechat::api::StaticToken("not-a-token".into())),
    );
    if let Some(r) = timed("googlechat", api.spaces(1)).await {
        match r {
            Ok(_) => println!("googlechat: UNEXPECTED success"),
            Err(e) => println!("googlechat: {e:#}"),
        }
    }

    let keys = telegram::AppKeys::parse("1", "0123456789abcdef0123456789abcdef").unwrap();
    let login = telegram::Login::start(keys);
    if let Some(r) = timed("telegram", login.request_code("+15555550100")).await {
        match r {
            Ok(p) => println!("telegram: UNEXPECTED code sent to {p}"),
            Err(e) => println!("telegram: {e}"),
        }
    }
}
