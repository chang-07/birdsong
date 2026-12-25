use std::cell::OnceCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use birdsong_core::Attachment;
use rusqlite::types::{ToSql, ValueRef};
use rusqlite::{Connection, OpenFlags, Row};

use crate::error::{CliError, Res, sqlite_message};
use crate::matcher;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IMessageChat {
    pub guid: String,
    pub identifier: String,
    pub title: String,
    pub service: String,
    pub participants: Vec<String>,
    pub last_activity: i64,
    pub unread: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IMessageItem {
    pub row_id: i64,
    pub guid: String,
    pub chat_guid: String,
    pub sender: String,
    pub sender_name: String,
    pub date: i64,
    pub text: String,
    pub from_me: bool,
    pub read: bool,
    pub attachments: Vec<Attachment>,
}

pub fn home() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"))
}

pub struct IMessageReader {
    path: PathBuf,
    contacts: OnceCell<HashMap<String, String>>,
}

impl Default for IMessageReader {
    fn default() -> Self {
        Self::new(Self::default_path(), None)
    }
}

fn col_text(r: &Row, i: usize) -> String {
    match r.get_ref(i) {
        Ok(ValueRef::Text(b)) | Ok(ValueRef::Blob(b)) => String::from_utf8_lossy(b).into_owned(),
        Ok(ValueRef::Integer(n)) => n.to_string(),
        Ok(ValueRef::Real(f)) => f.to_string(),
        _ => String::new(),
    }
}

fn col_i64(r: &Row, i: usize) -> i64 {
    match r.get_ref(i) {
        Ok(ValueRef::Integer(n)) => n,
        Ok(ValueRef::Real(f)) => f as i64,
        Ok(ValueRef::Text(b)) => String::from_utf8_lossy(b).trim().parse().unwrap_or(0),
        _ => 0,
    }
}

fn col_blob(r: &Row, i: usize) -> Option<Vec<u8>> {
    match r.get_ref(i) {
        Ok(ValueRef::Blob(b)) | Ok(ValueRef::Text(b)) => Some(b.to_vec()),
        _ => None,
    }
}

fn rows<T>(db: &Connection, sql: &str, bind: &[&dyn ToSql], mut each: impl FnMut(&Row) -> Option<T>) -> Res<Vec<T>> {
    let wrap = |e: rusqlite::Error| CliError(format!("messages query failed: {}", sqlite_message(&e)));
    let mut stmt = db.prepare(sql).map_err(wrap)?;
    let mut q = stmt.query(bind).map_err(wrap)?;
    let mut out = vec![];
    while let Ok(Some(r)) = q.next() {
        if let Some(v) = each(r) {
            out.push(v);
        }
    }
    Ok(out)
}

pub fn apple_date(raw: i64) -> i64 {
    let seconds = if raw > 1_000_000_000_000 { raw as f64 / 1_000_000_000.0 } else { raw as f64 };
    ((seconds + 978_307_200.0) * 1000.0) as i64
}

fn clean_body(s: &str) -> String {
    s.replace('\u{FFFC}', "").trim().to_string()
}

impl IMessageReader {
    pub fn default_path() -> PathBuf {
        home().join("Library/Messages/chat.db")
    }

    pub fn new(path: PathBuf, contacts: Option<HashMap<String, String>>) -> Self {
        let cell = OnceCell::new();
        if let Some(c) = contacts {
            let _ = cell.set(c);
        }
        Self { path, contacts: cell }
    }

    pub fn has_access() -> bool {
        std::fs::File::open(Self::default_path()).is_ok()
    }

    fn open(&self) -> Res<Connection> {
        let db = Connection::open_with_flags(&self.path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)
            .map_err(|e| CliError(format!("cannot read Messages database ({}); grant Full Disk Access", sqlite_message(&e))))?;
        let _ = db.busy_timeout(std::time::Duration::from_millis(3000));
        Ok(db)
    }

    pub fn chats(&self, limit: i64) -> Res<Vec<IMessageChat>> {
        let names = self.contact_names();
        let db = self.open()?;
        Self::chats_where(&db, names, "1", &[], limit)
    }

