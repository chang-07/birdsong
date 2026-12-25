//! On-disk hygiene for the support directory: private permissions, cache
//! eviction, per-account cleanup and the single-instance lock.
//!
//! Every function takes the support directory as an argument so tests can run
//! against a temp dir and never touch real data.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use sha1::{Digest, Sha1};

pub const MEDIA_CAP: u64 = 500 * 1024 * 1024;
pub const AVATAR_CAP: u64 = 100 * 1024 * 1024;
pub const PREVIEW_CAP: u64 = 50 * 1024 * 1024;
pub const THUMB_CAP: u64 = 256 * 1024 * 1024;
pub const AVATAR_THUMB_CAP: u64 = 32 * 1024 * 1024;
/// Images re-encoded to JPEG because the original format could not be drawn.
pub const CONVERTED_CAP: u64 = 200 * 1024 * 1024;
pub const PREVIEW_THUMB_CAP: u64 = 64 * 1024 * 1024;

/// Every cache folder upkeep trims: (folder under the support dir, byte cap, names
/// never deleted). Each cap counts only the files directly inside its folder, so
/// every folder that holds files needs its own entry.
pub const CACHES: [(&str, u64, &[&str]); 7] = [
    ("media", MEDIA_CAP, &[]),
    ("avatars", AVATAR_CAP, &[AVATAR_INDEX]),
    ("link-previews", PREVIEW_CAP, &[]),
    // Thumbnails and conversions are made from the files above and remade on demand.
    ("media/thumbs", THUMB_CAP, &[]),
    ("media/converted", CONVERTED_CAP, &[]),
    ("avatars/thumbs", AVATAR_THUMB_CAP, &[]),
    ("link-previews/thumbs", PREVIEW_THUMB_CAP, &[]),
];

/// Bytes in the cache folders, folder by folder, as upkeep counts them.
pub fn cache_sizes(support: &Path) -> Vec<(&'static str, u64)> {
    CACHES.iter().map(|(dir, _, _)| (*dir, dir_bytes(&support.join(dir)))).collect()
}

fn dir_bytes(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else { return 0 };
    entries.flatten().filter_map(|e| fs::symlink_metadata(e.path()).ok()).filter(|m| m.is_file()).map(|m| m.len()).sum()
}

/// Directories Birdsong owns inside the support dir, created 0700 on startup.
const CACHE_DIRS: [&str; 4] = ["media", "avatars", "requests", "link-previews"];
/// Other directories that may exist and must be private when they do.
const OTHER_DIRS: [&str; 3] = ["secrets", "crypto", "assistant"];
/// Top-level files that must be 0600 (the SQLite sidecars appear and vanish).
const PRIVATE_FILES: [&str; 13] = [
    "birdsong.sqlite",
    "birdsong.sqlite-wal",
    "birdsong.sqlite-shm",
    "omnibox.sqlite",
    "omnibox.sqlite-wal",
    "omnibox.sqlite-shm",
    "config.json",
    "crypto.log",
    "oauth-clients.json",
    "oauth-refresh.lock",
    "birdsong.lock",
    "calendars.json",
    "onboarded",
];
/// `avatars/` also holds the handle -> URL index written by the Matrix crate.
const AVATAR_INDEX: &str = "sources.json";
const MAX_DEPTH: usize = 12;

fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    let current = fs::metadata(path)?.permissions().mode() & 0o7777;
    if current == mode { Ok(()) } else { fs::set_permissions(path, fs::Permissions::from_mode(mode)) }
}

/// Create `path` (and parents) and make sure it is 0700.
pub fn ensure_private_dir(path: &Path) -> io::Result<()> {
    fs::DirBuilder::new().recursive(true).mode(0o700).create(path)?;
    set_mode(path, 0o700)
}

