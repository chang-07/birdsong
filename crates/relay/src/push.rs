//! Waking a phone when a frame waits for it.
//!
//! iOS suspends apps, so a phone is usually offline when the Mac sends. When a frame
//! is stored for a device that is not connected and that registered a push token,
//! the relay asks a [`WakeNotifier`] to send a *silent* background push
//! (`content-available: 1`, no alert, nothing about the frame). The app wakes,
//! connects and fetches.
//!
//! [`crate::apns::ApnsNotifier`] is the Apple implementation. [`NoopNotifier`] is the
//! default when no APNs key is configured. The [`Coalescer`] keeps the rate to at
//! most one push per device per interval: the first request goes out at once, and
//! requests inside the interval fold into one trailing push at its end (sent only if
//! the device is still offline and frames still wait).

use std::collections::HashMap;
use std::time::Duration;

use async_trait::async_trait;
use birdsong_sync::DeviceId;
use tokio::time::Instant;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WakeError {
    /// The push service says the token is no longer valid (APNs 410). The relay
    /// deletes the token; the phone registers a new one when it next connects.
    Unregistered,
    /// Any other failure. The message must not contain the token.
    Failed(String),
}

impl std::fmt::Display for WakeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unregistered => f.write_str("token unregistered"),
            Self::Failed(m) => f.write_str(m),
        }
    }
}

#[async_trait]
pub trait WakeNotifier: Send + Sync + 'static {
    /// Asks the platform to wake `device`. `token` is what the device registered
    /// (an APNs device token). The relay already coalesces calls; implementations
    /// send one push per call.
    async fn wake(&self, device: DeviceId, token: &str) -> Result<(), WakeError>;
}

/// Does nothing. The default until APNs credentials are configured.
pub struct NoopNotifier;

#[async_trait]
impl WakeNotifier for NoopNotifier {
    async fn wake(&self, _device: DeviceId, _token: &str) -> Result<(), WakeError> {
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Push now.
    SendNow,
    /// A trailing push is now scheduled for this time.
    Later(Instant),
    /// A trailing push was already scheduled; this request folds into it.
    Folded,
}

#[derive(Debug, Clone, Copy)]
struct Slot {
    last: Instant,
    pending: bool,
}

/// At most one push per device per `interval`, with one trailing push for requests
/// that arrive inside the interval.
pub struct Coalescer {
    interval: Duration,
    slots: HashMap<DeviceId, Slot>,
}

impl Coalescer {
    pub fn new(interval: Duration) -> Self {
        Self { interval, slots: HashMap::new() }
    }

    pub fn request(&mut self, id: DeviceId, now: Instant) -> Decision {
        match self.slots.get_mut(&id) {
            None => {
                self.slots.insert(id, Slot { last: now, pending: false });
                Decision::SendNow
            }
            Some(s) if s.pending => Decision::Folded,
            Some(s) if now >= s.last + self.interval => {
                s.last = now;
                Decision::SendNow
            }
            Some(s) => {
                s.pending = true;
                Decision::Later(s.last + self.interval)
            }
        }
    }

    /// A trailing push is due. Returns whether it should go out. A stale timer (from
    /// before a [`Coalescer::forget`]) that fires early is ignored.
    pub fn due(&mut self, id: DeviceId, now: Instant) -> bool {
        match self.slots.get_mut(&id) {
            Some(s) if s.pending && now >= s.last + self.interval => {
                s.pending = false;
                s.last = now;
                true
            }
            _ => false,
        }
    }

    /// The device connected: drop any trailing push and start fresh next time.
    pub fn forget(&mut self, id: &DeviceId) {
        self.slots.remove(id);
    }

    /// Drops devices whose interval has passed with nothing pending.
    pub fn prune(&mut self, now: Instant) {
        let interval = self.interval;
        self.slots.retain(|_, s| s.pending || now < s.last + interval);
    }

    pub fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn one_push_now_then_one_trailing_push() {
        let mut c = Coalescer::new(Duration::from_secs(60));
        let (a, b) = (DeviceId([1; 16]), DeviceId([2; 16]));
        let t0 = Instant::now();
        assert_eq!(c.request(a, t0), Decision::SendNow);
        assert_eq!(c.request(b, t0), Decision::SendNow, "devices are independent");
        let due = t0 + Duration::from_secs(60);
        assert_eq!(c.request(a, t0 + Duration::from_secs(1)), Decision::Later(due));
        assert_eq!(c.request(a, t0 + Duration::from_secs(2)), Decision::Folded);
        assert!(!c.due(a, t0 + Duration::from_secs(5)), "not before the interval ends");
        assert!(c.due(a, due));
        assert!(!c.due(a, due), "the trailing push fires once");
        // The trailing push restarts the interval.
        assert_eq!(c.request(a, due + Duration::from_secs(30)), Decision::Later(due + Duration::from_secs(60)));
        c.forget(&a);
        assert!(!c.due(a, due + Duration::from_secs(60)), "a connect cancels the trailing push");
        assert_eq!(c.request(a, due + Duration::from_secs(61)), Decision::SendNow);
    }

    #[test]
    fn prune_keeps_pending_devices() {
        let mut c = Coalescer::new(Duration::from_secs(10));
        let (a, b) = (DeviceId([1; 16]), DeviceId([2; 16]));
        let t0 = Instant::now();
        c.request(a, t0);
        c.request(b, t0);
        c.request(b, t0 + Duration::from_secs(1));
        c.prune(t0 + Duration::from_secs(11));
        assert_eq!(c.len(), 1, "b still has a trailing push");
    }
}
