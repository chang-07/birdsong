//! Hook for waking a phone when a frame waits for it.
//!
//! iOS suspends apps, so a phone is usually offline when the Mac sends. A future
//! APNs implementation sends a *silent* background push (`content-available: 1`,
//! no alert, no payload beyond that) to the token the phone registered. The push
//! carries nothing about the frame; the app wakes, connects and fetches.
//!
//! The relay never holds APNs credentials in this version: [`NoopNotifier`] is the
//! default. An implementation plugs in through [`WakeNotifier`].

use async_trait::async_trait;
use birdsong_sync::DeviceId;

#[async_trait]
pub trait WakeNotifier: Send + Sync + 'static {
    /// Asks the platform to wake `device`. `token` is what the device registered
    /// (an APNs device token). Called at most once a minute per device. Errors are
    /// logged without the token.
    async fn wake(&self, device: DeviceId, token: &str) -> Result<(), String>;
}

/// Does nothing. The default until APNs credentials are configured.
pub struct NoopNotifier;

#[async_trait]
impl WakeNotifier for NoopNotifier {
    async fn wake(&self, _device: DeviceId, _token: &str) -> Result<(), String> {
        Ok(())
    }
}