/// Write `data` to `path` atomically; the file is 0600 from creation.
pub fn write_private(path: &Path, data: &[u8]) -> io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4().simple()));
    let result = (|| {
        let mut f = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

fn walk_private(dir: &Path, depth: usize, first_error: &mut Option<io::Error>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else { continue };
        let result = if meta.is_dir() {
            let r = set_mode(&path, 0o700);
            if depth < MAX_DEPTH {
                walk_private(&path, depth + 1, first_error);
            }
            r
        } else if meta.is_file() {
            set_mode(&path, 0o600)
        } else {
            Ok(())
        };
        if let Err(e) = result
            && first_error.is_none()
        {
            *first_error = Some(e);
        }
    }
}

/// Make the support dir 0700 and everything Birdsong keeps in it owner-only:
/// the database and its -wal/-shm, the config, the caches and the crypto stores.
/// Keeps going after an error and reports the first one.
pub fn harden(support: &Path) -> io::Result<()> {
    ensure_private_dir(support)?;
    let mut first: Option<io::Error> = None;
    for d in CACHE_DIRS {
        if let Err(e) = ensure_private_dir(&support.join(d))
            && first.is_none()
        {
            first = Some(e);
        }
    }
    for d in CACHE_DIRS.iter().chain(OTHER_DIRS.iter()) {
        let dir = support.join(d);
        if fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) {
            if let Err(e) = set_mode(&dir, 0o700)
                && first.is_none()
            {
                first = Some(e);
            }
            walk_private(&dir, 0, &mut first);
        }
    }
    for f in PRIVATE_FILES {
        let path = support.join(f);
        if fs::symlink_metadata(&path).is_ok_and(|m| m.is_file())
            && let Err(e) = set_mode(&path, 0o600)
            && first.is_none()
        {
            first = Some(e);
        }
    }
    sweep_stale_tmp(&support.join("secrets"));
    first.map_or(Ok(()), Err)
}

/// Remove `*.tmp` files a crashed `secrets::set` left behind (older than an hour,
/// so a write in flight is never touched).
fn sweep_stale_tmp(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    let cutoff = SystemTime::now().checked_sub(Duration::from_secs(3600));
    for entry in entries.flatten() {
        let path = entry.path();
        let stale = path.extension().is_some_and(|e| e == "tmp")
            && entry.metadata().ok().filter(|m| m.is_file()).and_then(|m| m.modified().ok()).zip(cutoff).is_some_and(|(t, c)| t < c);
        if stale {
            let _ = fs::remove_file(&path);
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Evicted {
    pub files: usize,
    pub bytes: u64,
}

/// Delete the least recently modified regular files directly inside `dir` until
/// it is at most `cap` bytes. Names in `keep` are never deleted.
pub fn evict_lru(dir: &Path, cap: u64, keep: &[&str]) -> Evicted {
    let Ok(entries) = fs::read_dir(dir) else { return Evicted::default() };
    let mut files: Vec<(SystemTime, String, PathBuf, u64)> = Vec::new();
    let mut total: u64 = 0;
    for entry in entries.flatten() {
        let Ok(meta) = fs::symlink_metadata(entry.path()) else { continue };
        if !meta.is_file() {
            continue;
        }
        total += meta.len();
        let name = entry.file_name().to_string_lossy().into_owned();
        if keep.contains(&name.as_str()) {
            continue;
        }
        files.push((meta.modified().unwrap_or(SystemTime::UNIX_EPOCH), name, entry.path(), meta.len()));
    }
    files.sort();
    let mut out = Evicted::default();
    for (_, _, path, len) in files {
        if total <= cap {
            break;
        }
        if fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(len);
            out.files += 1;
            out.bytes += len;
        }
    }
    out
}

/// Startup and daily upkeep: tighten permissions, then trim the caches.
pub fn maintain(support: &Path) -> Evicted {
    if let Err(e) = harden(support) {
        tracing::warn!("could not tighten permissions in {}: {e}", support.display());
    }
    let mut all = Evicted::default();
    for (dir, cap, keep) in CACHES {
        let e = evict_lru(&support.join(dir), cap, keep);
        all.files += e.files;
        all.bytes += e.bytes;
    }
    if all.files > 0 {
        tracing::info!("cache cleanup removed {} files ({} bytes)", all.files, all.bytes);
    }
    all
}

/// An account id is used as a directory name, so it must be one plain component.
pub fn valid_component(id: &str) -> bool {
    !id.is_empty() && id != "." && id != ".." && !id.contains(['/', '\\', '\0'])
}

/// Delete `<support>/crypto/<account_id>`. Refuses ids that could leave the crypto
/// directory and never follows a symlink. Returns whether anything was removed.
pub fn remove_crypto_dir(support: &Path, account_id: &str) -> io::Result<bool> {
    if !valid_component(account_id) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("unsafe account id {account_id:?}")));
    }
    let root = support.join("crypto");
    let target = root.join(account_id);
    let Ok(meta) = fs::symlink_metadata(&target) else { return Ok(false) };
    if meta.file_type().is_symlink() {
        fs::remove_file(&target)?;
        return Ok(true);
    }
    if !fs::canonicalize(&target)?.starts_with(fs::canonicalize(&root)?) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "crypto path escapes the support directory"));
    }
    fs::remove_dir_all(&target)?;
    Ok(true)
}

