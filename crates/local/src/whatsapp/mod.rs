//! WhatsApp, read from the WhatsApp for Mac app on this Mac.
//!
//! WhatsApp keeps its chats in plain SQLite files in its group container:
//! `ChatStorage.sqlite` (chats and messages) and `ContactsV2.sqlite` (names,
//! and the phone number behind each `@lid` id). Birdsong only reads them. It
//! sends nothing to WhatsApp's servers itself, so there is no third-party
//! client for WhatsApp to notice. Sending hands the text to the WhatsApp app
//! (see `send.rs`), and the person presses Send there.
//!
//! The files hold what WhatsApp for Mac has synced from the phone, which is
//! usually recent history rather than everything.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use birdsong_core::{IncomingMessage, Millis};
use rusqlite::{Connection, OpenFlags, params};

pub mod connector;
pub mod send;
#[cfg(test)]
mod tests;

pub use connector::WhatsAppConnector;

/// Seconds between 1970-01-01 and Apple's epoch, 2001-01-01.
const APPLE_EPOCH: f64 = 978_307_200.0;

pub fn container() -> PathBuf {
    dirs::home_dir().unwrap_or_default().join("Library/Group Containers/group.net.whatsapp.WhatsApp.shared")
}

/// True when WhatsApp for Mac is set up here and Birdsong can read its chats.
pub fn has_access() -> bool {
    has_access_in(&container())
}

pub fn has_access_in(dir: &Path) -> bool {
    use std::io::Read;
    let mut head = [0u8; 16];
    std::fs::File::open(dir.join("ChatStorage.sqlite")).and_then(|mut f| f.read_exact(&mut head)).is_ok()
        && head.starts_with(b"SQLite format 3")
}

pub fn access_error(dir: &Path) -> Option<String> {
    match std::fs::File::open(dir.join("ChatStorage.sqlite")) {
        Ok(_) => None,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Some("WhatsApp for Mac is not set up on this Mac. Install it, link it to your phone, then try again.".into())
        }
        Err(e) => Some(format!(
            "cannot read WhatsApp's chats ({e}); grant Full Disk Access to Birdsong in System Settings › Privacy & Security › Full Disk Access"
        )),
    }
}

