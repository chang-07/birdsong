//! Where Birdsong keeps its files, and the one-time move from the Swift-era
//! "Omnibox" names.
//!
//! The app and the CLI share this logic. Every migration function takes the
//! directory it works on, so tests run against temp dirs and never see the
//! real `~/Library/Application Support`.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

use rusqlite::{Connection, OpenFlags};

pub const DIR_NAME: &str = "Birdsong";
pub const LEGACY_DIR_NAME: &str = "Omnibox";
pub const DB_NAME: &str = "birdsong.sqlite";
pub const LEGACY_DB_NAME: &str = "omnibox.sqlite";

fn data_root() -> PathBuf {
    dirs::data_dir().unwrap_or_else(|| PathBuf::from("."))
}

fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
}

/// A support folder set by the embedding app at run time. The iPhone app passes
/// a folder inside its own container here, because iOS apps have no
/// `~/Library/Application Support/Birdsong` of their own to share.
static SUPPORT_DIR_OVERRIDE: RwLock<Option<PathBuf>> = RwLock::new(None);

/// Use `dir` as the support folder for the rest of the process. It wins over
/// `BIRDSONG_HOME` and the platform default. The macOS app and the CLI never
/// call it; the iPhone app (through `birdsong-mobile`) does, before it opens the store.
pub fn set_support_dir(dir: PathBuf) {
    if let Ok(mut slot) = SUPPORT_DIR_OVERRIDE.write() {
        *slot = Some(dir);
    }
}

fn override_dir() -> Option<PathBuf> {
    let set = SUPPORT_DIR_OVERRIDE.read().ok().and_then(|slot| slot.clone());
    set.or_else(|| std::env::var("BIRDSONG_HOME").ok().map(PathBuf::from))
}

/// `~/Library/Application Support/Birdsong`, or `BIRDSONG_HOME` when set, or
/// the folder given to `set_support_dir`. On iOS the default is the app
/// container's `Library/Application Support/Birdsong`.
///
/// If the folder has not been moved yet (the first launch after an upgrade has
/// not run, or the move failed), this is still the old `Omnibox` folder, so a
/// process never starts an empty store next to the real one.
pub fn support_dir() -> PathBuf {
    override_dir().unwrap_or_else(|| resolve_support_dir(&data_root()))
}

/// The pre-rename folder, whether or not it still exists. Only for migrations
/// and for code that must find old state.
pub fn legacy_support_dir() -> PathBuf {
    data_root().join(LEGACY_DIR_NAME)
}

pub fn resolve_support_dir(root: &Path) -> PathBuf {
    let new = root.join(DIR_NAME);
    let old = root.join(LEGACY_DIR_NAME);
    if !exists(&new) && exists(&old) { old } else { new }
}

/// The database file inside `dir`: `birdsong.sqlite`, or the old `omnibox.sqlite`
/// when only that exists (the file is renamed by `migrate_database`, which waits
/// while another process has the database open).
pub fn database_in(dir: &Path) -> PathBuf {
    let new = dir.join(DB_NAME);
    let old = dir.join(LEGACY_DB_NAME);
    if !exists(&new) && exists(&old) { old } else { new }
}

pub fn database() -> PathBuf {
    database_in(&support_dir())
}

pub fn config() -> PathBuf {
    support_dir().join("config.json")
}

pub fn media() -> PathBuf {
    support_dir().join("media")
}

pub fn avatars() -> PathBuf {
    support_dir().join("avatars")
}

pub fn link_previews() -> PathBuf {
    support_dir().join("link-previews")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DirMigration {
    /// Nothing to do: already moved, never existed, or `BIRDSONG_HOME` is set.
    Nothing,
    /// `Omnibox` was renamed to `Birdsong` and a symlink left at the old path.
    Moved,
    /// Both folders exist as real directories. Birdsong is used; Omnibox is left alone.
    BothExist,
    /// The rename failed; the old folder stays in use.
    Failed(String),
}

/// Move `<root>/Omnibox` to `<root>/Birdsong` and leave a symlink behind, so an
/// older `omnibox` binary (a stale `~/.local/bin/omnibox`, an MCP server Claude
/// Code already started) keeps finding its data.
///
/// The move is a single `rename`, atomic on one volume. Safe to call from the
/// app and the CLI at the same time: the loser sees the new folder and does nothing.
pub fn migrate_support_dir(root: &Path) -> DirMigration {
    let new = root.join(DIR_NAME);
    let old = root.join(LEGACY_DIR_NAME);
    if exists(&new) {
        return if is_real_dir(&old) { DirMigration::BothExist } else { DirMigration::Nothing };
    }
    // Only a real directory is ours to move. A symlink the user made (say, to an
    // external disk) or a stray file stays where it is and keeps being used.
    if !is_real_dir(&old) {
        return DirMigration::Nothing;
    }
    if let Err(e) = fs::rename(&old, &new) {
        if exists(&new) {
            return DirMigration::Nothing;
        }
        return DirMigration::Failed(format!("could not move {} to {}: {e}", old.display(), new.display()));
    }
    // Relative target, so the link survives the volume being mounted elsewhere.
    match std::os::unix::fs::symlink(DIR_NAME, &old) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => tracing::warn!("moved the data folder but could not leave a link at {}: {e}", old.display()),
    }
    DirMigration::Moved
}