    fn chats_where(db: &Connection, names: &HashMap<String, String>, filter: &str, bind: &[&dyn ToSql], limit: i64) -> Res<Vec<IMessageChat>> {
        let sql = format!(
            "SELECT c.ROWID, c.guid, c.chat_identifier, IFNULL(c.display_name,''), IFNULL(c.service_name,''),
                   MAX(m.date), SUM(CASE WHEN m.is_read = 0 AND m.is_from_me = 0 THEN 1 ELSE 0 END)
            FROM chat c
            JOIN chat_message_join cmj ON cmj.chat_id = c.ROWID
            JOIN message m ON m.ROWID = cmj.message_id
            WHERE {filter}
            GROUP BY c.ROWID ORDER BY MAX(m.date) DESC LIMIT ?"
        );
        let mut params: Vec<&dyn ToSql> = bind.to_vec();
        params.push(&limit);
        let raw = rows(db, &sql, &params, |r| {
            Some((col_i64(r, 0), col_text(r, 1), col_text(r, 2), col_text(r, 3), col_text(r, 4), col_i64(r, 5), col_i64(r, 6)))
        })?;
        let mut handles = Self::handles_for(db, raw.iter().map(|r| r.0))?;
        Ok(raw
            .into_iter()
            .map(|(rowid, guid, ident, display, service, date, unread)| {
                let handles = handles.remove(&rowid).unwrap_or_default();
                IMessageChat {
                    title: chat_title(display, &ident, &handles, names),
                    guid,
                    identifier: ident,
                    service,
                    participants: handles,
                    last_activity: apple_date(date),
                    unread,
                }
            })
            .collect())
    }

    fn handles_for(db: &Connection, chats: impl Iterator<Item = i64>) -> Res<HashMap<i64, Vec<String>>> {
        let ids: Vec<String> = chats.map(|c| c.to_string()).collect();
        let mut out: HashMap<i64, Vec<String>> = HashMap::new();
        if ids.is_empty() {
            return Ok(out);
        }
        let sql = format!(
            "SELECT chj.chat_id, h.id FROM chat_handle_join chj JOIN handle h ON h.ROWID = chj.handle_id WHERE chj.chat_id IN ({})",
            ids.join(",")
        );
        for (chat, handle) in rows(db, &sql, &[], |r| Some((col_i64(r, 0), col_text(r, 1))))? {
            out.entry(chat).or_default().push(handle);
        }
        Ok(out)
    }

    pub fn titles(&self, guids: &[String]) -> Res<HashMap<String, String>> {
        if guids.is_empty() {
            return Ok(HashMap::new());
        }
        let names = self.contact_names();
        let db = self.open()?;
        let sql = format!(
            "SELECT ROWID, guid, chat_identifier, IFNULL(display_name,'') FROM chat WHERE guid IN ({})",
            vec!["?"; guids.len()].join(",")
        );
        let bind: Vec<&dyn ToSql> = guids.iter().map(|g| g as &dyn ToSql).collect();
        let raw = rows(&db, &sql, &bind, |r| Some((col_i64(r, 0), col_text(r, 1), col_text(r, 2), col_text(r, 3))))?;
        let mut handles = Self::handles_for(&db, raw.iter().map(|r| r.0))?;
        Ok(raw
            .into_iter()
            .map(|(rowid, guid, ident, display)| {
                let hs = handles.remove(&rowid).unwrap_or_default();
                (guid, chat_title(display, &ident, &hs, names))
            })
            .collect())
    }

    pub fn latest_snippets(&self, guids: &[String]) -> Res<HashMap<String, String>> {
        if guids.is_empty() {
            return Ok(HashMap::new());
        }
        let names = self.contact_names();
        let db = self.open()?;
        let newest = if has_column(&db, "chat_message_join", "message_date") { "cmj.message_date DESC" } else { "m.date DESC" };
        let sql = format!(
            "SELECT latest.guid, m.ROWID, IFNULL(m.text,''), m.attributedBody, m.is_from_me, IFNULL(h.id,''),
                    m.cache_has_attachments AND EXISTS(SELECT 1 FROM message_attachment_join maj JOIN attachment a ON a.ROWID = maj.attachment_id
                                                       WHERE maj.message_id = m.ROWID)
             FROM (SELECT c.guid AS guid,
                          (SELECT cmj.message_id FROM chat_message_join cmj JOIN message m ON m.ROWID = cmj.message_id
                           WHERE cmj.chat_id = c.ROWID AND m.associated_message_type = 0 ORDER BY {newest} LIMIT 1) AS mid
                   FROM chat c WHERE c.guid IN ({})) AS latest
             JOIN message m ON m.ROWID = latest.mid
             LEFT JOIN handle h ON h.ROWID = m.handle_id",
            vec!["?"; guids.len()].join(",")
        );
        let bind: Vec<&dyn ToSql> = guids.iter().map(|g| g as &dyn ToSql).collect();
        let found = rows(&db, &sql, &bind, |r| {
            let text = col_text(r, 2);
            let body = if text.is_empty() { col_blob(r, 3).as_deref().and_then(decode_attributed_body).unwrap_or_default() } else { text };
            let body = clean_body(&body);
            let has_files = col_i64(r, 6) != 0;
            if body.is_empty() && !has_files {
                return None;
            }
            let who = if col_i64(r, 4) != 0 { "me".to_string() } else { name_for(&col_text(r, 5), names) };
            Some((col_text(r, 0), format!("{who}: {}", if body.is_empty() { "[attachment]" } else { &body })))
        })?;
        Ok(found.into_iter().collect())
    }