pub fn apple_millis(seconds: f64) -> Millis {
    ((seconds + APPLE_EPOCH) * 1000.0) as Millis
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatKind {
    Direct,
    Group,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Chat {
    pub pk: i64,
    pub jid: String,
    pub title: String,
    pub kind: ChatKind,
    pub unread: i64,
    pub last: Millis,
    /// The chat name WhatsApp stored (`ZPARTNERNAME`).
    pub partner: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub pk: i64,
    pub stanza: Option<String>,
    pub from_me: bool,
    pub kind: i64,
    pub text: Option<String>,
    pub date: f64,
    pub from_jid: Option<String>,
    pub push_name: Option<String>,
    pub member_jid: Option<String>,
    pub member_name: Option<String>,
    pub media_title: Option<String>,
}

/// A person WhatsApp knows: the name from the address book and the phone
/// number (digits only) to open a chat with.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Person {
    pub name: Option<String>,
    pub phone: Option<String>,
}

/// Names and phone numbers, keyed by every id a person has (`…@s.whatsapp.net`
/// and `…@lid`).
#[derive(Debug, Default, Clone)]
pub struct People {
    by_jid: HashMap<String, Person>,
    push: HashMap<String, String>,
    /// Phone numbers (digits) of `@lid` chats whose stored chat name is the number.
    partner_phones: HashMap<String, String>,
}

impl People {
    pub fn insert(&mut self, jid: &str, person: Person) {
        if !jid.is_empty() {
            self.by_jid.insert(jid.to_string(), person);
        }
    }

    pub fn insert_push_name(&mut self, jid: &str, name: &str) {
        if !jid.is_empty() && !name.trim().is_empty() {
            self.push.insert(jid.to_string(), name.trim().to_string());
        }
    }

    /// The best name for an id: address book, then the person's own WhatsApp
    /// name, then the phone number.
    pub fn name(&self, jid: &str) -> Option<String> {
        let p = self.by_jid.get(jid);
        p.and_then(|p| p.name.clone())
            .or_else(|| self.push.get(jid).cloned())
            .or_else(|| p.and_then(|p| p.phone.clone()).map(|d| format!("+{d}")))
            .or_else(|| phone_of_jid(jid).map(|d| format!("+{d}")))
    }

    /// Notes the number of an `@lid` chat whose chat name (`ZPARTNERNAME`) is a
    /// `+digits` phone number: an `@lid` id carries no number of its own.
    pub fn insert_partner_name(&mut self, jid: &str, partner: Option<&str>) {
        if jid.ends_with("@lid")
            && let Some(phone) = partner.and_then(partner_phone)
        {
            self.partner_phones.insert(jid.to_string(), phone);
        }
    }

    /// The phone number (digits) to open a 1:1 chat with, if WhatsApp knows it.
    pub fn phone(&self, jid: &str) -> Option<String> {
        phone_of_jid(jid)
            .or_else(|| self.by_jid.get(jid).and_then(|p| p.phone.clone()))
            .or_else(|| self.partner_phones.get(jid).cloned())
    }
}

/// `+1 555-010-2030` → `15550102030`. Only a name that is a `+` and a phone
/// number counts; a real name never does.
pub fn partner_phone(name: &str) -> Option<String> {
    let rest = name.trim().strip_prefix('+')?;
    if !rest.chars().all(|c| c.is_ascii_digit() || matches!(c, ' ' | '-' | '(' | ')' | '.' | '\u{a0}')) {
        return None;
    }
    digits(rest)
}

/// `15551234567@s.whatsapp.net` → `15551234567`. `@lid` and group ids carry no number.
pub fn phone_of_jid(jid: &str) -> Option<String> {
    let user = jid.strip_suffix("@s.whatsapp.net")?;
    let digits: String = user.split(':').next().unwrap_or(user).chars().filter(char::is_ascii_digit).collect();
    (!digits.is_empty()).then_some(digits)
}

pub fn digits(s: &str) -> Option<String> {
    let d: String = s.chars().filter(char::is_ascii_digit).collect();
    (d.len() >= 5).then_some(d)
}

pub fn open(path: &Path) -> rusqlite::Result<Connection> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    db.busy_timeout(Duration::from_millis(3000))?;
    Ok(db)
}

/// 1:1 chats and groups, most recent first. Broadcast lists, status and
/// removed chats are left out.
pub fn chats(db: &Connection, people: &People, limit: i64) -> rusqlite::Result<Vec<Chat>> {
    let mut st = db.prepare_cached(
        "SELECT Z_PK, ZCONTACTJID, ZPARTNERNAME, ZSESSIONTYPE, ZUNREADCOUNT, ZLASTMESSAGEDATE
         FROM ZWACHATSESSION
         WHERE ZSESSIONTYPE IN (0, 1) AND COALESCE(ZREMOVED, 0) = 0
           AND ZCONTACTJID IS NOT NULL AND ZCONTACTJID NOT LIKE '%@broadcast'
           AND EXISTS (SELECT 1 FROM ZWAMESSAGE m WHERE m.ZCHATSESSION = ZWACHATSESSION.Z_PK)
         ORDER BY ZLASTMESSAGEDATE DESC LIMIT ?1",
    )?;
    let rows = st.query_map(params![limit], |r| {
        let jid: String = r.get(1)?;
        let partner: Option<String> = r.get(2)?;
        let kind = if r.get::<_, i64>(3)? == 1 || jid.ends_with("@g.us") { ChatKind::Group } else { ChatKind::Direct };
        Ok(Chat {
            pk: r.get(0)?,
            title: chat_title(&jid, partner.as_deref(), kind, people),
            jid,
            kind,
            unread: r.get::<_, Option<i64>>(4)?.unwrap_or(0).max(0),
            last: r.get::<_, Option<f64>>(5)?.map(apple_millis).unwrap_or(0),
            partner,
        })
    })?;
    rows.collect()
}

