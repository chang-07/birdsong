use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use parking_lot::Mutex;
use sha1::{Digest, Sha1};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    pub url: String,
    pub bearer: Option<String>,
}

#[derive(Default)]
struct State {
    sources: HashMap<String, Source>,
    images: HashMap<String, Arc<Vec<u8>>>,
    in_flight: HashSet<String>,
}

type Listener = Arc<dyn Fn() + Send + Sync>;

pub struct AvatarDirectory {
    cache_dir: PathBuf,
    state: Mutex<State>,
    generation: AtomicU64,
    listener: Mutex<Option<Listener>>,
}

static SHARED: LazyLock<Arc<AvatarDirectory>> = LazyLock::new(|| Arc::new(AvatarDirectory::new(birdsong_core::paths::avatars())));

pub fn looks_like_image(data: &[u8]) -> bool {
    let starts = |p: &[u8]| data.starts_with(p);
    starts(&[0xFF, 0xD8, 0xFF])
        || starts(b"\x89PNG\r\n\x1a\n")
        || starts(b"GIF87a")
        || starts(b"GIF89a")
        || starts(b"II*\0")
        || starts(b"MM\0*")
        || starts(b"BM")
        || (starts(b"RIFF") && data.get(8..12) == Some(b"WEBP"))
        || data.get(4..8) == Some(b"ftyp")
}

pub fn cache_key(url: &str) -> String {
    hex::encode(Sha1::digest(url.as_bytes()))
}

impl AvatarDirectory {
    pub fn shared() -> Arc<Self> {
        SHARED.clone()
    }

    pub fn new(cache_dir: PathBuf) -> Self {
        let _ = std::fs::create_dir_all(&cache_dir);
        Self { cache_dir, state: Mutex::new(State::default()), generation: AtomicU64::new(0), listener: Mutex::new(None) }
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Relaxed)
    }

    /// Called (from any thread) after the generation changes, so a UI can redraw on
    /// demand instead of polling `generation`.
    pub fn set_listener(&self, f: impl Fn() + Send + Sync + 'static) {
        *self.listener.lock() = Some(Arc::new(f));
    }

    fn bump(&self) {
        self.generation.fetch_add(1, Ordering::Relaxed);
        let listener = self.listener.lock().clone();
        if let Some(f) = listener {
            f();
        }
    }

    pub fn register_image(&self, handle: &str, data: Vec<u8>) {
        if !looks_like_image(&data) {
            return;
        }
        let mut st = self.state.lock();
        if st.images.contains_key(handle) {
            return;
        }
        st.images.insert(handle.to_string(), Arc::new(data));
        drop(st);
        self.bump();
    }

    pub fn register_source(self: &Arc<Self>, handle: &str, url: &str, bearer: Option<&str>) {
        let source = Source { url: url.to_string(), bearer: bearer.map(str::to_string) };
        {
            let mut st = self.state.lock();
            if st.sources.get(handle) == Some(&source) {
                return;
            }
            st.sources.insert(handle.to_string(), source);
            st.images.remove(handle);
        }
        self.ensure_loaded(handle);
    }

    pub fn image(&self, handle: &str) -> Option<Arc<Vec<u8>>> {
        self.state.lock().images.get(handle).cloned()
    }

    pub fn cache_file(&self, url: &str) -> PathBuf {
        self.cache_dir.join(cache_key(url))
    }

    pub fn ensure_loaded(self: &Arc<Self>, handle: &str) {
        let source = {
            let st = self.state.lock();
            if st.images.contains_key(handle) || st.in_flight.contains(handle) {
                return;
            }
            match st.sources.get(handle) {
                Some(s) => s.clone(),
                None => return,
            }
        };
        if let Ok(u) = url::Url::parse(&source.url)
            && u.scheme() == "file"
        {
            if let Ok(path) = u.to_file_path()
                && let Ok(data) = std::fs::read(path)
            {
                self.store(handle, data);
            }
            return;
        }
        let file = self.cache_file(&source.url);
        if let Ok(data) = std::fs::read(&file)
            && looks_like_image(&data)
        {
            self.store(handle, data);
            return;
        }
        let Ok(rt) = tokio::runtime::Handle::try_current() else { return };
        self.state.lock().in_flight.insert(handle.to_string());
        let this = self.clone();
        let handle = handle.to_string();
        rt.spawn(async move {
            let fetched = fetch(&source).await;
            this.state.lock().in_flight.remove(&handle);
            if let Some(data) = fetched {
                let _ = std::fs::write(&file, &data);
                this.store(&handle, data);
            }
        });
    }

    fn store(&self, handle: &str, data: Vec<u8>) {
        if !looks_like_image(&data) {
            return;
        }
        self.state.lock().images.insert(handle.to_string(), Arc::new(data));
        self.bump();
    }
}

async fn fetch(source: &Source) -> Option<Vec<u8>> {
    let client = reqwest::Client::builder().timeout(Duration::from_secs(20)).build().ok()?;
    let mut req = client.get(&source.url);
    if let Some(b) = &source.bearer {
        req = req.bearer_auth(b);
    }
    let resp = req.send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let data = resp.bytes().await.ok()?.to_vec();
    looks_like_image(&data).then_some(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jpeg() -> Vec<u8> {
        let mut v = vec![0xFF, 0xD8, 0xFF, 0xE0];
        v.extend(std::iter::repeat_n(1u8, 80));
        v
    }

    #[test]
    fn cache_key_is_sha1_of_url() {
        assert_eq!(cache_key("abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(cache_key(""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
    }

    #[test]
    fn register_image_keeps_first_and_rejects_garbage() {
        let dir = tempfile::tempdir().unwrap();
        let d = AvatarDirectory::new(dir.path().to_path_buf());
        d.register_image("h", b"not an image".to_vec());
        assert!(d.image("h").is_none());
        d.register_image("h", jpeg());
        let mut other = jpeg();
        other.push(9);
        d.register_image("h", other);
        assert_eq!(d.image("h").unwrap().len(), 84);
        assert!(d.generation() >= 1);
    }

    #[test]
    fn loads_file_urls_and_disk_cache() {
        let dir = tempfile::tempdir().unwrap();
        let d = Arc::new(AvatarDirectory::new(dir.path().join("cache")));
        let pic = dir.path().join("pic.jpg");
        std::fs::write(&pic, jpeg()).unwrap();
        let file_url = url::Url::from_file_path(&pic).unwrap().to_string();
        d.register_source("a", &file_url, None);
        assert!(d.image("a").is_some());

        let remote = "https://avatars.invalid/b";
        std::fs::write(d.cache_file(remote), jpeg()).unwrap();
        d.register_source("b", remote, Some("tok"));
        assert!(d.image("b").is_some());

        d.register_source("c", "https://avatars.invalid/c", None);
        assert!(d.image("c").is_none());
    }
}
