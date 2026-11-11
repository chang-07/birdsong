use std::collections::HashMap;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags};

pub fn normalize_handle(handle: &str) -> String {
    if handle.contains('@') {
        return handle.to_lowercase();
    }
    let digits: Vec<char> = handle.chars().filter(|c| c.is_numeric()).collect();
    let skip = digits.len().saturating_sub(10);
    digits.into_iter().skip(skip).collect()
}

#[derive(Debug, Clone, Default)]
pub struct ContactBook {
    pub names: HashMap<String, String>,
    pub photos: HashMap<String, Vec<u8>>,
}

impl ContactBook {
    pub fn from_names(names: HashMap<String, String>) -> Self {
        Self { names, photos: HashMap::new() }
    }

    pub fn default_root() -> PathBuf {
        dirs::home_dir().unwrap_or_default().join("Library/Application Support/AddressBook/Sources")
    }

    pub fn load(root: &Path) -> Self {
        let mut book = Self::default();
        let Ok(entries) = std::fs::read_dir(root) else { return book };
        for entry in entries.flatten() {
            let file = entry.path().join("AddressBook-v22.abcddb");
            if let Ok(db) = Connection::open_with_flags(&file, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX) {
                book.absorb(&db);
            }
        }
        book
    }

    fn absorb(&mut self, db: &Connection) {
        const QUERIES: [&str; 2] = [
            "SELECT IFNULL(r.ZFIRSTNAME,''), IFNULL(r.ZLASTNAME,''), IFNULL(r.ZORGANIZATION,''), p.ZFULLNUMBER, r.ZTHUMBNAILIMAGEDATA FROM ZABCDPHONENUMBER p JOIN ZABCDRECORD r ON r.Z_PK = p.ZOWNER",
            "SELECT IFNULL(r.ZFIRSTNAME,''), IFNULL(r.ZLASTNAME,''), IFNULL(r.ZORGANIZATION,''), e.ZADDRESS, r.ZTHUMBNAILIMAGEDATA FROM ZABCDEMAILADDRESS e JOIN ZABCDRECORD r ON r.Z_PK = e.ZOWNER",
        ];
        for q in QUERIES {
            let Ok(mut stmt) = db.prepare(q) else { continue };
            let Ok(mut rows) = stmt.query([]) else { continue };
            while let Ok(Some(row)) = rows.next() {
                let first = crate::sql::text(row, 0);
                let last = crate::sql::text(row, 1);
                let org = crate::sql::text(row, 2);
                let full = [first, last].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ");
                let name = if full.is_empty() { org } else { full };
                let key = normalize_handle(&crate::sql::text(row, 3));
                if key.is_empty() {
                    continue;
                }
                if !name.is_empty() {
                    self.names.entry(key.clone()).or_insert(name);
                }
                if !self.photos.contains_key(&key)
                    && let Some(mut img) = crate::sql::blob(row, 4)
                    && img.len() > 64
                {
                    if img.first() == Some(&0x01) {
                        img.remove(0);
                    }
                    self.photos.insert(key, img);
                }
            }
        }
    }

    pub fn name(&self, handle: &str) -> String {
        self.names.get(&normalize_handle(handle)).cloned().unwrap_or_else(|| handle.to_string())
    }

    pub fn photo(&self, handle: &str) -> Option<&[u8]> {
        self.photos.get(&normalize_handle(handle)).map(Vec::as_slice)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_like_swift() {
        assert_eq!(normalize_handle("+1 (555) 010-2030"), "5550102030");
        assert_eq!(normalize_handle("+44 7700 900123"), "7700900123");
        assert_eq!(normalize_handle("12345"), "12345");
        assert_eq!(normalize_handle("Someone@Example.COM"), "someone@example.com");
        assert_eq!(normalize_handle("shortcode"), "");
    }

    fn fixture_book(dir: &Path) {
        let src = dir.join("ABC-123");
        std::fs::create_dir_all(&src).unwrap();
        let db = Connection::open(src.join("AddressBook-v22.abcddb")).unwrap();
        db.execute_batch(
            "CREATE TABLE ZABCDRECORD (Z_PK INTEGER PRIMARY KEY, ZFIRSTNAME TEXT, ZLASTNAME TEXT, ZORGANIZATION TEXT, ZTHUMBNAILIMAGEDATA BLOB);
             CREATE TABLE ZABCDPHONENUMBER (Z_PK INTEGER PRIMARY KEY, ZOWNER INTEGER, ZFULLNUMBER TEXT);
             CREATE TABLE ZABCDEMAILADDRESS (Z_PK INTEGER PRIMARY KEY, ZOWNER INTEGER, ZADDRESS TEXT);
             INSERT INTO ZABCDRECORD VALUES (1, 'Test', 'Person', NULL, NULL);
             INSERT INTO ZABCDRECORD VALUES (2, NULL, NULL, 'Acme Fixtures', NULL);
             INSERT INTO ZABCDRECORD VALUES (3, NULL, NULL, NULL, NULL);
             INSERT INTO ZABCDPHONENUMBER VALUES (1, 1, '(555) 010-0001');
             INSERT INTO ZABCDPHONENUMBER VALUES (2, 2, NULL);
             INSERT INTO ZABCDEMAILADDRESS VALUES (1, 2, 'Hello@Acme.example');
             INSERT INTO ZABCDEMAILADDRESS VALUES (2, 3, 'nobody@acme.example');",
        )
        .unwrap();
        let mut img = vec![0x01u8];
        img.extend_from_slice(&[0xFF, 0xD8, 0xFF]);
        img.extend(std::iter::repeat_n(7u8, 100));
        db.execute("UPDATE ZABCDRECORD SET ZTHUMBNAILIMAGEDATA = ?1 WHERE Z_PK = 1", [img]).unwrap();
        db.execute("UPDATE ZABCDRECORD SET ZTHUMBNAILIMAGEDATA = ?1 WHERE Z_PK = 2", [vec![1u8; 10]]).unwrap();
    }

    #[test]
    fn reads_address_book() {
        let dir = tempfile::tempdir().unwrap();
        fixture_book(dir.path());
        std::fs::create_dir_all(dir.path().join("empty-source")).unwrap();
        let book = ContactBook::load(dir.path());
        assert_eq!(book.name("+1 555 010 0001"), "Test Person");
        assert_eq!(book.name("hello@acme.example"), "Acme Fixtures");
        assert_eq!(book.name("nobody@acme.example"), "nobody@acme.example");
        let photo = book.photo("5550100001").unwrap();
        assert_eq!(photo.first(), Some(&0xFF));
        assert_eq!(photo.len(), 103);
        assert!(book.photo("hello@acme.example").is_none());
    }

    #[test]
    fn missing_root_is_empty() {
        let book = ContactBook::load(Path::new("/nonexistent/birdsong-test"));
        assert!(book.names.is_empty());
    }
}
