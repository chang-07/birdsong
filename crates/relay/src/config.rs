//! Configuration from environment variables. Every variable is optional.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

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
    /// `BIRDSONG_RELAY_CONNECTS_PER_MINUTE`, default 30 per IP address.
    pub connects_per_minute: u32,
    /// `BIRDSONG_RELAY_FRAMES_PER_SECOND`, default 50 per device (bursts of 10×).
    pub frames_per_second: u32,
    /// `BIRDSONG_RELAY_BYTES_PER_SECOND`, default 4 MiB per device (bursts of 4×).
    pub bytes_per_second: u64,
    /// `BIRDSONG_RELAY_TRUST_PROXY=1`: take the client address from `X-Forwarded-For`.
    pub trust_proxy: bool,
    /// `BIRDSONG_RELAY_IDLE_DEVICE_DAYS`, default 180: devices with no grants, no
    /// frames and no login for this long are forgotten.
    pub idle_device: Duration,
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
            connects_per_minute: 30,
            frames_per_second: 50,
            bytes_per_second: 4 * 1024 * 1024,
            trust_proxy: false,
            idle_device: Duration::from_secs(180 * 86_400),
            sweep_every: Duration::from_secs(60),
        }
    }
}

fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

fn num<T: std::str::FromStr>(name: &str) -> anyhow::Result<Option<T>> {
    match var(name) {
        None => Ok(None),
        Some(v) => v.parse().map(Some).map_err(|_| anyhow::anyhow!("{name} is not a valid number: {v}")),
    }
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
        if let Some(v) = num("BIRDSONG_RELAY_CONNECTS_PER_MINUTE")? {
            c.connects_per_minute = v;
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
        c.trust_proxy = matches!(var("BIRDSONG_RELAY_TRUST_PROXY").as_deref(), Some("1" | "true" | "yes"));
        Ok(c)
    }
}
