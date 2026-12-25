use rusqlite::{OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use crate::model::{Millis, now_millis};
use crate::store::{Result, Store, StoreError};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OutboxStatus {
    Pending,
    Approved,
    Sent,
    Rejected,
    Failed,
}

impl OutboxStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Approved => "approved",
            Self::Sent => "sent",
            Self::Rejected => "rejected",
            Self::Failed => "failed",
        }
    }

    fn parse(s: &str) -> Self {
        match s {
            "approved" => Self::Approved,
            "sent" => Self::Sent,
            "rejected" => Self::Rejected,
            "failed" => Self::Failed,
            _ => Self::Pending,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct MailEnvelope {
    pub to: Vec<String>,
    #[serde(default)]
    pub cc: Vec<String>,
    pub subject: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_reply_to: Option<String>,
    #[serde(default)]
    pub references: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub struct OutboxItem {
    pub id: String,
    pub account_id: String,
    pub conversation_id: String,
    pub conversation_external_id: String,
    pub conversation_title: String,
    pub network: Option<String>,
    pub body: String,
    pub status: OutboxStatus,
    pub created_by: String,
    pub created_at: Millis,
    pub approved_at: Option<Millis>,
    pub sent_at: Option<Millis>,
    pub error: Option<String>,
    pub envelope: Option<MailEnvelope>,
}

#[derive(Debug, Clone, Default)]
pub struct Draft {
    pub account_id: String,
    pub conversation_id: String,
    pub conversation_external_id: String,
    pub conversation_title: String,
    pub network: Option<String>,
    pub body: String,
    pub created_by: String,
    pub envelope: Option<MailEnvelope>,
}

impl Store {
    pub fn enqueue_draft(&self, d: &Draft) -> Result<OutboxItem> {
        let id = uuid::Uuid::new_v4().to_string().to_uppercase();
        let created_by = if d.created_by.is_empty() { "agent" } else { &d.created_by };
        let env = d.envelope.as_ref().map(serde_json::to_string).transpose()?;
        self.write(|c| {
            c.execute(
                "INSERT INTO outbox (id, account_id, conversation_id, conversation_external_id,
                   conversation_title, network, body, status, created_by, created_at, envelope)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'pending', ?8, ?9, ?10)",
                params![
                    id,
                    d.account_id,
                    d.conversation_id,
                    d.conversation_external_id,
                    d.conversation_title,
                    d.network,
                    d.body,
                    created_by,
                    now_millis(),
                    env
                ],
            )?;
            Ok(())
        })?;
        self.audit(created_by, "draft", Some(&format!("{}:{}", d.network.as_deref().unwrap_or("?"), d.conversation_title)));
        self.outbox_item(&id)?.ok_or_else(|| StoreError::Other("draft vanished".into()))
    }

    pub fn outbox(&self, status: Option<OutboxStatus>) -> Result<Vec<OutboxItem>> {
        self.read(|c| {
            let items = match status {
                Some(s) => c
                    .prepare_cached("SELECT * FROM outbox WHERE status = ?1 ORDER BY created_at DESC")?
                    .query_map([s.as_str()], outbox_row)?
                    .collect::<rusqlite::Result<_>>()?,
                None => c
                    .prepare_cached("SELECT * FROM outbox ORDER BY created_at DESC")?
                    .query_map([], outbox_row)?
                    .collect::<rusqlite::Result<_>>()?,
            };
            Ok(items)
        })
    }

    pub fn outbox_item(&self, id: &str) -> Result<Option<OutboxItem>> {
        self.read(|c| Ok(c.prepare_cached("SELECT * FROM outbox WHERE id = ?1")?.query_row([id], outbox_row).optional()?))
    }

    pub fn pending_outbox_count(&self) -> Result<i64> {
        self.read(|c| Ok(c.query_row("SELECT COUNT(*) FROM outbox WHERE status = 'pending'", [], |r| r.get(0))?))
    }

    pub fn set_outbox_status(&self, id: &str, status: OutboxStatus, error: Option<&str>) -> Result<()> {
        let now = now_millis();
        self.write(|c| {
            match status {
                OutboxStatus::Approved => {
                    c.execute("UPDATE outbox SET status = 'approved', approved_at = ?1 WHERE id = ?2", params![now, id])?
                }
                OutboxStatus::Sent => c.execute("UPDATE outbox SET status = 'sent', sent_at = ?1 WHERE id = ?2", params![now, id])?,
                OutboxStatus::Failed => c.execute("UPDATE outbox SET status = 'failed', error = ?1 WHERE id = ?2", params![error, id])?,
                s => c.execute("UPDATE outbox SET status = ?1 WHERE id = ?2", params![s.as_str(), id])?,
            };
            Ok(())
        })
    }

    /// Deletes auto-drafts that a newer message made stale. `keep` names a
    /// draft that is open in an editor: it stays, so typed text is not lost.
    pub fn delete_stale_auto_drafts(&self, keep: Option<&str>) -> Result<usize> {
        let n = self.write(|c| {
            Ok(c.execute(
                "DELETE FROM outbox
                 WHERE created_by = 'auto-draft' AND id IS NOT ?1
                   AND (status = 'rejected'
                        OR (status = 'pending'
                            AND EXISTS (SELECT 1 FROM messages m
                                        WHERE m.conversation_id = outbox.conversation_id AND m.sent_at > outbox.created_at
                                          AND (m.outbound = 1 OR outbox.edited_at IS NULL))))",
                [keep],
            )?)
        })?;
        if n > 0 {
            self.audit("auto-draft", "delete-stale", Some(&n.to_string()));
        }
        Ok(n)
    }

    pub fn set_outbox_body(&self, id: &str, body: &str) -> Result<bool> {
        self.write(|c| {
            Ok(c.execute(
                "UPDATE outbox SET body = ?1, edited_at = ?2 WHERE id = ?3 AND status = 'pending'",
                params![body, now_millis(), id],
            )? == 1)
        })
    }

    pub fn claim_pending(&self, id: &str) -> Result<bool> {
        self.write(|c| {
            Ok(c.execute(
                "UPDATE outbox SET status = 'approved', approved_at = ?1 WHERE id = ?2 AND status = 'pending'",
                params![now_millis(), id],
            )? == 1)
        })
    }

    /// Puts a failed draft back in the pending list, on the person's click only.
    /// It still needs Send, so nothing goes out on its own. The draft counts as
    /// edited, so a new inbound message does not clear it as a stale auto-draft.
    pub fn retry_failed_draft(&self, id: &str, actor: &str) -> Result<bool> {
        let changed = self.write(|c| {
            Ok(c.execute(
                "UPDATE outbox SET status = 'pending', error = NULL, approved_at = NULL, edited_at = ?1
                 WHERE id = ?2 AND status = 'failed'",
                params![now_millis(), id],
            )? == 1)
        })?;
        if changed {
            self.audit(actor, "retry", Some(id));
        }
        Ok(changed)
    }

    /// Drops a failed draft from the list. It is kept as rejected, as Discard does for a pending one.
    pub fn discard_failed_draft(&self, id: &str, actor: &str) -> Result<bool> {
        let changed = self.write(|c| Ok(c.execute("UPDATE outbox SET status = 'rejected' WHERE id = ?1 AND status = 'failed'", [id])? == 1))?;
        if changed {
            self.audit(actor, "discard-failed", Some(id));
        }
        Ok(changed)
    }

    pub fn fail_interrupted_sends(&self) -> Result<usize> {
        self.write(|c| {
            Ok(c.execute(
                "UPDATE outbox SET status = 'failed', error = 'Birdsong quit before this finished sending; check the chat before retrying'
                 WHERE status = 'approved'",
                [],
            )?)
        })
    }

    pub fn audit(&self, actor: &str, action: &str, detail: Option<&str>) {
        let _ = self.write(|c| {
            c.execute(
                "INSERT INTO audit_log (ts, actor, action, detail) VALUES (?1, ?2, ?3, ?4)",
                params![now_millis(), actor, action, detail],
            )?;
            Ok(())
        });
    }
}

fn outbox_row(r: &Row) -> rusqlite::Result<OutboxItem> {
    let nz = |v: Option<i64>| v.filter(|x| *x != 0);
    Ok(OutboxItem {
        id: r.get("id")?,
        account_id: r.get("account_id")?,
        conversation_id: r.get("conversation_id")?,
        conversation_external_id: r.get("conversation_external_id")?,
        conversation_title: r.get("conversation_title")?,
        network: r.get("network")?,
        body: r.get("body")?,
        status: OutboxStatus::parse(&r.get::<_, String>("status")?),
        created_by: r.get("created_by")?,
        created_at: r.get("created_at")?,
        approved_at: nz(r.get("approved_at")?),
        sent_at: nz(r.get("sent_at")?),
        error: r.get("error")?,
        envelope: r.get::<_, Option<String>>("envelope")?.and_then(|s| serde_json::from_str(&s).ok()),
    })
}

#[derive(Debug, thiserror::Error)]
pub enum OutboxError {
    #[error("no outbox item {0}")]
    NotFound(String),
    #[error("outbox item {0} is {1}, not pending")]
    NotPending(String, &'static str),
    #[error("sending on {0} is blocked by policy")]
    NetworkBlocked(String),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("{0}")]
    Dispatch(String),
}

#[derive(Default)]
pub struct Policy {
    pub blocked_networks: Vec<String>,
}

impl Policy {
    pub fn blocks(&self, network: Option<&str>) -> Option<String> {
        let n = network?.to_lowercase();
        self.blocked_networks.iter().any(|b| b.eq_ignore_ascii_case(&n)).then_some(n)
    }
}

impl Store {
    pub fn pending_item(&self, id: &str) -> std::result::Result<OutboxItem, OutboxError> {
        let item = self.outbox_item(id)?.ok_or_else(|| OutboxError::NotFound(id.into()))?;
        if item.status != OutboxStatus::Pending {
            return Err(OutboxError::NotPending(id.into(), item.status.as_str()));
        }
        Ok(item)
    }

    pub fn reject_draft(&self, id: &str, approver: &str) -> std::result::Result<(), OutboxError> {
        let item = self.pending_item(id)?;
        let changed = self.write(|c| Ok(c.execute("UPDATE outbox SET status = 'rejected' WHERE id = ?1 AND status = 'pending'", [id])?))?;
        if changed != 1 {
            return Err(OutboxError::NotPending(id.into(), "changed"));
        }
        self.audit(approver, "reject", Some(&item.conversation_title));
        Ok(())
    }

    pub fn edit_draft(&self, id: &str, body: &str, editor: &str) -> std::result::Result<(), OutboxError> {
        let item = self.pending_item(id)?;
        if !self.set_outbox_body(id, body)? {
            return Err(OutboxError::NotPending(id.into(), "changed"));
        }
        self.audit(editor, "edit", Some(&item.conversation_title));
        Ok(())
    }
}