pub fn chat_title(jid: &str, partner: Option<&str>, kind: ChatKind, people: &People) -> String {
    let partner = partner.map(str::trim).filter(|p| !p.is_empty());
    let named = if kind == ChatKind::Direct { people.name(jid) } else { None };
    // An address-book name beats the name WhatsApp stored for the chat, which
    // for an unsaved contact is often just a number.
    match (kind, named, partner) {
        (ChatKind::Direct, Some(n), Some(p)) if p.starts_with('+') || p.chars().all(|c| c.is_ascii_digit() || c == ' ') => n,
        (_, _, Some(p)) => p.to_string(),
        (_, Some(n), None) => n,
        _ => if kind == ChatKind::Group { "WhatsApp group".into() } else { "WhatsApp".into() },
    }
}

/// Messages of one chat after `after_pk`, oldest first, at most `limit`, taken
/// from the newest end when there are more.
pub fn messages(db: &Connection, chat_pk: i64, after_pk: i64, limit: i64) -> rusqlite::Result<Vec<Row>> {
    select_messages(db, chat_pk, after_pk, limit, "DESC")
}

/// Messages of one chat after `after_pk`, oldest first, at most `limit`, taken
/// from the oldest end, so a long gap can be read page by page.
pub fn messages_after(db: &Connection, chat_pk: i64, after_pk: i64, limit: i64) -> rusqlite::Result<Vec<Row>> {
    select_messages(db, chat_pk, after_pk, limit, "ASC")
}

fn select_messages(db: &Connection, chat_pk: i64, after_pk: i64, limit: i64, end: &str) -> rusqlite::Result<Vec<Row>> {
    let mut st = db.prepare_cached(&format!(
        "SELECT * FROM (
           SELECT m.Z_PK, m.ZSTANZAID, m.ZISFROMME, m.ZMESSAGETYPE, m.ZTEXT, m.ZMESSAGEDATE, m.ZFROMJID, m.ZPUSHNAME,
                  g.ZMEMBERJID, COALESCE(g.ZCONTACTNAME, g.ZFIRSTNAME), i.ZTITLE
           FROM ZWAMESSAGE m
           LEFT JOIN ZWAGROUPMEMBER g ON g.Z_PK = m.ZGROUPMEMBER
           LEFT JOIN ZWAMEDIAITEM i ON i.Z_PK = m.ZMEDIAITEM
           WHERE m.ZCHATSESSION = ?1 AND m.Z_PK > ?2
           ORDER BY m.Z_PK {end} LIMIT ?3
         ) ORDER BY Z_PK ASC"
    ))?;
    let rows = st.query_map(params![chat_pk, after_pk, limit], |r| {
        Ok(Row {
            pk: r.get(0)?,
            stanza: r.get(1)?,
            from_me: r.get::<_, Option<i64>>(2)?.unwrap_or(0) == 1,
            kind: r.get::<_, Option<i64>>(3)?.unwrap_or(0),
            text: r.get(4)?,
            date: r.get::<_, Option<f64>>(5)?.unwrap_or(0.0),
            from_jid: r.get(6)?,
            push_name: r.get(7)?,
            member_jid: r.get(8)?,
            member_name: r.get(9)?,
            media_title: r.get(10)?,
        })
    })?;
    rows.collect()
}

/// The newest message row id in the database, a cheap "did anything change" check.
pub fn newest_pk(db: &Connection) -> rusqlite::Result<i64> {
    db.query_row("SELECT COALESCE(MAX(Z_PK), 0) FROM ZWAMESSAGE", [], |r| r.get(0))
}

