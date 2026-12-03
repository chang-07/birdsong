#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]
//! The CLI moves a pre-rename data folder on first run. Everything happens under
//! a temp HOME; the real ~/Library is never read.
mod common;
use common::*;

#[test]
fn cli_moves_an_omnibox_folder_and_keeps_working() {
    let env = Env::new();
    let (code, before, _) = env.cli(&["accounts"]);
    assert_eq!(code, 0);

    // Rebuild what a pre-rename install looks like on disk.
    let birdsong = support(env.home.path());
    let root = birdsong.parent().unwrap().to_path_buf();
    let omnibox = root.join("Omnibox");
    std::fs::rename(&birdsong, &omnibox).unwrap();
    for suffix in ["", "-wal", "-shm"] {
        let from = omnibox.join(format!("birdsong.sqlite{suffix}"));
        if from.exists() {
            std::fs::rename(&from, omnibox.join(format!("omnibox.sqlite{suffix}"))).unwrap();
        }
    }

    let (code, after, err) = env.cli(&["accounts"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(after, before, "same data after the move");
    assert!(root.join("Birdsong/config.json").exists() || root.join("Birdsong").is_dir());
    assert!(std::fs::symlink_metadata(&omnibox).unwrap().file_type().is_symlink(), "a link is left at the old path");
    // The CLI never renames the database: it can't know it is the only user.
    assert!(root.join("Birdsong/omnibox.sqlite").is_file());
    assert!(!root.join("Birdsong/birdsong.sqlite").exists());

    // A second run changes nothing.
    let (code, again, _) = env.cli(&["accounts"]);
    assert_eq!(code, 0);
    assert_eq!(again, before);
}

#[test]
fn a_fresh_home_gets_the_new_names_and_no_old_folder() {
    let home = tempfile::tempdir().unwrap();
    let env = Env { home, beeper_port: 9, imap_port: 9 };
    let (code, out, err) = env.cli(&["outbox"]);
    assert_eq!(code, 0, "{err}\n{out}");
    let root = support(env.home.path()).parent().unwrap().to_path_buf();
    assert!(root.join("Birdsong/birdsong.sqlite").is_file());
    assert!(!root.join("Omnibox").exists());
}

#[test]
fn mcp_reports_the_birdsong_server_name() {
    let env = Env::new();
    let replies = env.mcp(&[serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}})]);
    assert_eq!(replies[0]["result"]["serverInfo"]["name"], "birdsong");
}
