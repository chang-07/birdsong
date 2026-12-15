//! Runs the real helper, up to the point where a person would scan a code. Needs the
//! network and a built helper, so it is ignored by default:
//!
//!     bridge/build.sh /tmp/birdsong-bridge
//!     BIRDSONG_BRIDGE_BIN=/tmp/birdsong-bridge cargo test -p birdsong-bridge-client --test live -- --ignored --nocapture
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::print_stdout)]

use birdsong_bridge_client::{Login, NETWORKS, Step};

fn kind(step: &Step) -> &'static str {
    match step {
        Step::Qr { .. } => "qr",
        Step::Code { .. } => "code",
        Step::Pending { .. } => "pending",
        Step::Input { .. } => "input",
        Step::Browser { .. } => "browser",
        Step::Done { .. } => "done",
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the real helper and the internet"]
async fn every_network_reaches_its_first_login_step() {
    let home = tempfile::tempdir().unwrap();
    // Safety: set before anything reads it, and this is the binary's only test.
    unsafe { std::env::set_var("BIRDSONG_HOME", home.path()) };
    let mut bad = Vec::new();
    for network in NETWORKS {
        let flows = match Login::open(network.id, "live-probe").await {
            Ok(login) => {
                let flows = login.flows().await;
                login.cancel().await;
                flows
            }
            Err(e) => Err(e),
        };
        let flows = match flows {
            Ok(f) => f,
            Err(e) => {
                println!("{:<10} UNAVAILABLE {e:#}", network.id);
                if network.id != "telegram" {
                    bad.push(network.id.to_string());
                }
                continue;
            }
        };
        for flow in flows {
            let login = Login::open(network.id, "live-probe").await.unwrap();
            match login.start(&flow.id).await {
                Ok(step) => println!("{:<10} {:<24} {}", network.id, flow.id, kind(&step)),
                Err(e) => {
                    println!("{:<10} {:<24} FAILED {e:#}", network.id, flow.id);
                    bad.push(format!("{}/{}", network.id, flow.id));
                }
            }
            login.cancel().await;
        }
    }
    assert!(!home.path().join("bridges/live-probe").exists(), "a cancelled login leaves nothing behind");
    assert!(bad.is_empty(), "failed: {bad:?}");
}