/// Names and phone numbers from `ContactsV2.sqlite`, plus the names people
/// gave themselves (`ZWAPROFILEPUSHNAME` in the chat database).
pub fn people(contacts: Option<&Connection>, chats_db: &Connection) -> People {
    let mut people = People::default();
    if let Some(db) = contacts {
        let found = db
            .prepare("SELECT ZWHATSAPPID, ZLID, ZFULLNAME, ZPHONENUMBER FROM ZWAADDRESSBOOKCONTACT")
            .and_then(|mut st| {
                st.query_map([], |r| {
                    Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, Option<String>>(3)?))
                })
                .and_then(|rows| rows.collect::<rusqlite::Result<Vec<_>>>())
            })
            .unwrap_or_default();
        for (wa, lid, name, phone) in found {
            let phone = wa.as_deref().and_then(phone_of_jid).or_else(|| phone.as_deref().and_then(digits));
            let person = Person { name: name.map(|n| n.trim().to_string()).filter(|n| !n.is_empty()), phone };
            if let Some(lid) = lid {
                people.insert(&lid, person.clone());
            }
            if let Some(wa) = wa {
                people.insert(&wa, person);
            }
        }
    }
    let pushes = chats_db
        .prepare("SELECT ZJID, ZPUSHNAME FROM ZWAPROFILEPUSHNAME")
        .and_then(|mut st| {
            st.query_map([], |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<String>>(1)?)))
                .and_then(|rows| rows.collect::<rusqlite::Result<Vec<_>>>())
        })
        .unwrap_or_default();
    for (jid, name) in pushes {
        if let (Some(j), Some(n)) = (jid, name) {
            people.insert_push_name(&j, &n);
        }
    }
    people
}

/// The text Birdsong shows for a message, or `None` for rows that are not
/// messages (group events, system notices, reactions).
pub fn body(row: &Row) -> Option<String> {
    let text = row.text.as_deref().map(str::trim).filter(|t| !t.is_empty());
    let title = row.media_title.as_deref().map(str::trim).filter(|t| !t.is_empty());
    let label = |name: &str| Some(match text {
        Some(t) => format!("[{name}] {t}"),
        None => format!("[{name}]"),
    });
    match row.kind {
        0 | 7 => text.map(str::to_string),
        1 => label("Photo"),
        2 => label("Video"),
        3 => label("Voice message"),
        4 => label("Contact"),
        5 => label("Location"),
        8 => Some(match (title, text) {
            (Some(name), _) => format!("[Document] {name}"),
            (None, Some(t)) => format!("[Document] {t}"),
            (None, None) => "[Document]".into(),
        }),
        11 => label("GIF"),
        14 => Some("This message was deleted.".into()),
        15 => Some("[Sticker]".into()),
        6 | 10 => None,
        _ => text.map(str::to_string),
    }
}

/// Who sent a row, as (name, handle).
pub fn sender(row: &Row, chat: &Chat, people: &People) -> (String, String) {
    if row.from_me {
        return ("me".into(), "me".into());
    }
    if chat.kind == ChatKind::Direct {
        return (chat.title.clone(), chat.jid.clone());
    }
    let jid = row.member_jid.clone().or_else(|| row.from_jid.clone()).unwrap_or_default();
    let name = row
        .member_name
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_string)
        .or_else(|| people.name(&jid))
        .or_else(|| row.push_name.as_deref().map(str::trim).filter(|n| !n.is_empty()).map(str::to_string))
        .unwrap_or_else(|| "Someone".into());
    (name, jid)
}

pub fn external_id(row: &Row) -> String {
    match row.stanza.as_deref().filter(|s| !s.is_empty()) {
        Some(s) => s.to_string(),
        None => format!("pk:{}", row.pk),
    }
}

pub fn to_incoming(row: &Row, chat: &Chat, people: &People, read: bool) -> Option<IncomingMessage> {
    let body = body(row)?;
    let (sender_name, sender_handle) = sender(row, chat, people);
    Some(IncomingMessage {
        external_id: external_id(row),
        thread_key: chat.jid.clone(),
        thread_title: chat.title.clone(),
        participants: if chat.kind == ChatKind::Direct { vec![chat.title.clone()] } else { Vec::new() },
        sender_name,
        sender_handle,
        sent_at: apple_millis(row.date),
        subject: None,
        body,
        outbound: row.from_me,
        read: read || row.from_me,
        attachments: Vec::new(),
        html: None,
    })
}
