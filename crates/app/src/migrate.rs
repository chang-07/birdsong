//! One-time moves of state that is keyed by the old names: the Omnibox data
//! folder, the database file, Claude Code's per-folder session history and the
//! preferences saved under the old bundle id.
//!
//! The folder and database moves live in `birdsong_core::paths` (the CLI shares
//! them). This module adds what only the app owns. Every function takes the
//! locations it works on so tests stay inside temp dirs.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use birdsong_core::paths::{self, DbMigration, DirMigration};

/// Bundle id of the Swift-era app. Preferences saved under it are copied forward.
pub const LEGACY_BUNDLE_ID: &str = "com.omnibox.app";

/// First thing at launch, before the single-instance lock (which lives in the data folder).
pub fn before_lock() {
    match paths::ensure_migrated() {
        DirMigration::Moved => tracing::info!("moved the data folder to {}", paths::support_dir().display()),
        DirMigration::BothExist => {
            tracing::warn!("both the Omnibox and Birdsong data folders exist; using Birdsong's");
            record_skipped_old_data(&paths::support_dir(), &paths::legacy_support_dir());
        }
        DirMigration::Failed(why) => tracing::warn!("{why}; continuing with the old folder"),
        DirMigration::Nothing => {}
    }
}

/// After the lock attempt, before the store opens. `instance_lock_held` gates the
/// database rename: the app must be the only user.
pub fn after_lock(instance_lock_held: bool) {
    if instance_lock_held {
        match paths::migrate_database(&paths::support_dir()) {
            DbMigration::Renamed => tracing::info!("renamed the database to {}", paths::DB_NAME),
            DbMigration::InUse => tracing::info!("another process has the database open; keeping its old name until the next launch"),
            DbMigration::Failed(why) => tracing::warn!("{why}; continuing with the old database name"),
            DbMigration::Nothing => {}
        }
    }
    if std::env::var_os("BIRDSONG_HOME").is_none() {
        let claude = std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from).or_else(|| dirs::home_dir().map(|h| h.join(".claude")));
        if let Some(claude) = claude {
            let (old, new) = (paths::legacy_support_dir().join("assistant"), paths::support_dir().join("assistant"));
            match move_claude_history(&claude, &old, &new) {
                Ok(true) => tracing::info!("moved Claude Code's assistant history to the new folder name"),
                Ok(false) => {}
                Err(e) => tracing::warn!("could not move Claude Code's assistant history: {e}"),
            }
        }
    }
    crate::prefs::migrate_from_legacy_bundle();
    crate::prefs::forget_retired();
}

/// Written in the Birdsong folder when an old Omnibox folder was found next to it and
/// left unused. Holds the old folder's path.
const SKIPPED_NOTICE: &str = "old-data-skipped";
/// Written once the user has seen that notice, so it is never raised again.
const SKIPPED_SEEN: &str = "old-data-skipped-seen";

/// Records that the old Omnibox folder was skipped, unless the user already saw the notice.
pub fn record_skipped_old_data(support: &Path, old: &Path) {
    if support.join(SKIPPED_SEEN).exists() || support.join(SKIPPED_NOTICE).exists() {
        return;
    }
    if let Err(e) = birdsong_core::storage::write_private(&support.join(SKIPPED_NOTICE), old.to_string_lossy().as_bytes()) {
        tracing::warn!("could not record the skipped Omnibox folder: {e}");
    }
}

/// For a one-time notice: the old Omnibox folder Birdsong found and did not use, because a
/// Birdsong folder already existed. None when there is nothing to tell or it was dismissed.
#[allow(dead_code)] // For the one-time notice; the UI that shows it is wired up separately.
pub fn skipped_old_data() -> Option<PathBuf> {
    skipped_old_data_in(&paths::support_dir())
}

pub fn skipped_old_data_in(support: &Path) -> Option<PathBuf> {
    if support.join(SKIPPED_SEEN).exists() {
        return None;
    }
    let old = fs::read_to_string(support.join(SKIPPED_NOTICE)).ok()?;
    let old = old.trim();
    (!old.is_empty()).then(|| PathBuf::from(old))
}

