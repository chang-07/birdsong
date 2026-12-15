//! What an app without the helper program does. Its own file, since the helper's path is
//! an environment variable.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::sync::Arc;

use birdsong_bridge_client::{Login, available, connector};
use birdsong_core::{AccountConfig, ConnectorState, Engine, EngineEvent, Store};

#[tokio::test]
async fn a_missing_helper_is_a_clear_error() {
    let home = tempfile::tempdir().unwrap();
    unsafe {
        std::env::set_var("BIRDSONG_HOME", home.path());
        std::env::set_var("BIRDSONG_BRIDGE_BIN", home.path().join("nothing"));
    }
    assert!(!available());
    let Err(e) = Login::open("signal", "s").await else { panic!("opened") };
    assert!(e.to_string().contains("no chat network helper"), "{e}");

    let config: AccountConfig = serde_json::from_str(r#"{"id":"s","kind":"bridge","label":"Signal","address":"me","network":"signal"}"#).unwrap();
    let (engine, mut events) = Engine::new(Arc::new(Store::in_memory().unwrap()), tokio::runtime::Handle::current(), Box::new(connector));
    engine.add_and_start(&config).unwrap();
    assert_eq!(engine.store.accounts().unwrap().first().unwrap().color_hex, "#3A76F0");
    loop {
        if let EngineEvent::Status { state: ConnectorState::Error, detail, .. } = events.recv().await.unwrap() {
            assert!(detail.unwrap().contains("can't connect to Signal"));
            break;
        }
    }
    assert!(!home.path().join("bridges").exists());

    let unknown: AccountConfig = serde_json::from_str(r#"{"id":"s","kind":"bridge","label":"S","address":"me","network":"icq"}"#).unwrap();
    assert!(connector(&unknown).is_err());
}
