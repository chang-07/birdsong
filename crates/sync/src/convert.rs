//! Store types → wire records (hub side).

use birdsong_core::{Account, Conversation, Message, OutboxItem, Receipt};

use crate::protocol::*;

/// Cuts `s` to at most `max` bytes on a char boundary.
pub fn truncate(s: &mut String, max: usize) {
    if s.len() <= max {
        return;
    }
    let mut end = max;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s.truncate(end);
}

pub fn account(a: &Account) -> AccountRecord {
    AccountRecord { id: a.id.clone(), kind: a.kind.as_str().into(), label: a.label.clone(), color_hex: a.color_hex.clone() }
}

pub fn conversation(c: &Conversation) -> ConversationRecord {
    ConversationRecord {
        id: c.id.clone(),
        account_id: c.account_id.clone(),
        kind: c.kind.as_str().into(),
        title: c.title.clone(),
        participants: c.participants.clone(),
        last_activity: c.last_activity,
        unread_count: c.unread_count,
        archived: c.archived,
        muted: c.muted,
    }
}

pub fn message(m: &Message, policy: &ReplicaPolicy) -> MessageRecord {
    let mut body = m.body.clone();
    let max = usize::try_from(policy.max_body_bytes).unwrap_or(usize::MAX);
    let truncated = body.len() > max;
    truncate(&mut body, max);
    MessageRecord {
        id: m.id.clone(),
        conversation_id: m.conversation_id.clone(),
        account_id: m.account_id.clone(),
        sender_name: m.sender_name.clone(),
        sender_handle: m.sender_handle.clone(),
        sent_at: m.sent_at,
        subject: m.subject.clone(),
        body,
        truncated,
        outbound: m.outbound,
        read: m.read,
        attachments: m
            .attachments
            .iter()
            .map(|a| AttachmentRecord { filename: a.filename.clone(), mime_type: a.mime_type.clone(), size: a.size })
            .collect(),
        reactions: m.reactions.clone(),
        receipt: match m.receipt {
            Receipt::None => ReceiptState::None,
            Receipt::Delivered(_) => ReceiptState::Delivered,
            Receipt::Read(_) => ReceiptState::Read,
        },
    }
}

pub fn draft(d: &OutboxItem) -> DraftRecord {
    DraftRecord {
        id: d.id.clone(),
        account_id: d.account_id.clone(),
        conversation_id: d.conversation_id.clone(),
        conversation_title: d.conversation_title.clone(),
        network: d.network.clone(),
        body: d.body.clone(),
        status: d.status.as_str().into(),
        created_by: d.created_by.clone(),
        created_at: d.created_at,
        error: d.error.clone(),
        to: d.envelope.as_ref().map(|e| e.to.clone()).unwrap_or_default(),
        subject: d.envelope.as_ref().map(|e| e.subject.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn truncate_respects_char_boundaries() {
        let mut s = "héllo".to_string();
        truncate(&mut s, 2);
        assert_eq!(s, "h");
        let mut t = "abc".to_string();
        truncate(&mut t, 10);
        assert_eq!(t, "abc");
    }
}
