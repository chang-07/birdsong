//! Configuration from environment variables. Every variable is optional.
//!
//! Secrets (the metrics token, the APNs key) come from the environment or from a
//! file named by a `*_FILE` variable. They are kept in [`Secret`], whose `Debug`
//! output never shows the value.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

/// A value that must never reach logs. `Debug` prints `Secret(..)`.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(..)")
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    /// `BIRDSONG_RELAY_LISTEN`, default `0.0.0.0:8443`.
    pub listen: SocketAddr,
    /// `BIRDSONG_RELAY_DB`, default `./relay.sqlite`. `:memory:` keeps nothing on disk.
    pub db_path: PathBuf,
    /// `BIRDSONG_RELAY_TLS_CERT` and `BIRDSONG_RELAY_TLS_KEY` (PEM). Without them the
    /// relay speaks plain HTTP and must sit behind a TLS-terminating proxy.
    pub tls: Option<(PathBuf, PathBuf)>,
    /// `BIRDSONG_RELAY_TTL_DAYS`, default 30: undelivered frames are deleted after this.
    pub frame_ttl: Duration,
    /// `BIRDSONG_RELAY_MAX_FRAME_BYTES`, default 1 MiB (the protocol maximum).
    pub max_frame_bytes: usize,
    /// `BIRDSONG_RELAY_MAILBOX_BYTES`, default 64 MiB per device.
    pub mailbox_max_bytes: u64,
    /// `BIRDSONG_RELAY_MAILBOX_FRAMES`, default 20000 per device.
    pub mailbox_max_frames: u64,
    /// `BIRDSONG_RELAY_STORE_MAX_BYTES`, default 8 GiB: all mailboxes together. Over
    /// it, new frames are refused with `quota_exceeded` until frames drain.
    pub store_max_bytes: u64,
    /// `BIRDSONG_RELAY_CONNECTS_PER_MINUTE`, default 30 per IP address.
    pub connects_per_minute: u32,
    /// `BIRDSONG_RELAY_MAX_CONNECTIONS`, default 20000: open device sessions in total.
    pub max_connections: usize,
    /// `BIRDSONG_RELAY_MAX_CONNECTIONS_PER_IP`, default 64: open device sessions per
    /// IP address. Phones behind carrier NAT share addresses, so keep it generous.
    pub max_connections_per_ip: usize,
    /// `BIRDSONG_RELAY_MAX_PENDING`, default 2048: TCP connections that have not yet
    /// become a device session (TLS handshake, HTTP request, login).
    pub max_pending: usize,
    /// `BIRDSONG_RELAY_REGISTRATIONS_PER_HOUR`, default 60 per IP address: first logins
    /// of new device keys.
    pub registrations_per_hour: u32,
    /// `BIRDSONG_RELAY_FRAMES_PER_SECOND`, default 50 per device (bursts of 10×).
    pub frames_per_second: u32,
    /// `BIRDSONG_RELAY_BYTES_PER_SECOND`, default 4 MiB per device (bursts of 4×).
    pub bytes_per_second: u64,
    /// `BIRDSONG_RELAY_TRUST_PROXY=1`: take the client address from a proxy header.
    pub trust_proxy: bool,
    /// `BIRDSONG_RELAY_CLIENT_IP_HEADER`, default `x-forwarded-for`: the header the
    /// proxy sets. The relay reads its *last* entry, the one the proxy itself added
    /// (a client can put anything in front of it). On Fly.io use `fly-client-ip`.
    pub client_ip_header: String,
    /// `BIRDSONG_RELAY_IDLE_DEVICE_DAYS`, default 180: devices with no grants, no
    /// frames and no login for this long are forgotten.
    pub idle_device: Duration,
    /// `BIRDSONG_RELAY_WAKE_INTERVAL_SECS`, default 60: at most one wake push per
    /// device in this time.
    pub wake_interval: Duration,
    /// `BIRDSONG_RELAY_METRICS_TOKEN` or `BIRDSONG_RELAY_METRICS_TOKEN_FILE`: bearer
    /// token for `GET /metrics`. Unset: the public `/metrics` route answers 404.
    pub metrics_token: Option<Secret>,
    /// `BIRDSONG_RELAY_METRICS_LISTEN`, e.g. `0.0.0.0:9091`: a second, private
    /// listener that serves `/metrics` without a token. Never expose it publicly.
    pub metrics_listen: Option<SocketAddr>,
    /// Time to send the HTTP request head (slow-loris guard). 10 s.
    pub header_timeout: Duration,
    /// Time to finish the TLS handshake. 10 s.
    pub tls_handshake_timeout: Duration,
    /// How often expired data is swept.
    pub sweep_every: Duration,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            listen: SocketAddr::from(([0, 0, 0, 0], 8443)),
            db_path: PathBuf::from("relay.sqlite"),
            tls: None,
            frame_ttl: Duration::from_secs(30 * 86_400),
            max_frame_bytes: birdsong_sync::frame::MAX_FRAME_LEN,
            mailbox_max_bytes: 64 * 1024 * 1024,
            mailbox_max_frames: 20_000,
            store_max_bytes: 8 * 1024 * 1024 * 1024,
            connects_per_minute: 30,
            max_connections: 20_000,
            max_connections_per_ip: 64,
            max_pending: 2048,
            registrations_per_hour: 60,
            frames_per_second: 50,
            bytes_per_second: 4 * 1024 * 1024,
            trust_proxy: false,
            client_ip_header: "x-forwarded-for".into(),
            idle_device: Duration::from_secs(180 * 86_400),
            wake_interval: Duration::from_secs(60),
            metrics_token: None,
            metrics_listen: None,
            header_timeout: Duration::from_secs(10),
            tls_handshake_timeout: Duration::from_secs(10),
            sweep_every: Duration::from_secs(60),
        }
    }
}

