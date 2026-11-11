use std::path::{Path, PathBuf};

use crate::error::Res;

pub fn directory(data_dir: &Path) -> PathBuf {
    data_dir.join("requests")
}

pub fn enqueue(ids: &[String], data_dir: &Path) -> Res<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let dir = directory(data_dir);
    std::fs::create_dir_all(&dir)?;
    let data = serde_json::to_vec(ids)?;
    let tmp = dir.join(format!(".{}.tmp", uuid::Uuid::new_v4().to_string().to_uppercase()));
    std::fs::write(&tmp, data)?;
    std::fs::rename(&tmp, dir.join(format!("read-{}.json", uuid::Uuid::new_v4().to_string().to_uppercase())))?;
    Ok(())
}