    pub fn messages(&self, chat_guid: &str, limit: i64, after_row_id: i64) -> Res<Vec<IMessageItem>> {
        let names = self.contact_names();
        let db = self.open()?;
        let sql = "SELECT m.ROWID, m.guid, IFNULL(m.text,''), m.attributedBody, m.date, m.is_from_me, m.is_read,
                   IFNULL(h.id,''), m.cache_has_attachments
            FROM chat c
            JOIN chat_message_join cmj ON cmj.chat_id = c.ROWID
            JOIN message m ON m.ROWID = cmj.message_id
            LEFT JOIN handle h ON h.ROWID = m.handle_id
            WHERE c.guid = ? AND m.ROWID > ? AND m.associated_message_type = 0
            ORDER BY m.date DESC LIMIT ?";
        let pending = rows(&db, sql, &[&chat_guid, &after_row_id, &limit], |r| {
            Some((
                col_i64(r, 0),
                col_text(r, 1),
                col_text(r, 2),
                col_blob(r, 3),
                col_i64(r, 4),
                col_i64(r, 5) != 0,
                col_i64(r, 6) != 0,
                col_text(r, 7),
                col_i64(r, 8) != 0,
            ))
        })?;
        let home = home().to_string_lossy().into_owned();
        let mut out = vec![];
        for (rowid, guid, text, blob, date, from_me, read, handle, has_files) in pending.into_iter().rev() {
            let mut files = vec![];
            if has_files {
                files = rows(
                    &db,
                    "SELECT IFNULL(a.transfer_name, a.filename), IFNULL(a.mime_type,''), a.total_bytes, IFNULL(a.filename,'')
                     FROM message_attachment_join maj JOIN attachment a ON a.ROWID = maj.attachment_id
                     WHERE maj.message_id = ?",
                    &[&rowid],
                    |r| {
                        let raw = col_text(r, 3);
                        let local = match raw.strip_prefix('~') {
                            Some(rest) => format!("{home}{rest}"),
                            None => raw,
                        };
                        Some(Attachment {
                            filename: col_text(r, 0),
                            mime_type: col_text(r, 1),
                            size: col_i64(r, 2),
                            url: if local.is_empty() { None } else { Some(file_url(&local)) },
                            key: None,
                            iv: None,
                        })
                    },
                )?;
            }
            let body = if text.is_empty() { blob.as_deref().and_then(decode_attributed_body).unwrap_or_default() } else { text };
            let body = clean_body(&body);
            if body.is_empty() && files.is_empty() {
                continue;
            }
            out.push(IMessageItem {
                row_id: rowid,
                guid,
                chat_guid: chat_guid.to_string(),
                sender: if from_me { "me".into() } else { handle.clone() },
                sender_name: if from_me { "me".into() } else { name_for(&handle, names) },
                date: apple_date(date),
                text: body,
                from_me,
                read: read || from_me,
                attachments: files,
            });
        }
        Ok(out)
    }