/// Call when the user has seen the notice; `skipped_old_data` returns None from then on.
#[allow(dead_code)] // For the one-time notice; the UI that shows it is wired up separately.
pub fn dismiss_skipped_old_data() {
    dismiss_skipped_old_data_in(&paths::support_dir());
}

pub fn dismiss_skipped_old_data_in(support: &Path) {
    if let Err(e) = birdsong_core::storage::write_private(&support.join(SKIPPED_SEEN), b"1") {
        tracing::warn!("could not record that the Omnibox notice was seen: {e}");
    }
    let _ = fs::remove_file(support.join(SKIPPED_NOTICE));
}

/// Claude Code stores a session under `<claude>/projects/<working dir with every
/// non-alphanumeric character turned into "-">`, and `--resume` only looks in the
/// folder for the current working dir. The assistant's working dir sits inside the
/// data folder, so renaming that folder would strand every saved assistant session.
/// Moves the old project folder to the new name unless the new one already exists.
pub fn move_claude_history(claude_dir: &Path, old_workdir: &Path, new_workdir: &Path) -> io::Result<bool> {
    let projects = claude_dir.join("projects");
    let (from, to) = (projects.join(project_key(old_workdir)), projects.join(project_key(new_workdir)));
    if from == to || !from.is_dir() || fs::symlink_metadata(&to).is_ok() {
        return Ok(false);
    }
    fs::rename(&from, &to)?;
    Ok(true)
}

pub fn project_key(workdir: &Path) -> String {
    workdir.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]
    use super::*;

    #[test]
    fn a_skipped_old_folder_is_noticed_once() {
        let tmp = tempfile::tempdir().unwrap();
        let support = tmp.path().join("Birdsong");
        fs::create_dir_all(&support).unwrap();
        let old = tmp.path().join("Omnibox");
        assert_eq!(skipped_old_data_in(&support), None);
        record_skipped_old_data(&support, &old);
        assert_eq!(skipped_old_data_in(&support), Some(old.clone()));
        dismiss_skipped_old_data_in(&support);
        assert_eq!(skipped_old_data_in(&support), None);
        record_skipped_old_data(&support, &old);
        assert_eq!(skipped_old_data_in(&support), None, "never raised again once seen");
    }

    #[test]
    fn project_key_matches_what_claude_code_wrote() {
        let key = project_key(Path::new("/Users/chang/Library/Application Support/Omnibox/assistant"));
        assert_eq!(key, "-Users-chang-Library-Application-Support-Omnibox-assistant");
    }

    #[test]
    fn assistant_sessions_follow_the_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let claude = tmp.path().join(".claude");
        let old = Path::new("/Users/x/Library/Application Support/Omnibox/assistant");
        let new = Path::new("/Users/x/Library/Application Support/Birdsong/assistant");
        let from = claude.join("projects").join(project_key(old));
        fs::create_dir_all(&from).unwrap();
        fs::write(from.join("s-1.jsonl"), b"{}").unwrap();

        assert!(move_claude_history(&claude, old, new).unwrap());
        let to = claude.join("projects").join(project_key(new));
        assert_eq!(fs::read(to.join("s-1.jsonl")).unwrap(), b"{}");
        assert!(!from.exists());
        // Idempotent.
        assert!(!move_claude_history(&claude, old, new).unwrap());
    }

    #[test]
    fn existing_new_history_is_never_replaced() {
        let tmp = tempfile::tempdir().unwrap();
        let claude = tmp.path().join(".claude");
        let old = Path::new("/a/Omnibox/assistant");
        let new = Path::new("/a/Birdsong/assistant");
        for p in [old, new] {
            fs::create_dir_all(claude.join("projects").join(project_key(p))).unwrap();
        }
        fs::write(claude.join("projects").join(project_key(new)).join("keep"), b"1").unwrap();
        assert!(!move_claude_history(&claude, old, new).unwrap());
        assert!(claude.join("projects").join(project_key(old)).is_dir());
        assert!(claude.join("projects").join(project_key(new)).join("keep").exists());
    }

    #[test]
    fn no_claude_history_is_fine() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(!move_claude_history(&tmp.path().join(".claude"), Path::new("/a/Omnibox/assistant"), Path::new("/a/Birdsong/assistant")).unwrap());
    }
}
