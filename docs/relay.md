# Birdsong relay

`birdsong-relay` (`crates/relay`) is the small server behind **On-server sync**. Phones and the Mac connect to it over a WebSocket. It stores sealed frames for devices that are offline and forwards them when they connect. It cannot read them. The protocol is in [sync-protocol.md](sync-protocol.md).

Birdsong hosts one relay for all users. The planned address is `wss://relay.trybirdsong.org` (the default in `RelayConfig`). The domain is not bought yet, so every file in the deploy kit takes the hostname from a variable (`RELAY_HOST`, the Fly app's certificate). Anyone can also run their own relay and put its URL in the Mac's `config.json` (`"sync": {"relayUrl": "wss://relay.example.org"}`, then turn iPhone sync off and on in Settings › iPhone); the URL travels to the phone in the pairing QR code.

## What the relay can and cannot see

The relay is designed so that a fully compromised relay learns as little as possible.

**It can see:**

- device ids (16 bytes each, derived from a device's public key) and each device's Ed25519 public key;
- which devices are paired with each other (the grants table), so it can tell "this Mac has two phones";
- the time, count and padded size of frames between two devices (sizes are rounded up to 256 bytes, powers of two, or 64 KiB steps);
- the IP address of each connection;
- an APNs push token, if a phone registers one;
- during pairing, the SHA-256 of a pairing token and then the token itself.

**It cannot see:**

- message text, subjects, names, contacts, conversation titles, account names or attachments;
- which conversation a frame is about, or whether a frame is a message, a read flag or a command;
- the pairing secret, link keys or anything that decrypts frames. Keys never leave the devices.

**What it can do if it is malicious:** drop, delay, repeat or reorder frames. Devices detect and refuse repeated or modified frames, and the sync protocol recovers from lost ones. It cannot forge a frame, pair a device of its own, or read history.

**What it logs:** start-up, sweep counts and errors. It never logs frame bytes, push tokens, APNs keys or provider tokens, or full device ids. Set `RUST_LOG=debug` only for troubleshooting.

## Run it

```bash
cargo build --release -p birdsong-relay
BIRDSONG_RELAY_DB=/var/lib/birdsong-relay/relay.sqlite target/release/birdsong-relay
```

The relay speaks plain HTTP on port 8443 unless `BIRDSONG_RELAY_TLS_CERT` and `BIRDSONG_RELAY_TLS_KEY` are set. In production, put a TLS proxy in front (Caddy in the deploy kit, or Fly's proxy) and set `BIRDSONG_RELAY_TRUST_PROXY=1`. The client also accepts `ws://`, for local tests only. Always publish a `wss://` URL.

## Build for Linux

The image builds for `linux/amd64` and `linux/arm64`. The build stage runs on the build machine's own architecture and cross-compiles with Debian's cross gcc, so a multi-arch build needs no emulation. It needs Docker with buildx (BuildKit).

```bash
# One architecture, into the local image store:
docker buildx build --load -f crates/relay/Dockerfile -t birdsong-relay .
# Both architectures, pushed to a registry:
docker buildx build --platform linux/amd64,linux/arm64 -f crates/relay/Dockerfile \
  -t <registry>/birdsong-relay:<tag> --push .
# Bare binaries for systemd hosts (glibc 2.36+: Debian 12, Ubuntu 22.04 or newer):
deploy/relay/build-linux.sh        # -> out/relay-linux/linux_{amd64,arm64}/birdsong-relay
```

The image is `debian:bookworm-slim` plus one 7–8 MB binary (about 32 MB in total). The entrypoint starts as root only to give the data folder to uid 10001 (Fly volumes are root-owned), then drops to uid 10001 with no capabilities. `birdsong-relay healthcheck` is the container health check.

## Configuration

All settings are environment variables. All are optional. A secret can also come from a file: set `NAME_FILE` to its path instead of `NAME`.

| Variable | Default | Meaning |
| --- | --- | --- |
| `BIRDSONG_RELAY_LISTEN` | `0.0.0.0:8443` | Address and port. |
| `BIRDSONG_RELAY_DB` | `relay.sqlite` | SQLite file. `:memory:` keeps nothing (tests). |
| `BIRDSONG_RELAY_TLS_CERT`, `BIRDSONG_RELAY_TLS_KEY` | unset | PEM certificate chain and key. Set both or neither. Restart after renewal. |
| `BIRDSONG_RELAY_TRUST_PROXY` | unset | `1`: read the client address from a proxy header. Only behind a proxy. |
| `BIRDSONG_RELAY_CLIENT_IP_HEADER` | `x-forwarded-for` | The header to read. The relay takes its **last** entry (the one the proxy added). On Fly.io: `fly-client-ip`. |
| `BIRDSONG_RELAY_TTL_DAYS` | `30` | Undelivered frames are deleted after this. |
| `BIRDSONG_RELAY_IDLE_DEVICE_DAYS` | `180` | Forget devices with no grants, no frames and no login for this long. |
| `RUST_LOG` | `info` | Log level. |
| **Limits** | | |
| `BIRDSONG_RELAY_MAX_FRAME_BYTES` | `1048576` | Largest frame (the protocol maximum is 1 MiB). Bigger WebSocket messages close the connection. |
| `BIRDSONG_RELAY_MAILBOX_BYTES` | `67108864` | Per-device mailbox size (64 MiB). |
| `BIRDSONG_RELAY_MAILBOX_FRAMES` | `20000` | Per-device mailbox frame count. |
| `BIRDSONG_RELAY_STORE_MAX_BYTES` | `8589934592` | All mailboxes together (8 GiB). Set it below the volume size. |
| `BIRDSONG_RELAY_MAX_CONNECTIONS` | `20000` | Device sessions open at once. Over it: HTTP 503. |
| `BIRDSONG_RELAY_MAX_CONNECTIONS_PER_IP` | `64` | Device sessions per IP address. Over it: HTTP 503. |
| `BIRDSONG_RELAY_MAX_PENDING` | `2048` | TCP connections still in the TLS handshake or HTTP request. Over it: closed at once. |
| `BIRDSONG_RELAY_CONNECTS_PER_MINUTE` | `30` | WebSocket upgrades per IP address. Over it: HTTP 429. |
| `BIRDSONG_RELAY_REGISTRATIONS_PER_HOUR` | `60` | First logins of new device keys per IP address. |
| `BIRDSONG_RELAY_FRAMES_PER_SECOND` | `50` | Frames per device, bursts up to 10×. |
| `BIRDSONG_RELAY_BYTES_PER_SECOND` | `4194304` | Bytes per device, bursts up to 4×. |
| **Metrics** | | |
| `BIRDSONG_RELAY_METRICS_TOKEN` (`_FILE`) | unset | Bearer token for `GET /metrics`. Unset: `/metrics` answers 404. |
| `BIRDSONG_RELAY_METRICS_LISTEN` | unset | A second listener (for example `0.0.0.0:9091`) that serves `/metrics` without a token. Bind or publish it only on a private network. |
| **Wake pushes (APNs)** | | |
| `BIRDSONG_RELAY_APNS_KEY_FILE` or `BIRDSONG_RELAY_APNS_KEY` | unset | The `.p8` auth key (path, or the PEM text; `\n` escapes are accepted). Unset: wake pushes are off. |
| `BIRDSONG_RELAY_APNS_KEY_ID` | — | The key's 10-character id. Required with a key. |
| `BIRDSONG_RELAY_APNS_TEAM_ID` | — | The Apple developer team id. Required with a key. |
| `BIRDSONG_RELAY_APNS_TOPIC` | `work.chang.birdsong.ios` | The iPhone app's bundle id. |
| `BIRDSONG_RELAY_APNS_SANDBOX` | unset | `1`: use `api.sandbox.push.apple.com` (development builds of the app). |
| `BIRDSONG_RELAY_WAKE_INTERVAL_SECS` | `60` | At most one wake push per device in this time. |

Fixed limits: login must finish in 15 s; a logged-in connection with no message for 120 s is closed (clients ping); the HTTP request head must arrive in 10 s and be at most 16 KiB; the TLS handshake must finish in 10 s; one ack holds at most 256 ids; at most 64 frames are in flight per connection.

## Endpoints

| Path | Use |
| --- | --- |
| `GET /healthz` | `200 {"status":"ok","protocol":1}` when the database answers, `503` otherwise. For load balancers and uptime checks. |
| `GET /v1/ws` | The device WebSocket. |
| `GET /metrics` | Prometheus text. Needs `Authorization: Bearer <BIRDSONG_RELAY_METRICS_TOKEN>`; 404 when no token is configured. |
| `GET /` | A one-line description. |

Metrics are process totals only: no device ids, no IP addresses, no per-user labels. Counters: `connections_total`, `connections_refused_total`, `logins_total`, `login_failures_total`, `registrations_total`, `registrations_refused_total`, `frames_in_total`, `frame_bytes_in_total`, `frames_out_total`, `frames_acked_total`, `rejected_{rate_limited,quota,store_full,too_large,unauthorized,bad_request}_total`, `pushes_{sent,failed,coalesced}_total`, `push_tokens_dropped_total`, `pending_refused_total`, `swept_frames_total`. Gauges: `sessions`, `pending_connections`, `mailbox_frames`, `mailbox_bytes`, `devices`. All names start with `birdsong_relay_`.

## How it works

1. **Login.** On connect the relay sends a random 32-byte challenge. The device signs `"birdsong-relay-auth-v1" || challenge || device_id` with its Ed25519 key. The relay checks the signature and that the id is derived from the key. The first login registers the key; later logins must use the same key.
2. **Grants.** Frames flow only between devices with a grant. A grant is created by the hub (`grant`) after a phone posted a pair request to one of the hub's pairing slots. A device cannot grant itself access to another device's mailbox. Either side can remove the grant (`revoke`); that also deletes frames waiting from the other side.
3. **Pairing slots.** The hub opens a slot with the SHA-256 of a token derived from the QR secret (at most 8 open slots per device, at most 1 hour each). The phone posts its pair request with the token. A slot accepts at most 5 posts.
4. **Mailboxes.** Every accepted frame is stored for its recipient, then delivered at once if the recipient is connected. Delivery messages carry an 8-byte delivery id; the device acknowledges ids and the relay deletes those frames. Unacknowledged frames are sent again on the next connection.
5. **Wake pushes.** See [APNs wake pushes](#apns-wake-pushes).
6. **Sweeper.** Every minute it deletes expired frames, slots and pair posts, idle devices, and idle rate-limit entries.

## APNs wake pushes

iOS suspends the app, so the phone is usually offline when the Mac sends. When a frame is stored for a device that is not connected and that registered a push token, the relay sends a silent background push. The app wakes, connects and fetches.

- **Payload.** Always `{"aps":{"content-available":1}}`. No alert, sound or badge. Nothing about the frame, the sender, names or content. Headers: `apns-push-type: background`, `apns-priority: 5` (Apple requires 5 for background pushes), `apns-topic: work.chang.birdsong.ios`, `apns-collapse-id: birdsong-sync` (iOS keeps at most one waiting), `apns-expiration` 24 h.
- **Auth.** Token-based: an ES256 JWT (`kid` = key id, `iss` = team id) signed with the `.p8` key. The relay signs a new JWT every 50 minutes (Apple accepts 60 and refuses refreshes more often than every 20). On `403 ExpiredProviderToken` or `InvalidProviderToken` it signs again and retries once.
- **Transport.** HTTP/2 only, to `https://api.push.apple.com` (or the sandbox), over one kept-alive connection. Pushes run on a background task, at most 64 in flight; a sender's WebSocket never waits on Apple.
- **Coalescing.** At most one push per device per `BIRDSONG_RELAY_WAKE_INTERVAL_SECS` (60 s). The first frame triggers a push at once. Frames inside the interval fold into one trailing push at its end, sent only if the phone is still offline and frames still wait. A connect cancels the trailing push.
- **Dead tokens.** `410 Unregistered` deletes the token (only if the phone has not registered a new one meanwhile). Tokens that are not hex are dropped without a request. Other errors (for example `400 BadDeviceToken`, often a sandbox/production mix-up) are counted and logged by reason, without the token.
- **Secrets.** The key comes only from the environment or a secret file and lives in a type whose `Debug` output is `Secret(..)`. Errors never contain the key, the JWT or the device token (`reqwest` errors are stripped of the URL, which holds the token).
- **Code.** `crates/relay/src/apns.rs` (`ApnsNotifier`, behind the `ApnsTransport` seam for tests), `crates/relay/src/push.rs` (`WakeNotifier`, `Coalescer`).

Silent pushes are best effort: iOS may delay or drop them (Low Power Mode, a force-quit app, its own budget). The sync protocol does not depend on them; the app also syncs when the user opens it.

## Abuse and cost controls

| Threat | Control |
| --- | --- |
| Connection floods from one address | `CONNECTS_PER_MINUTE` (429), `MAX_CONNECTIONS_PER_IP` (503). |
| Many addresses (botnet) | `MAX_CONNECTIONS` (503) caps memory; Fly's proxy or Caddy absorbs the TCP side. Put a DDoS-absorbing provider in front if this becomes real. |
| Slow-loris | 10 s for the TLS handshake and for the HTTP request head (also on idle keep-alive connections); `MAX_PENDING` caps connections in those phases; 15 s to log in; 120 s idle limit after login. Caddy adds its own 10 s header timeout. |
| Device-key spam (free sign-ups) | `REGISTRATIONS_PER_HOUR` per IP; idle devices without grants are forgotten after 180 days. |
| Storage abuse | Frames only to paired devices; per-device mailbox quotas; `STORE_MAX_BYTES` for the whole store; 30-day TTL. |
| Bandwidth abuse | Per-device frame and byte rate limits; 1 MiB message cap. |
| Push cost and Apple throttling | One push per device per minute, at most 64 in flight, dead tokens dropped. APNs itself is free. |

Phones behind carrier-grade NAT share addresses. The per-IP limits are set high enough for that; lower them only with care.

## Deploy

Three supported options:

| Option | What runs | Files |
| --- | --- | --- |
| [Fly.io](#flyio) | The Rust relay on one machine with a volume. | `deploy/relay/fly.toml` |
| [VPS with Docker Compose and Caddy](#vps-with-docker-compose-and-caddy) (or [systemd](#vps-with-systemd-no-docker)) | The Rust relay, Caddy for TLS, optionally the iroh relay. | `deploy/relay/docker-compose.yml`, `Caddyfile` |
| [Cloudflare Workers](#cloudflare-workers) | A TypeScript port of the relay on Workers and Durable Objects. No server to run. | `deploy/relay/cloudflare/` |

Fly.io and the VPS kits terminate TLS in front of the relay and keep the SQLite file on a persistent volume. Run **exactly one** relay process per database: online sessions live in memory.

**Backups are not needed.** The mailbox is ephemeral store-and-forward: frames wait at most until the device fetches them (or 30 days). The database also holds public keys and grants. If it is lost, devices register again on their next login, but each phone must pair again with its Mac. That costs users a QR scan, not data. Keep the volume across deploys and you will not see this.

### Fly.io

Files: `deploy/relay/fly.toml`. One `shared-cpu-1x` machine with 512 MB and a 3 GB volume is enough to start.

```bash
fly auth login
fly apps create birdsong-relay                     # or edit `app` in fly.toml
fly volumes create relay_data --region iad --size 3 --app birdsong-relay
fly secrets set --app birdsong-relay \
  BIRDSONG_RELAY_METRICS_TOKEN="$(openssl rand -hex 32)" \
  BIRDSONG_RELAY_APNS_KEY="$(cat AuthKey_ABCDE12345.p8)" \
  BIRDSONG_RELAY_APNS_KEY_ID=ABCDE12345 \
  BIRDSONG_RELAY_APNS_TEAM_ID=FGHIJ67890
fly deploy . --config deploy/relay/fly.toml --dockerfile crates/relay/Dockerfile   # from the repo root
fly scale count 1 --app birdsong-relay             # one machine per volume
fly certs add "$RELAY_HOST" --app birdsong-relay   # then create the DNS records it prints
```

Fly's proxy terminates TLS and sets `Fly-Client-IP` (the relay reads it). Fly's Prometheus scrapes `:9091/metrics` on the private network; see the app's Metrics tab or Grafana at fly-metrics.net. A Fly volume belongs to one host: if that host fails, the relay is down until Fly restores it, or until you create a new volume (devices then pair again).

### VPS with Docker Compose and Caddy

Files: `deploy/relay/docker-compose.yml`, `Caddyfile`, `relay.env.example`, `secrets/`. Any Linux host with Docker, ports 80 and 443 open, 1 vCPU and 1 GB RAM.

```bash
git clone <repo> && cd <repo>/deploy/relay
cp relay.env.example relay.env          # set RELAY_HOST, ACME_EMAIL, APNs ids
openssl rand -hex 32 > secrets/metrics_token
cp ~/AuthKey_ABCDE12345.p8 secrets/apns.p8
sudo chown 10001:10001 secrets/* && sudo chmod 400 secrets/*
docker compose --env-file relay.env up -d --build
curl https://$RELAY_HOST/healthz
```

Create the DNS `A`/`AAAA` records for `RELAY_HOST` before the first start, so Caddy can get the certificate. Caddy keeps WebSockets open across `caddy reload` (`stream_close_delay`). Metrics without a token are on `127.0.0.1:9091` of the host only.

### VPS with systemd (no Docker)

Files: `deploy/relay/birdsong-relay.service`. Build the binary with `deploy/relay/build-linux.sh`, copy it to `/usr/local/bin`, then follow the comments at the top of the unit. The unit runs as a dynamic user with a private state directory, reads secrets through `LoadCredential`, and has the usual hardening options. Put Caddy (`apt install caddy`) in front with the same `Caddyfile` and `RELAY_UPSTREAM=127.0.0.1:8443`.

### Cloudflare Workers

Files: `deploy/relay/cloudflare/` (its [README](../deploy/relay/cloudflare/README.md) has the deploy steps, the costs and every difference). The Worker speaks the same protocol as the Rust relay, so the apps need no change. Each device's mailbox is a SQLite-backed Durable Object; each connection is a Durable Object that uses the WebSocket Hibernation API, so an idle connection costs nothing; Durable Object alarms delete expired frames. It reads the same `BIRDSONG_RELAY_*` names as vars and secrets.

```bash
cd deploy/relay/cloudflare && npm ci
npx wrangler login && npx wrangler deploy
openssl rand -hex 32 | npx wrangler secret put BIRDSONG_RELAY_METRICS_TOKEN
npx wrangler secret put BIRDSONG_RELAY_APNS_KEY < AuthKey_ABCDE12345.p8
```

Main differences: the runtime answers `{"t":"ping"}` ahead of earlier replies; the 120 s idle limit is checked only when a frame arrives for the device; there is no relay-wide connection cap; the store limit and the metrics lag by up to 30 s and 1 s; whether Cloudflare's `fetch()` reaches APNs over HTTP/2 (which Apple requires) must be checked once after the first deploy. Cloudflare cannot host the iroh relay below (it needs UDP and a long-running process).

### Optional: iroh relay for P2P mode

P2P mode uses iroh. iroh needs relay servers for hole punching and as a fallback; by default it uses the public n0 relays. The compose file has an `iroh-relay` service behind the `iroh` profile, so Birdsong can run its own:

```bash
# relay.env: IROH_RELAY_HOST=iroh.trybirdsong.org (and its DNS record)
COMPOSE_PROFILES=iroh docker compose --env-file relay.env up -d --build
```

The iroh relay cannot run on Cloudflare Workers: it is a long-running server that also needs UDP (QUIC). Run it on a VPS next to the Worker if Birdsong hosts its own.

It builds `iroh-relay` (default version 1.7.0, `IROH_RELAY_VERSION` to change; it must speak the same relay protocol as the iroh version the app ships) and serves it behind Caddy at `https://$IROH_RELAY_HOST/`. Limits: 50 new connections per second (burst 200) and 2 MiB/s per client; see `deploy/relay/iroh/entrypoint.sh`. QUIC address discovery is off, because it needs iroh-relay's own TLS on UDP 7842; to turn it on, give iroh-relay a certificate (`cert_mode = "Manual"`) and publish 7842/udp. Access is open (`access = "everyone"`): iroh relays only forward end-to-end encrypted QUIC packets, and a shared token built into the app would not stay secret. The app then lists `https://$IROH_RELAY_HOST/` in its iroh `RelayMap`.

## Runbook

**Deploy a new version.** Fly: `fly deploy ...` as above. Compose: `git pull && docker compose --env-file relay.env up -d --build relay`. The relay stops gracefully: it stops accepting, sends a close to every session and waits up to 10 s. Clients reconnect with backoff (250 ms to 60 s, with jitter) and resume; unacknowledged frames are sent again. Expect a reconnect spike: all devices log in within about a minute. The per-IP connect limit is per address, so it does not block this.

**Rotate the APNs key.** Create a new key in the Apple developer portal (Certificates, Identifiers & Profiles → Keys, with APNs enabled). Set `BIRDSONG_RELAY_APNS_KEY`/`_KEY_FILE` and `_KEY_ID` to the new values and restart (Fly: `fly secrets set` restarts the machine). Check `pushes_failed_total` stays flat, then revoke the old key in the portal. Device tokens do not change.

**Rotate the metrics token.** Set a new `BIRDSONG_RELAY_METRICS_TOKEN`, restart, update the scraper.

**Change the hostname** (for example when the domain is bought). Point DNS at the relay, set `RELAY_HOST` (compose) or `fly certs add` (Fly). The Mac app's default `RelayConfig` URL and existing pairings hold the old URL: keep the old name serving until the app update that changes the default has shipped.

**Scale.** One process with SQLite handles thousands of devices (see the load test below). First scale up: more CPU and RAM on the same machine, and a larger volume (`fly volumes extend`). The limits that matter: `MAX_CONNECTIONS`, the file-descriptor limit (65536 in the kit), `STORE_MAX_BYTES` below the volume size. Scaling out needs sharding devices by id across relays (a paired hub and phone must land on the same shard) or a shared store with a pub/sub for wake-ups. That is not built.

**What to watch.**

| Signal | Meaning | Action |
| --- | --- | --- |
| `/healthz` not 200 | Database not answering | Check the volume (full disk, I/O errors). |
| `sessions` near `MAX_CONNECTIONS` | Capacity | Raise the limit or scale up. |
| `mailbox_bytes` near `STORE_MAX_BYTES`, or `rejected_store_full_total` rising | Storage | Extend the volume and raise the limit; look for one heavy pair in `rejected_quota_total`. |
| `rejected_rate_limited_total`, `connections_refused_total`, `registrations_refused_total` rising fast | Abuse or a client bug | Check logs; lower limits or block at the proxy. |
| `login_failures_total` high relative to `logins_total` | Scanners, or a client with a bad key | Usually harmless. |
| `pushes_failed_total` rising | APNs key, topic or sandbox setting wrong | Logs show Apple's reason (`InvalidProviderToken`, `BadDeviceToken`, `TopicDisallowed`). |
| `push_tokens_dropped_total` | Phones that uninstalled the app | Normal at a low rate. |
| Memory | About 130 MB with 1000 sessions in the load test | Alert above 80% of the machine. |

## Load test

`crates/relay/examples/relay_load.rs` simulates Macs and phones on one machine: it logs in every device, pairs each hub with its phone through a real pairing slot and grant, takes a share of the phones offline, makes every hub send frames at a fixed rate, measures end-to-end delivery latency for online phones, and then lets the offline phones reconnect and drain.

```bash
ulimit -n 65536
# In-process relay (SQLite file in a temp folder):
cargo run --release -p birdsong-relay --example relay_load -- --pairs 500 --frames 50 --size 2048 --rate 10 --offline 0.2
# Against a running relay (raise its per-IP limits first: every client is 127.0.0.1):
cargo run --release -p birdsong-relay --example relay_load -- --pairs 500 --url ws://127.0.0.1:8443 --metrics-token <token>
```

For a container, start it with `BIRDSONG_RELAY_CONNECTS_PER_MINUTE=100000 BIRDSONG_RELAY_REGISTRATIONS_PER_HOUR=100000 BIRDSONG_RELAY_MAX_CONNECTIONS_PER_IP=100000 BIRDSONG_RELAY_MAX_PENDING=100000`. Per-device limits stay at their defaults.

Results on an Apple M-series Mac (relay and clients on the same machine; 2 KiB frames; 20% of phones offline; no frames refused in any run):

| Run | Accepted | Delivery latency p50 / p95 / p99 | Offline phones drained |
| --- | --- | --- | --- |
| 500 pairs, 10 frames/s per hub, in-process | 4,910 frames/s (9.6 MiB/s) | 1.4 / 123 / 210 ms | 100 phones × 50 frames in 0.15 s |
| 500 pairs, 10 frames/s per hub, Docker (arm64, colima VM) | 4,806 frames/s (9.4 MiB/s) | 8.2 / 196 / 293 ms | 100 phones × 50 frames in 0.23 s |
| 2,000 pairs, 5 frames/s per hub, in-process | 7,428 frames/s (14.5 MiB/s) | 5.1 / 1,032 / 1,380 ms | 400 phones × 20 frames in 0.29 s |
| 500 pairs, 40 frames/s per hub (overload), in-process | 11,438 frames/s of 20,000 offered | 1,084 / 2,226 / 2,530 ms | 100 phones × 100 frames in 0.35 s |

All 1000 devices log in in about 0.1–0.2 s; the container used about 135 MB RSS with 1000 open sessions. The single SQLite connection is the limit: the knee is at roughly 5,000–8,000 frames/s, far above what 500 real pairs send (a busy user's Mac sends a few frames per minute). Real traffic is also spread out; the load test spreads each hub's start over one tick for the same reason.

## Tests

- `cargo test -p birdsong-relay`: unit tests (store, limits, coalescer, APNs with a mock transport and a local HTTP/2 server) and in-process integration tests over real WebSockets.
- `crates/relay/tests/external.rs`: black-box tests against a running relay (a container, a staging host, or the Cloudflare Worker under `wrangler dev`): `BIRDSONG_RELAY_URL=ws://127.0.0.1:8443 cargo test -p birdsong-relay --test external -- --ignored --test-threads 1`. Besides the client-library flows they speak the protocol by hand and check error codes and messages, login checks, revoke, redelivery and replaced logins. Both relays pass them.
- `deploy/relay/cloudflare`: `npx vitest run` runs the Worker's own tests in workerd.