    pub fn search(&self, query: &str, limit: i64) -> Res<Vec<IMessageItem>> {
        let lower_q = query.to_lowercase();
        let terms: Vec<String> = lower_q.split_whitespace().map(str::to_string).collect();
        let mut key: Option<&String> = None;
        for t in &terms {
            if key.is_none_or(|k| t.chars().count() > k.chars().count()) {
                key = Some(t);
            }
        }
        let Some(key) = key.cloned() else { return Ok(vec![]) };
        let names = self.contact_names();
        let whole = matcher::normalize(query);
        let db = self.open()?;
        let senders = rows(&db, "SELECT id FROM handle", &[], |r| {
            let h = col_text(r, 0);
            let n = matcher::normalize(&name_for(&h, names));
            let by_name = !whole.is_empty() && n.contains(&whole);
            (by_name || h.to_lowercase().contains(&lower_q)).then_some(h)
        })?;
        let mut chars = key.chars();
        let capital: String = chars.next().map(|c| c.to_uppercase().collect::<String>() + chars.as_str()).unwrap_or_default();
        let marks = if senders.is_empty() { String::new() } else { format!(" OR h.id IN ({})", vec!["?"; senders.len()].join(",")) };
        let sql = format!(
            "SELECT m.ROWID, m.guid, IFNULL(m.text,''), m.attributedBody, m.date, m.is_from_me, m.is_read,
                   IFNULL(h.id,''), c.guid
            FROM message m
            JOIN chat_message_join cmj ON cmj.message_id = m.ROWID
            JOIN chat c ON c.ROWID = cmj.chat_id
            LEFT JOIN handle h ON h.ROWID = m.handle_id
            WHERE m.associated_message_type = 0 AND (m.text LIKE ? OR instr(m.attributedBody, CAST(? AS BLOB)) > 0
                  OR instr(m.attributedBody, CAST(? AS BLOB)) > 0 OR instr(m.attributedBody, CAST(? AS BLOB)) > 0{marks})
            ORDER BY m.date DESC LIMIT ?"
        );
        let like = format!("%{key}%");
        let upper = key.to_uppercase();
        let cap = limit.saturating_mul(5);
        let mut bind: Vec<&dyn ToSql> = vec![&like, &key, &capital, &upper];
        for s in &senders {
            bind.push(s);
        }
        bind.push(&cap);
        let mut out = rows(&db, &sql, &bind, |r| {
            let handle = col_text(r, 7);
            let from_me = col_i64(r, 5) != 0;
            let mut body = col_text(r, 2);
            if body.is_empty() {
                body = col_blob(r, 3).as_deref().and_then(decode_attributed_body).unwrap_or_default();
            }
            let body = clean_body(&body);
            let lower = body.to_lowercase();
            let text_hit = terms.iter().all(|t| lower.contains(t.as_str()));
            if !(text_hit || (!from_me && senders.contains(&handle))) || body.is_empty() {
                return None;
            }
            Some(IMessageItem {
                row_id: col_i64(r, 0),
                guid: col_text(r, 1),
                chat_guid: col_text(r, 8),
                sender: if from_me { "me".into() } else { handle.clone() },
                sender_name: if from_me { "me".into() } else { name_for(&handle, names) },
                date: apple_date(col_i64(r, 4)),
                text: body,
                from_me,
                read: col_i64(r, 6) != 0 || from_me,
                attachments: vec![],
            })
        })?;
        out.truncate(usize::try_from(limit.max(0)).unwrap_or(usize::MAX));
        Ok(out)
    }

    pub fn chat(&self, guid: &str) -> Res<Option<IMessageChat>> {
        let names = self.contact_names();
        let db = self.open()?;
        Ok(Self::chats_where(&db, names, "c.guid = ?", &[&guid], 1)?.into_iter().next())
    }

    fn contact_names(&self) -> &HashMap<String, String> {
        self.contacts.get_or_init(load_contacts)
    }
}

fn has_column(db: &Connection, table: &str, column: &str) -> bool {
    rows(db, &format!("PRAGMA table_info({table})"), &[], |r| Some(col_text(r, 1))).is_ok_and(|cols| cols.iter().any(|c| c == column))
}

fn chat_title(display: String, identifier: &str, handles: &[String], names: &HashMap<String, String>) -> String {
    if !display.is_empty() {
        display
    } else if handles.is_empty() {
        name_for(identifier, names)
    } else {
        handles.iter().map(|h| name_for(h, names)).collect::<Vec<_>>().join(", ")
    }
}