pub(crate) fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

/// `NAME`, or the contents of the file named by `NAME_FILE`. Errors never show the value.
pub(crate) fn secret_var(name: &str) -> anyhow::Result<Option<Secret>> {
    if let Some(v) = var(name) {
        return Ok(Some(Secret::new(v)));
    }
    let file_var = format!("{name}_FILE");
    match var(&file_var) {
        None => Ok(None),
        Some(path) => {
            let text = std::fs::read_to_string(&path)
                .map_err(|e| anyhow::anyhow!("{file_var}: cannot read {path}: {}", e.kind()))?;
            let text = text.trim().to_string();
            if text.is_empty() {
                anyhow::bail!("{file_var}: {path} is empty");
            }
            Ok(Some(Secret::new(text)))
        }
    }
}

fn num<T: std::str::FromStr>(name: &str) -> anyhow::Result<Option<T>> {
    match var(name) {
        None => Ok(None),
        Some(v) => v.parse().map(Some).map_err(|_| anyhow::anyhow!("{name} is not a valid number: {v}")),
    }
}

pub(crate) fn flag(name: &str) -> bool {
    matches!(var(name).as_deref(), Some("1" | "true" | "yes"))
}

impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        let mut c = Self::default();
        if let Some(v) = var("BIRDSONG_RELAY_LISTEN") {
            c.listen = v.parse().map_err(|_| anyhow::anyhow!("BIRDSONG_RELAY_LISTEN is not host:port: {v}"))?;
        }
        if let Some(v) = var("BIRDSONG_RELAY_DB") {
            c.db_path = PathBuf::from(v);
        }
        c.tls = match (var("BIRDSONG_RELAY_TLS_CERT"), var("BIRDSONG_RELAY_TLS_KEY")) {
            (Some(cert), Some(key)) => Some((cert.into(), key.into())),
            (None, None) => None,
            _ => anyhow::bail!("set both BIRDSONG_RELAY_TLS_CERT and BIRDSONG_RELAY_TLS_KEY, or neither"),
        };
        if let Some(d) = num::<u64>("BIRDSONG_RELAY_TTL_DAYS")? {
            c.frame_ttl = Duration::from_secs(d.clamp(1, 365) * 86_400);
        }
        if let Some(v) = num::<usize>("BIRDSONG_RELAY_MAX_FRAME_BYTES")? {
            c.max_frame_bytes = v.clamp(1024, birdsong_sync::frame::MAX_FRAME_LEN);
        }
        if let Some(v) = num("BIRDSONG_RELAY_MAILBOX_BYTES")? {
            c.mailbox_max_bytes = v;
        }
        if let Some(v) = num("BIRDSONG_RELAY_MAILBOX_FRAMES")? {
            c.mailbox_max_frames = v;
        }
        if let Some(v) = num("BIRDSONG_RELAY_STORE_MAX_BYTES")? {
            c.store_max_bytes = v;
        }
        if let Some(v) = num("BIRDSONG_RELAY_CONNECTS_PER_MINUTE")? {
            c.connects_per_minute = v;
        }
        if let Some(v) = num::<usize>("BIRDSONG_RELAY_MAX_CONNECTIONS")? {
            c.max_connections = v.max(1);
        }
        if let Some(v) = num::<usize>("BIRDSONG_RELAY_MAX_CONNECTIONS_PER_IP")? {
            c.max_connections_per_ip = v.max(1);
        }
        if let Some(v) = num::<usize>("BIRDSONG_RELAY_MAX_PENDING")? {
            c.max_pending = v.max(1);
        }
        if let Some(v) = num("BIRDSONG_RELAY_REGISTRATIONS_PER_HOUR")? {
            c.registrations_per_hour = v;
        }
        if let Some(v) = num("BIRDSONG_RELAY_FRAMES_PER_SECOND")? {
            c.frames_per_second = v;
        }
        if let Some(v) = num("BIRDSONG_RELAY_BYTES_PER_SECOND")? {
            c.bytes_per_second = v;
        }
        if let Some(d) = num::<u64>("BIRDSONG_RELAY_IDLE_DEVICE_DAYS")? {
            c.idle_device = Duration::from_secs(d.max(1) * 86_400);
        }
        if let Some(s) = num::<u64>("BIRDSONG_RELAY_WAKE_INTERVAL_SECS")? {
            c.wake_interval = Duration::from_secs(s.max(1));
        }
        c.metrics_token = secret_var("BIRDSONG_RELAY_METRICS_TOKEN")?;
        if let Some(v) = var("BIRDSONG_RELAY_METRICS_LISTEN") {
            c.metrics_listen =
                Some(v.parse().map_err(|_| anyhow::anyhow!("BIRDSONG_RELAY_METRICS_LISTEN is not host:port: {v}"))?);
        }
        c.trust_proxy = flag("BIRDSONG_RELAY_TRUST_PROXY");
        if let Some(v) = var("BIRDSONG_RELAY_CLIENT_IP_HEADER") {
            c.client_ip_header = v.to_ascii_lowercase();
        }
        Ok(c)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn secrets_do_not_debug_print() {
        let c = Config { metrics_token: Some(Secret::new("hunter2")), ..Config::default() };
        let text = format!("{c:?}");
        assert!(!text.contains("hunter2"), "{text}");
        assert!(text.contains("Secret(..)"));
    }
}