/// `migrate_support_dir` on the real data folder. Does nothing under `BIRDSONG_HOME`,
/// after `set_support_dir`, and on iOS (no Omnibox build ever ran there).
pub fn ensure_migrated() -> DirMigration {
    if cfg!(target_os = "ios") || override_dir().is_some() {
        return DirMigration::Nothing;
    }
    migrate_support_dir(&data_root())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DbMigration {
    /// No `omnibox.sqlite` to rename, or `birdsong.sqlite` already exists.
    Nothing,
    Renamed,
    /// Another process has the database open. Nothing was touched; try again next launch.
    InUse,
    Failed(String),
}

/// Rename `omnibox.sqlite` (and any `-wal`/`-shm`) to `birdsong.sqlite`, but only
/// when this process is the sole user. Call it from the app, holding the
/// single-instance lock, before opening the store.
///
/// "Sole user" is proved, not assumed: an EXCLUSIVE-mode connection cannot be
/// obtained while any other connection (an `omnibox mcp` Claude Code started, a
/// CLI call) holds the database. The lock is kept through the rename. The WAL is
/// checkpointed first, so nothing is left in a sidecar file.
///
/// A symlink `omnibox.sqlite -> birdsong.sqlite` is left behind for older
/// binaries; SQLite names the `-wal` after the real file, so both names share one log.
pub fn migrate_database(dir: &Path) -> DbMigration {
    let old = dir.join(LEGACY_DB_NAME);
    let new = dir.join(DB_NAME);
    if !fs::symlink_metadata(&old).is_ok_and(|m| m.is_file()) || exists(&new) {
        return DbMigration::Nothing;
    }
    match rename_database_exclusively(&old, &new) {
        Ok(true) => {}
        Ok(false) => return DbMigration::InUse,
        Err(e) => return DbMigration::Failed(e),
    }
    for suffix in ["-wal", "-shm"] {
        let (from, to) = (dir.join(format!("{LEGACY_DB_NAME}{suffix}")), dir.join(format!("{DB_NAME}{suffix}")));
        if exists(&from) && !exists(&to) {
            let _ = fs::rename(&from, &to);
        }
    }
    if let Err(e) = std::os::unix::fs::symlink(DB_NAME, &old)
        && e.kind() != io::ErrorKind::AlreadyExists
    {
        tracing::warn!("renamed the database but could not leave a link at {}: {e}", old.display());
    }
    DbMigration::Renamed
}

/// `Ok(false)` means the database is busy.
fn rename_database_exclusively(old: &Path, new: &Path) -> Result<bool, String> {
    let conn = match Connection::open_with_flags(old, OpenFlags::SQLITE_OPEN_READ_WRITE) {
        Ok(c) => c,
        Err(e) if is_busy(&e) => return Ok(false),
        Err(e) => return Err(format!("could not open {}: {e}", old.display())),
    };
    conn.busy_timeout(std::time::Duration::ZERO).map_err(|e| e.to_string())?;
    // The pragma returns a row, so it has to be read, not executed.
    let mode: Result<String, _> = conn.query_row("PRAGMA locking_mode = EXCLUSIVE", [], |r| r.get(0));
    // Reading the schema is what actually takes the lock.
    let locked = mode.and_then(|_| conn.query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get::<_, i64>(0)));
    if let Err(e) = locked {
        return if is_busy(&e) { Ok(false) } else { Err(format!("could not lock {}: {e}", old.display())) };
    }
    // (busy, log frames, checkpointed frames); busy = 1 means it could not finish.
    let checkpoint: Result<(i64, i64, i64), _> =
        conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)));
    match checkpoint {
        Ok((0, _, _)) => {}
        Ok(_) => return Ok(false),
        Err(e) if is_busy(&e) => return Ok(false),
        Err(e) => return Err(format!("could not checkpoint {}: {e}", old.display())),
    }
    fs::rename(old, new).map_err(|e| format!("could not rename {} to {}: {e}", old.display(), new.display()))?;
    drop(conn);
    Ok(true)
}