fn file_url(path: &str) -> String {
    let mut out = String::from("file://");
    for b in path.bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~!$&'()*+,;=:@".contains(&b) {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn load_contacts() -> HashMap<String, String> {
    let mut map = HashMap::new();
    let root = home().join("Library/Application Support/AddressBook/Sources");
    let Ok(dirs) = std::fs::read_dir(&root) else { return map };
    for dir in dirs.flatten() {
        let file = dir.path().join("AddressBook-v22.abcddb");
        load_contacts_from(&file, &mut map);
    }
    map
}

pub fn load_contacts_from(file: &Path, map: &mut HashMap<String, String>) {
    let Ok(db) = Connection::open_with_flags(file, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX) else {
        return;
    };
    let queries = [
        "SELECT IFNULL(r.ZFIRSTNAME,''), IFNULL(r.ZLASTNAME,''), IFNULL(r.ZORGANIZATION,''), p.ZFULLNUMBER FROM ZABCDPHONENUMBER p JOIN ZABCDRECORD r ON r.Z_PK = p.ZOWNER",
        "SELECT IFNULL(r.ZFIRSTNAME,''), IFNULL(r.ZLASTNAME,''), IFNULL(r.ZORGANIZATION,''), e.ZADDRESS FROM ZABCDEMAILADDRESS e JOIN ZABCDRECORD r ON r.Z_PK = e.ZOWNER",
    ];
    for q in queries {
        let found = rows(&db, q, &[], |r| {
            let full = [col_text(r, 0), col_text(r, 1)].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ");
            let name = if full.is_empty() { col_text(r, 2) } else { full };
            Some((normalize_handle(&col_text(r, 3)), name))
        });
        for (key, name) in found.unwrap_or_default() {
            if !name.is_empty() && !key.is_empty() {
                map.entry(key).or_insert(name);
            }
        }
    }
}

pub fn decode_attributed_body(bytes: &[u8]) -> Option<String> {
    let marker = b"NSString";
    let start = bytes.windows(marker.len()).position(|w| w == marker)?;
    let mut i = start + marker.len();
    while bytes.get(i).is_some_and(|b| *b != 0x2B) {
        i += 1;
    }
    i += 1;
    let first = *bytes.get(i)?;
    i += 1;
    let mut length = usize::from(first);
    if first == 0x81 {
        let b = bytes.get(i..i + 2)?;
        length = usize::from(*b.first()?) | usize::from(*b.get(1)?) << 8;
        i += 2;
    } else if first == 0x82 {
        let b = bytes.get(i..i + 4)?;
        length = b.iter().enumerate().fold(0usize, |acc, (k, v)| acc | usize::from(*v) << (8 * k));
        i += 4;
    }
    if length == 0 {
        return None;
    }
    let slice = bytes.get(i..i.checked_add(length)?)?;
    Some(String::from_utf8_lossy(slice).into_owned())
}

pub fn normalize_handle(handle: &str) -> String {
    if handle.contains('@') {
        return handle.to_lowercase();
    }
    let digits: Vec<char> = handle.chars().filter(|c| c.is_numeric()).collect();
    digits.iter().skip(digits.len().saturating_sub(10)).collect()
}

/// The last 9 digits of a normalized phone key. A 9-digit national number written
/// with a trunk `0` or a country code differs in its 10-digit key but not here.
fn phone_suffix(key: &str) -> Option<&str> {
    if key.len() < 9 || !key.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    key.get(key.len() - 9..)
}

pub fn name_for(handle: &str, names: &HashMap<String, String>) -> String {
    let key = normalize_handle(handle);
    names
        .get(&key)
        .or_else(|| {
            let suffix = phone_suffix(&key)?;
            names.iter().find(|(k, _)| phone_suffix(k) == Some(suffix)).map(|(_, v)| v)
        })
        .cloned()
        .unwrap_or_else(|| handle.to_string())
}

pub fn is_imessage_chat(id: &str) -> bool {
    id.contains(";-;") || id.contains(";+;")
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn nine_digit_national_numbers_find_their_contact() {
        let mut names = HashMap::new();
        names.insert(normalize_handle("06 12 34 56 78"), "Test Paris".to_string());
        names.insert(normalize_handle("+1 (555) 010-2030"), "Test US".to_string());
        assert_eq!(name_for("+33 6 12 34 56 78", &names), "Test Paris");
        assert_eq!(name_for("+1 555 010 2030", &names), "Test US");
        assert_eq!(name_for("12345", &names), "12345");
        assert_eq!(name_for("+44 7700 900123", &names), "+44 7700 900123");
    }
}
