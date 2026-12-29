//! Conversation list queries. Core's `Store::feed` has no paging, so the
//! phone has its own keyset-paged query over the same tables.

use birdsong_core::{AccountKind, Store, store::one_line};
use rusqlite::{Row, params_from_iter, types::Value};

use crate::types::{ConversationFilter, ConversationPage, ConversationSummary, MobileError, MobileResult};

const PREVIEW_CHARS: usize = 300;

/// Where the previous page ended: the last row's activity time and id.
/// Encoded as `<last_activity>:<id>` and opaque to Swift.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Cursor {
    activity: i64,
    id: String,
}

impl Cursor {
    pub(crate) fn parse(s: &str) -> MobileResult<Self> {
        let bad = || MobileError::Invalid { message: format!("bad cursor {s:?}") };
        let (at, id) = s.split_once(':').ok_or_else(bad)?;
        Ok(Self { activity: at.parse().map_err(|_| bad())?, id: id.to_string() })
    }

    fn encode(&self) -> String {
        format!("{}:{}", self.activity, self.id)
    }
}

const SELECT: &str = "
SELECT c.id, c.account_id, c.kind, c.title, c.participants, c.last_activity, c.archived, c.muted,
       a.label AS account_label, a.color AS account_color,
       (SELECT COUNT(*) FROM messages u WHERE u.conversation_id = c.id AND u.read = 0) AS unread_count,
       substr(l.body, 1, 1200) AS preview, l.sender_name AS preview_sender,
       COALESCE(l.outbound, 0) AS preview_outbound
FROM conversations c
JOIN accounts a ON a.id = c.account_id
LEFT JOIN messages l ON l.rowid = (
  SELECT rowid FROM messages WHERE conversation_id = c.id ORDER BY sent_at DESC, rowid DESC LIMIT 1)";

fn summary(r: &Row) -> rusqlite::Result<ConversationSummary> {
    let participants: String = r.get("participants")?;
    let preview: String = r.get::<_, Option<String>>("preview")?.unwrap_or_default();
    Ok(ConversationSummary {
        id: r.get("id")?,
        account_id: r.get("account_id")?,
        account_label: r.get("account_label")?,
        account_color_hex: r.get("account_color")?,
        kind: AccountKind::parse(&r.get::<_, String>("kind")?).into(),
        title: r.get("title")?,
        participants: serde_json::from_str(&participants).unwrap_or_default(),
        last_activity: r.get("last_activity")?,
        unread_count: r.get("unread_count")?,
        archived: r.get::<_, i64>("archived")? != 0,
        muted: r.get::<_, i64>("muted")? != 0,
        preview: one_line(&preview).chars().take(PREVIEW_CHARS).collect(),
        preview_sender: r.get::<_, Option<String>>("preview_sender")?.unwrap_or_default(),
        preview_outbound: r.get::<_, i64>("preview_outbound")? != 0,
    })
}

pub(crate) fn conversations(
    store: &Store,
    filter: ConversationFilter,
    account_id: Option<&str>,
    limit: u32,
    cursor: Option<Cursor>,
) -> MobileResult<ConversationPage> {
    let mut clauses = vec![if filter == ConversationFilter::Archived { "c.archived = 1" } else { "c.archived = 0" }];
    let mut values: Vec<Value> = Vec::new();
    if filter == ConversationFilter::Unread {
        clauses.push("unread_count > 0");
    }
    if let Some(id) = account_id {
        clauses.push("c.account_id = ?");
        values.push(Value::Text(id.into()));
    }
    if let Some(cur) = &cursor {
        clauses.push("(c.last_activity < ? OR (c.last_activity = ? AND c.id < ?))");
        values.extend([Value::Integer(cur.activity), Value::Integer(cur.activity), Value::Text(cur.id.clone())]);
    }
    // One extra row says whether there is a next page.
    values.push(Value::Integer(i64::from(limit).saturating_add(1)));
    let sql = format!("{SELECT} WHERE {} ORDER BY c.last_activity DESC, c.id DESC LIMIT ?", clauses.join(" AND "));
    let mut items = store.read(|c| {
        let mut s = c.prepare_cached(&sql)?;
        Ok(s.query_map(params_from_iter(values), summary)?.collect::<rusqlite::Result<Vec<_>>>()?)
    })?;
    let limit = usize::try_from(limit).unwrap_or(usize::MAX);
    let next_cursor = if items.len() > limit {
        items.truncate(limit);
        items.last().map(|last| Cursor { activity: last.last_activity, id: last.id.clone() }.encode())
    } else {
        None
    };
    Ok(ConversationPage { items, next_cursor })
}

pub(crate) fn conversation(store: &Store, id: &str) -> MobileResult<Option<ConversationSummary>> {
    let sql = format!("{SELECT} WHERE c.id = ?1");
    let mut rows = store.read(|c| {
        let mut s = c.prepare_cached(&sql)?;
        Ok(s.query_map([id], summary)?.collect::<rusqlite::Result<Vec<_>>>()?)
    })?;
    Ok(rows.pop())
}
