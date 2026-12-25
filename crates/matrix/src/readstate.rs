use birdsong_core::{Context, Millis};

/// Marks stored incoming messages sent at or before `until` as read, after the
/// user read them on another device. One UPDATE covers the whole conversation,
/// however long. Only the local store changes: no receipt goes back to the server.
pub(crate) fn mark_read_until(ctx: &Context, thread_key: &str, until: Millis) {
    ctx.mark_read_until(thread_key, until);
}
