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

/// The last 9 digits of a normalized phone key, or `None` for an email or a
/// short code. A national number is often 9 digits after a trunk `0` or a
/// country code (`06 12 34 56 78` and `+33 6 12 34 56 78`), so its 10-digit key
/// differs by the leading digit while the last 9 match.
pub fn phone_suffix(key: &str) -> Option<&str> {
    if key.len() < 9 || !key.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    key.get(key.len() - 9..)
}

#[derive(Debug, Clone, Default)]
pub struct ContactBook {
    pub names: HashMap<String, String>,
    pub photos: HashMap<String, Vec<u8>>,
    /// Last 9 digits of each phone key to that key, for numbers written with a
    /// different prefix (see `phone_suffix`).
    by_suffix: HashMap<String, String>,
}

impl ContactBook {
    pub fn from_names(names: HashMap<String, String>) -> Self {
        let mut book = Self { names, ..Self::default() };
        book.index();
        book
    }

    fn index(&mut self) {
        for key in self.names.keys().chain(self.photos.keys()) {
            if let Some(suffix) = phone_suffix(key) {
                self.by_suffix.entry(suffix.to_string()).or_insert_with(|| key.clone());
            }
        }
    }

    /// The key a handle is stored under: its own, or the phone key sharing its last 9 digits.
    fn key(&self, handle: &str) -> String {
        let key = normalize_handle(handle);
        if self.names.contains_key(&key) || self.photos.contains_key(&key) {
            return key;
        }
        phone_suffix(&key).and_then(|s| self.by_suffix.get(s)).cloned().unwrap_or(key)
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
        book.index();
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
        self.names.get(&self.key(handle)).cloned().unwrap_or_else(|| handle.to_string())
    }

    pub fn photo(&self, handle: &str) -> Option<&[u8]> {
        self.photos.get(&self.key(handle)).map(Vec::as_slice)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn nine_digit_national_numbers_match_with_or_without_prefix() {
        let mut names = HashMap::new();
        names.insert(normalize_handle("06 12 34 56 78"), "Test Paris".to_string());
        names.insert(normalize_handle("612 345 679"), "Test Nine".to_string());
        names.insert(normalize_handle("+1 (555) 010-2030"), "Test US".to_string());
        let book = ContactBook::from_names(names);
        assert_eq!(book.name("+33612345678"), "Test Paris");
        assert_eq!(book.name("0033 6 12 34 56 79"), "Test Nine");
        assert_eq!(book.name("+1 555 010 2030"), "Test US");
        assert_eq!(book.name("+44 7700 900123"), "+44 7700 900123", "no match stays the handle");
        assert_eq!(book.name("12345"), "12345", "short codes never match by suffix");
        assert_eq!(phone_suffix("someone@example.com"), None);
    }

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
