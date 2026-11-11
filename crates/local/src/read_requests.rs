use std::collections::HashSet;
use std::path::{Path, PathBuf};

pub fn directory(data_dir: &Path) -> PathBuf {
    data_dir.join("requests")
}

fn upper_uuid() -> String {
    uuid::Uuid::new_v4().hyphenated().to_string().to_uppercase()
}

pub fn enqueue(conversation_ids: &[String], data_dir: &Path) -> anyhow::Result<()> {
    if conversation_ids.is_empty() {
        return Ok(());
    }
    let dir = directory(data_dir);
    std::fs::create_dir_all(&dir)?;
    let data = serde_json::to_vec(conversation_ids)?;
    let tmp = dir.join(format!(".{}.tmp", upper_uuid()));
    std::fs::write(&tmp, data)?;
    std::fs::rename(&tmp, dir.join(format!("read-{}.json", upper_uuid())))?;
    Ok(())
}

pub fn drain(data_dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(directory(data_dir)) else { return Vec::new() };
    let mut ids = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("read-") || path.extension().is_none_or(|e| e != "json") {
            continue;
        }
        if let Ok(data) = std::fs::read(&path)
            && let Ok(list) = serde_json::from_slice::<Vec<String>>(&data)
        {
            ids.extend(list);
        }
        let _ = std::fs::remove_file(&path);
    }
    let mut seen = HashSet::new();
    ids.retain(|id| seen.insert(id.clone()));
    ids
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_dedupes_and_cleans_up() {
        let dir = tempfile::tempdir().unwrap();
        assert!(drain(dir.path()).is_empty());
        enqueue(&[], dir.path()).unwrap();
        assert!(!directory(dir.path()).exists());
        enqueue(&["a".into(), "b".into()], dir.path()).unwrap();
        enqueue(&["b".into(), "c".into()], dir.path()).unwrap();
        let files: Vec<_> = std::fs::read_dir(directory(dir.path())).unwrap().flatten().collect();
        assert_eq!(files.len(), 2);
        assert!(files.iter().all(|f| f.file_name().to_string_lossy().starts_with("read-")));
        let mut got = drain(dir.path());
        got.sort();
        assert_eq!(got, ["a", "b", "c"]);
        assert!(drain(dir.path()).is_empty());
    }

    #[test]
    fn corrupt_files_are_removed_and_others_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let req = directory(dir.path());
        std::fs::create_dir_all(&req).unwrap();
        std::fs::write(req.join("read-bad.json"), b"{nope").unwrap();
        std::fs::write(req.join(".pending.tmp"), b"[\"x\"]").unwrap();
        std::fs::write(req.join("other.json"), b"[\"y\"]").unwrap();
        std::fs::write(req.join("read-swift.json"), br#"["conv\/1"]"#).unwrap();
        assert_eq!(drain(dir.path()), ["conv/1"]);
        assert!(!req.join("read-bad.json").exists());
        assert!(req.join(".pending.tmp").exists());
        assert!(req.join("other.json").exists());
    }
}
