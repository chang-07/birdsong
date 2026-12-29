#!/bin/sh
# Writes iroh-relay's config from the environment, then starts it.
# TLS is Caddy's job, so iroh-relay serves plain HTTP on :3340 and QUIC address
# discovery (which needs iroh-relay's own TLS on UDP 7842) is off.
set -eu
: "${IROH_RELAY_HOST:?set IROH_RELAY_HOST}"
cfg=/tmp/iroh-relay.toml
cat > "$cfg" <<TOML
enable_relay = true
http_bind_addr = "[::]:3340"
enable_quic_addr_discovery = false
enable_metrics = true
metrics_bind_addr = "127.0.0.1:9090"
relay_urls = ["https://${IROH_RELAY_HOST}/"]
access = "everyone"

[limits]
accept_conn_limit = ${IROH_ACCEPT_CONN_PER_SEC:-50.0}
accept_conn_burst = ${IROH_ACCEPT_CONN_BURST:-200}

[limits.client.rx]
bytes_per_second = ${IROH_CLIENT_BYTES_PER_SEC:-2097152}
max_burst_bytes = ${IROH_CLIENT_BURST_BYTES:-8388608}
TOML
exec /usr/local/bin/iroh-relay --config-path "$cfg"