fn is_busy(e: &rusqlite::Error) -> bool {
    matches!(e.sqlite_error_code(), Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked))
}

/// The same path under the other folder name, if it is inside one of the two
/// support folders. Used to find state keyed by absolute path (the Matrix crypto
/// passphrase's Keychain account) after the folder moved.
pub fn swap_support_dir_name(path: &Path) -> Option<PathBuf> {
    let mut parts: Vec<std::ffi::OsString> = path.iter().map(ToOwned::to_owned).collect();
    let at = parts.iter().position(|p| p == DIR_NAME || p == LEGACY_DIR_NAME)?;
    let swapped = if parts.get(at).is_some_and(|p| p == DIR_NAME) { LEGACY_DIR_NAME } else { DIR_NAME };
    *parts.get_mut(at)? = swapped.into();
    Some(parts.into_iter().collect())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]
    use std::fs;

    use rusqlite::Connection;

    use super::*;

    fn legacy_tree(root: &Path) -> PathBuf {
        let old = root.join(LEGACY_DIR_NAME);
        fs::create_dir_all(old.join("secrets")).unwrap();
        fs::write(old.join("config.json"), b"{\"accounts\":[]}").unwrap();
        fs::write(old.join("secrets/a.imap"), b"pw").unwrap();
        old
    }

    fn make_db(path: &Path) {
        let c = Connection::open(path).unwrap();
        c.query_row("PRAGMA journal_mode = WAL", [], |_| Ok(())).unwrap();
        c.execute_batch("CREATE TABLE t (x INTEGER); INSERT INTO t VALUES (7);").unwrap();
    }

    fn value(path: &Path) -> i64 {
        Connection::open(path).unwrap().query_row("SELECT x FROM t", [], |r| r.get(0)).unwrap()
    }

    #[test]
    fn moves_the_folder_and_leaves_a_link() {
        let root = tempfile::tempdir().unwrap();
        legacy_tree(root.path());
        assert_eq!(migrate_support_dir(root.path()), DirMigration::Moved);
        let (new, old) = (root.path().join("Birdsong"), root.path().join("Omnibox"));
        assert_eq!(fs::read(new.join("secrets/a.imap")).unwrap(), b"pw");
        assert!(fs::symlink_metadata(&old).unwrap().file_type().is_symlink());
        // An older binary going through the old path sees the same files.
        assert_eq!(fs::read(old.join("config.json")).unwrap(), b"{\"accounts\":[]}");
        assert_eq!(resolve_support_dir(root.path()), new);
    }

    #[test]
    fn second_run_and_fresh_install_do_nothing() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(migrate_support_dir(root.path()), DirMigration::Nothing);
        assert!(!root.path().join("Birdsong").exists());
        legacy_tree(root.path());
        assert_eq!(migrate_support_dir(root.path()), DirMigration::Moved);
        assert_eq!(migrate_support_dir(root.path()), DirMigration::Nothing);
    }

    #[test]
    fn never_overwrites_an_existing_new_folder() {
        let root = tempfile::tempdir().unwrap();
        let old = legacy_tree(root.path());
        let new = root.path().join("Birdsong");
        fs::create_dir_all(&new).unwrap();
        fs::write(new.join("config.json"), b"new").unwrap();
        assert_eq!(migrate_support_dir(root.path()), DirMigration::BothExist);
        assert_eq!(fs::read(new.join("config.json")).unwrap(), b"new");
        assert!(old.join("secrets/a.imap").exists());
    }

    #[test]
    fn a_user_symlink_is_left_alone_and_keeps_being_used() {
        let root = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), root.path().join("Omnibox")).unwrap();
        assert_eq!(migrate_support_dir(root.path()), DirMigration::Nothing);
        assert_eq!(resolve_support_dir(root.path()), root.path().join("Omnibox"));
        assert!(!root.path().join("Birdsong").exists());
    }

    #[test]
    fn until_it_is_moved_the_old_folder_stays_in_use() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(resolve_support_dir(root.path()), root.path().join("Birdsong"));
        legacy_tree(root.path());
        assert_eq!(resolve_support_dir(root.path()), root.path().join("Omnibox"));
    }

    #[test]
    fn database_is_renamed_with_its_data_and_old_name_still_works() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("omnibox.sqlite");
        make_db(&old);
        assert_eq!(database_in(dir.path()), old);
        assert_eq!(migrate_database(dir.path()), DbMigration::Renamed);
        let new = dir.path().join("birdsong.sqlite");
        assert_eq!(value(&new), 7);
        assert_eq!(database_in(dir.path()), new);
        // Older binaries open the old name; it must reach the same file and the same log.
        assert!(fs::symlink_metadata(&old).unwrap().file_type().is_symlink());
        let via_old = Connection::open(&old).unwrap();
        via_old.query_row("PRAGMA journal_mode = WAL", [], |_| Ok(())).unwrap();
        via_old.execute("INSERT INTO t VALUES (8)", []).unwrap();
        assert_eq!(value(&new), 7);
        assert!(!dir.path().join("omnibox.sqlite-wal").exists(), "the old name must not grow its own WAL");
        assert_eq!(migrate_database(dir.path()), DbMigration::Nothing);
    }

    #[test]
    fn database_in_use_by_another_connection_is_not_touched() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("omnibox.sqlite");
        make_db(&old);
        let other = Connection::open(&old).unwrap();
        other.query_row("SELECT count(*) FROM t", [], |r| r.get::<_, i64>(0)).unwrap();
        assert_eq!(migrate_database(dir.path()), DbMigration::InUse);
        assert!(old.exists() && !dir.path().join("birdsong.sqlite").exists());
        assert_eq!(database_in(dir.path()), old);
        drop(other);
        assert_eq!(migrate_database(dir.path()), DbMigration::Renamed);
    }

    #[test]
    fn rows_still_in_the_wal_survive_the_rename() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("omnibox.sqlite");
        let c = Connection::open(&old).unwrap();
        c.query_row("PRAGMA journal_mode = WAL", [], |_| Ok(())).unwrap();
        c.execute_batch("PRAGMA wal_autocheckpoint = 0; CREATE TABLE t (x INTEGER); INSERT INTO t VALUES (7);").unwrap();
        // The rows are in the -wal file only. The holder is still connected, so refuse.
        assert_eq!(migrate_database(dir.path()), DbMigration::InUse);
        drop(c);
        assert_eq!(migrate_database(dir.path()), DbMigration::Renamed);
        assert_eq!(value(&dir.path().join("birdsong.sqlite")), 7);
    }

    /// A separate process (the system sqlite3, standing in for an `omnibox mcp` that
    /// Claude Code started) holds the database. In-process connections share lock
    /// state, so this is the case that proves the check works across processes.
    #[test]
    fn database_held_by_another_process_is_not_touched() {
        use std::io::{BufRead, BufReader, Write};
        use std::process::{Command, Stdio};
        if !Path::new("/usr/bin/sqlite3").exists() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("omnibox.sqlite");
        make_db(&old);
        let mut child = Command::new("/usr/bin/sqlite3").arg(&old).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        writeln!(stdin, "SELECT x FROM t;").unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        assert_eq!(line.trim(), "7");
        assert_eq!(migrate_database(dir.path()), DbMigration::InUse);
        assert!(old.exists() && !dir.path().join("birdsong.sqlite").exists());
        drop(stdin);
        child.wait().unwrap();
        assert_eq!(migrate_database(dir.path()), DbMigration::Renamed);
        assert_eq!(value(&dir.path().join("birdsong.sqlite")), 7);
    }

    #[test]
    fn missing_or_already_migrated_database_is_nothing() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(migrate_database(dir.path()), DbMigration::Nothing);
        make_db(&dir.path().join("birdsong.sqlite"));
        assert_eq!(migrate_database(dir.path()), DbMigration::Nothing);
        assert_eq!(database_in(dir.path()), dir.path().join("birdsong.sqlite"));
    }

    #[test]
    fn swapping_the_folder_name_maps_both_ways() {
        let new = Path::new("/Users/x/Library/Application Support/Birdsong/crypto/acct");
        let old = Path::new("/Users/x/Library/Application Support/Omnibox/crypto/acct");
        assert_eq!(swap_support_dir_name(new).as_deref(), Some(old));
        assert_eq!(swap_support_dir_name(old).as_deref(), Some(new));
        assert_eq!(swap_support_dir_name(Path::new("/tmp/elsewhere/crypto")), None);
    }

    #[test]
    fn full_upgrade_in_a_temp_tree() {
        let root = tempfile::tempdir().unwrap();
        let old = legacy_tree(root.path());
        make_db(&old.join("omnibox.sqlite"));
        assert_eq!(migrate_support_dir(root.path()), DirMigration::Moved);
        let dir = resolve_support_dir(root.path());
        assert_eq!(migrate_database(&dir), DbMigration::Renamed);
        assert_eq!(value(&database_in(&dir)), 7);
        // The old path still reaches everything through two links.
        assert_eq!(value(&root.path().join("Omnibox/omnibox.sqlite")), 7);
    }
}
