//! Process-wide counters in Prometheus text format. Only totals: no device ids, no
//! IP addresses, no per-user labels.

use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};

macro_rules! counters {
    ($($name:ident: $help:literal,)*) => {
        #[derive(Default)]
        pub struct Metrics {
            $(pub $name: AtomicU64,)*
        }

        impl Metrics {
            fn write_counters(&self, out: &mut String) {
                $(
                    let _ = writeln!(out, "# HELP birdsong_relay_{} {}", stringify!($name), $help);
                    let _ = writeln!(out, "# TYPE birdsong_relay_{} counter", stringify!($name));
                    let _ = writeln!(out, "birdsong_relay_{} {}", stringify!($name), self.$name.load(Ordering::Relaxed));
                )*
            }
        }
    };
}

counters! {
    connections_total: "WebSocket upgrades accepted.",
    connections_refused_total: "Connections refused by connection caps or the per-IP connect rate.",
    logins_total: "Successful device logins.",
    login_failures_total: "Failed or timed-out logins.",
    registrations_total: "First logins of new device keys.",
    registrations_refused_total: "New device keys refused by the per-IP registration rate.",
    frames_in_total: "Frames accepted into a mailbox.",
    frame_bytes_in_total: "Bytes of frames accepted into a mailbox.",
    frames_out_total: "Frames sent to a connected device.",
    frames_acked_total: "Delivery ids acknowledged by devices.",
    rejected_rate_limited_total: "Frames refused by per-device rate limits.",
    rejected_quota_total: "Frames refused because a mailbox was full.",
    rejected_store_full_total: "Frames refused because the store limit was reached.",
    rejected_too_large_total: "Frames refused for size.",
    rejected_unauthorized_total: "Frames refused because the devices are not paired.",
    rejected_bad_request_total: "Malformed messages.",
    pushes_sent_total: "Wake pushes accepted by the push service.",
    pushes_failed_total: "Wake pushes that failed.",
    pushes_coalesced_total: "Wake requests folded into an earlier or later push.",
    push_tokens_dropped_total: "Push tokens deleted after the push service called them unregistered.",
    pending_refused_total: "TCP connections closed because too many were still in the handshake.",
    swept_frames_total: "Expired frames deleted by the sweeper.",
}

/// Point-in-time values the server reads when it renders.
pub struct Gauges {
    pub sessions: u64,
    pub pending: u64,
    pub mailbox_frames: u64,
    pub mailbox_bytes: u64,
    pub devices: u64,
}

impl Metrics {
    pub fn inc(c: &AtomicU64) {
        c.fetch_add(1, Ordering::Relaxed);
    }

    pub fn add(c: &AtomicU64, n: u64) {
        c.fetch_add(n, Ordering::Relaxed);
    }

    pub fn render(&self, g: &Gauges) -> String {
        let mut out = String::with_capacity(4096);
        self.write_counters(&mut out);
        let gauges = [
            ("sessions", "Device sessions open now.", g.sessions),
            ("pending_connections", "TCP connections not yet a device session.", g.pending),
            ("mailbox_frames", "Frames waiting in all mailboxes.", g.mailbox_frames),
            ("mailbox_bytes", "Bytes waiting in all mailboxes.", g.mailbox_bytes),
            ("devices", "Registered devices.", g.devices),
        ];
        for (name, help, v) in gauges {
            let _ = writeln!(out, "# HELP birdsong_relay_{name} {help}");
            let _ = writeln!(out, "# TYPE birdsong_relay_{name} gauge");
            let _ = writeln!(out, "birdsong_relay_{name} {v}");
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn renders_prometheus_text() {
        let m = Metrics::default();
        Metrics::inc(&m.frames_in_total);
        let text =
            m.render(&Gauges { sessions: 3, pending: 0, mailbox_frames: 7, mailbox_bytes: 900, devices: 2 });
        assert!(text.contains("# TYPE birdsong_relay_frames_in_total counter\nbirdsong_relay_frames_in_total 1\n"));
        assert!(text.contains("birdsong_relay_sessions 3\n"));
        assert!(text.contains("birdsong_relay_mailbox_bytes 900\n"));
    }
}
