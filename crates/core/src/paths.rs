use std::path::PathBuf;

pub fn support_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("BIRDSONG_HOME") {
        return PathBuf::from(dir);
    }
    dirs::data_dir().unwrap_or_else(|| PathBuf::from(".")).join("Omnibox")
}

pub fn database() -> PathBuf {
    support_dir().join("omnibox.sqlite")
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
