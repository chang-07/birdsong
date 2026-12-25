use birdsong_core::{Context, Millis};

/// Most recent messages checked when read state arrives from another device.
const READ_SCAN: i64 = 300;

/// Marks stored incoming messages sent at or before `until` as read, after the
/// user read them on another device. Only the local store changes: no receipt
/// goes back to the server.
pub(crate) fn mark_read_until(ctx: &Context, thread_key: &str, until: Millis) {
    let Ok(Some(conversation)) = ctx.store.conversation_by_external(&ctx.account_id, thread_key) else { return };
    if conversation.unread_count == 0 {
        return;
    }
    let Ok(Some((_, messages))) = ctx.store.conversation_tail(&conversation.id, READ_SCAN) else { return };
    for m in messages.iter().filter(|m| !m.read && !m.outbound && m.sent_at <= until) {
        ctx.set_read(&m.external_id, true);
    }
}