fn url_hash(url: &str) -> String {
    hex::encode(Sha1::digest(url.as_bytes()))
}

/// Delete cache files named after the SHA-1 of one of `urls` (`<hash>` or
/// `<hash>.<ext>`), the scheme media/ and avatars/ both use.
fn remove_cached(dir: &Path, urls: &[String]) -> usize {
    let hashes: HashSet<String> = urls.iter().map(|u| url_hash(u)).collect();
    if hashes.is_empty() {
        return 0;
    }
    let Ok(entries) = fs::read_dir(dir) else { return 0 };
    let mut removed = 0;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let stem = name.split('.').next().unwrap_or_default();
        if hashes.contains(stem) && fs::symlink_metadata(entry.path()).is_ok_and(|m| m.is_file()) && fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// What a removed account left on disk, gathered from the store before its rows go.
#[derive(Debug, Default, Clone)]
pub struct AccountFootprint {
    pub media_urls: Vec<String>,
    pub sender_handles: Vec<String>,
}

/// Best effort: delete an account's crypto store, cached media and cached avatars.
/// Failures are logged, never fatal. Caches are shared by URL hash, so another
/// account that cached the same URL just downloads it again.
pub fn purge_account(support: &Path, account_id: &str, footprint: &AccountFootprint) {
    match remove_crypto_dir(support, account_id) {
        Ok(_) => {}
        Err(e) => tracing::warn!("could not remove crypto store for {account_id}: {e}"),
    }
    remove_cached(&support.join("media"), &footprint.media_urls);
    let avatar_urls: Vec<String> = fs::read(support.join("avatars").join(AVATAR_INDEX))
        .ok()
        .and_then(|d| serde_json::from_slice::<HashMap<String, String>>(&d).ok())
        .map(|index| footprint.sender_handles.iter().filter_map(|h| index.get(h).cloned()).collect())
        .unwrap_or_default();
    remove_cached(&support.join("avatars"), &avatar_urls);
}

/// Held for the life of the process; dropping it releases the lock.
#[derive(Debug)]
pub struct InstanceLock {
    _file: fs::File,
}

/// Take the single-instance lock (`<support>/birdsong.lock`). `Ok(None)` means
/// another Birdsong already holds it.
pub fn acquire_instance_lock(support: &Path) -> io::Result<Option<InstanceLock>> {
    use std::os::unix::fs::OpenOptionsExt;
    ensure_private_dir(support)?;
    let file = fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).mode(0o600).open(support.join("birdsong.lock"))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(InstanceLock { _file: file })),
        Err(fs::TryLockError::WouldBlock) => Ok(None),
        Err(fs::TryLockError::Error(e)) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]
    use super::*;
    use ::core::prelude::v1::test;
    use std::time::Duration;

    fn mode(p: &Path) -> u32 {
        fs::metadata(p).unwrap().permissions().mode() & 0o7777
    }

    fn file_at(path: &Path, size: usize, age_secs: u64) {
        fs::write(path, vec![7u8; size]).unwrap();
        let t = SystemTime::now() - Duration::from_secs(age_secs);
        fs::File::options().write(true).open(path).unwrap().set_modified(t).unwrap();
    }

    #[test]
    fn harden_makes_everything_private() {
        let tmp = tempfile::tempdir().unwrap();
        let support = tmp.path().join("support");
        fs::create_dir_all(support.join("crypto/acct/deep")).unwrap();
        fs::create_dir_all(support.join("secrets")).unwrap();
        fs::create_dir_all(support.join("media")).unwrap();
        fs::set_permissions(&support, fs::Permissions::from_mode(0o755)).unwrap();
        for f in ["omnibox.sqlite", "omnibox.sqlite-wal", "omnibox.sqlite-shm", "config.json", "crypto.log", "media/a.png", "crypto/acct/deep/db", "secrets/k"] {
            fs::write(support.join(f), b"x").unwrap();
            fs::set_permissions(support.join(f), fs::Permissions::from_mode(0o644)).unwrap();
        }
        fs::set_permissions(support.join("crypto/acct/deep"), fs::Permissions::from_mode(0o755)).unwrap();

        harden(&support).unwrap();

        assert_eq!(mode(&support), 0o700);
        for d in ["media", "avatars", "requests", "link-previews", "secrets", "crypto/acct/deep"] {
            assert_eq!(mode(&support.join(d)), 0o700, "{d}");
        }
        for f in ["omnibox.sqlite", "omnibox.sqlite-wal", "omnibox.sqlite-shm", "config.json", "crypto.log", "media/a.png", "crypto/acct/deep/db", "secrets/k"] {
            assert_eq!(mode(&support.join(f)), 0o600, "{f}");
        }
    }

    #[test]
    fn write_private_is_0600_and_leaves_no_tmp_on_failure() {
        let tmp = tempfile::tempdir().unwrap();
        let ok = tmp.path().join("k");
        write_private(&ok, b"v").unwrap();
        assert_eq!(mode(&ok), 0o600);
        assert_eq!(fs::read(&ok).unwrap(), b"v");

        let blocked = tmp.path().join("dir");
        fs::create_dir(&blocked).unwrap();
        assert!(write_private(&blocked, b"v").is_err());
        let leftovers: Vec<_> = fs::read_dir(tmp.path()).unwrap().flatten().filter(|e| e.path().extension().is_some_and(|x| x == "tmp")).collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[test]
    fn eviction_removes_oldest_first_and_spares_the_index() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        file_at(&d.join("oldest"), 100, 3000);
        file_at(&d.join("middle"), 100, 2000);
        file_at(&d.join("newest"), 100, 1000);
        file_at(&d.join(AVATAR_INDEX), 100, 9000);

        let out = evict_lru(d, 250, &[AVATAR_INDEX]);
        assert_eq!(out, Evicted { files: 2, bytes: 200 });
        assert!(!d.join("oldest").exists());
        assert!(!d.join("middle").exists());
        assert!(d.join("newest").exists());
        assert!(d.join(AVATAR_INDEX).exists());

        assert_eq!(evict_lru(d, 10_000, &[]), Evicted::default());
        assert_eq!(evict_lru(&d.join("missing"), 0, &[]), Evicted::default());
    }

    #[test]
    fn maintain_trims_caches_under_their_caps() {
        let tmp = tempfile::tempdir().unwrap();
        let support = tmp.path();
        fs::create_dir_all(support.join("link-previews")).unwrap();
        file_at(&support.join("link-previews/a"), 10, 100);
        assert_eq!(maintain(support), Evicted::default());
        assert_eq!(mode(&support.join("link-previews")), 0o700);
    }

    #[test]
    fn converted_images_and_preview_thumbs_are_counted_and_trimmed() {
        let tmp = tempfile::tempdir().unwrap();
        let support = tmp.path();
        for d in ["media/converted", "link-previews/thumbs"] {
            fs::create_dir_all(support.join(d)).unwrap();
        }
        file_at(&support.join("media/converted/a.jpg"), 100, 10);
        file_at(&support.join("link-previews/thumbs/b.png"), 50, 10);
        let sizes: HashMap<_, _> = cache_sizes(support).into_iter().collect();
        assert_eq!(sizes.get("media/converted"), Some(&100));
        assert_eq!(sizes.get("link-previews/thumbs"), Some(&50));
        assert_eq!(sizes.get("media"), Some(&0), "a folder counts only its own files");

        // Both folders are on the list upkeep trims.
        let trimmed: Vec<&str> = CACHES.iter().map(|(d, _, _)| *d).collect();
        assert!(trimmed.contains(&"media/converted") && trimmed.contains(&"link-previews/thumbs"));
        assert_eq!(evict_lru(&support.join("media/converted"), 0, &[]), Evicted { files: 1, bytes: 100 });
    }

    #[test]
    fn crypto_dir_removal_rejects_traversal() {
        let tmp = tempfile::tempdir().unwrap();
        let support = tmp.path().join("support");
        fs::create_dir_all(support.join("crypto/acct")).unwrap();
        fs::write(support.join("crypto/acct/store"), b"x").unwrap();
        fs::write(support.join("config.json"), b"{}").unwrap();
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&outside).unwrap();

        for bad in ["..", ".", "", "../outside", "../../outside", "a/b", "/etc", "a\\b", "x\0y"] {
            assert!(remove_crypto_dir(&support, bad).is_err(), "{bad:?}");
        }
        assert!(support.join("config.json").exists());
        assert!(outside.exists());

        // A symlink planted as the account dir is unlinked, not followed.
        std::os::unix::fs::symlink(&outside, support.join("crypto/linked")).unwrap();
        fs::write(outside.join("keep"), b"x").unwrap();
        assert!(remove_crypto_dir(&support, "linked").unwrap());
        assert!(outside.join("keep").exists());

        assert!(remove_crypto_dir(&support, "acct").unwrap());
        assert!(!support.join("crypto/acct").exists());
        assert!(!remove_crypto_dir(&support, "acct").unwrap());
    }

    #[test]
    fn purge_removes_crypto_media_and_avatars_for_the_account_only() {
        let tmp = tempfile::tempdir().unwrap();
        let support = tmp.path();
        for d in ["crypto/a", "crypto/b", "media", "avatars"] {
            fs::create_dir_all(support.join(d)).unwrap();
        }
        let mine = "mxc://srv/mine";
        let theirs = "mxc://srv/theirs";
        fs::write(support.join("media").join(format!("{}.png", url_hash(mine))), b"x").unwrap();
        fs::write(support.join("media").join(format!("{}.png", url_hash(theirs))), b"x").unwrap();
        let (face_a, face_b) = ("https://srv/a.png", "https://srv/b.png");
        fs::write(support.join("avatars").join(url_hash(face_a)), b"x").unwrap();
        fs::write(support.join("avatars").join(url_hash(face_b)), b"x").unwrap();
        fs::write(support.join("avatars").join(AVATAR_INDEX), format!(r#"{{"@a:srv":"{face_a}","@b:srv":"{face_b}"}}"#)).unwrap();

        purge_account(support, "a", &AccountFootprint { media_urls: vec![mine.into()], sender_handles: vec!["@a:srv".into()] });

        assert!(!support.join("crypto/a").exists());
        assert!(support.join("crypto/b").exists());
        assert!(!support.join("media").join(format!("{}.png", url_hash(mine))).exists());
        assert!(support.join("media").join(format!("{}.png", url_hash(theirs))).exists());
        assert!(!support.join("avatars").join(url_hash(face_a)).exists());
        assert!(support.join("avatars").join(url_hash(face_b)).exists());
        assert!(support.join("avatars").join(AVATAR_INDEX).exists());
    }

    #[test]
    fn second_instance_is_refused_until_the_first_exits() {
        let tmp = tempfile::tempdir().unwrap();
        let support = tmp.path().join("s");
        let first = acquire_instance_lock(&support).unwrap();
        assert!(first.is_some());
        assert_eq!(mode(&support), 0o700);
        assert!(acquire_instance_lock(&support).unwrap().is_none());
        drop(first);
        assert!(acquire_instance_lock(&support).unwrap().is_some());
    }
}
