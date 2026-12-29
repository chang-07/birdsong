# birdsong-relay on Cloudflare Workers

This folder is a port of `birdsong-relay` (`crates/relay`) to Cloudflare Workers and Durable Objects. It speaks the same wire protocol, byte for byte, so the Mac and iPhone apps need no change: point them at the Worker's `wss://` URL. The protocol is in [docs/sync-protocol.md](../../../docs/sync-protocol.md). The Rust relay is in [docs/relay.md](../../../docs/relay.md).

The iroh relay for P2P mode (`deploy/relay/iroh`) cannot run on Cloudflare. It needs a long-running server process and UDP (QUIC). Run it on a VPS (compose kit), or use the public n0 relays.

## How it maps onto Durable Objects

| Rust relay | Worker |
| --- | --- |
| axum routes (`server.rs`) | `src/index.ts`: `/`, `/healthz`, `/metrics`, `/v1/ws` |
| One task per WebSocket (`Session`, `login`) | `Session` object, one per connection (`newUniqueId`), WebSocket Hibernation API. The socket's attachment holds the loop state (phase, device, sent-up-to id, frames in flight). `{"t":"ping"}` gets `{"t":"pong"}` from the runtime (`setWebSocketAutoResponse`), so an idle connection does not wake the object. |
| SQLite tables `devices`, `grants`, `slots` (owner side), `pair_posts`, `mailbox` (`db.rs`) | `Device` object, one per device id (`idFromName(hex id)`), SQLite storage. Grants are kept on both devices. |
| `slots` table, looked up by token hash | `Slot` object, one per SHA-256 of a pairing token. It deletes itself when it expires. |
| Per-IP connect rate, sessions per IP, registrations per IP (`limits.rs`) | `Limiter` object, one per client address (`CF-Connecting-IP`). |
| Process counters (`metrics.rs`) | `MetricsStore` object ("global"). Each object writes its metric changes to its own SQLite table in the same step as the change, and sends them about once a second. |
| Cached APNs provider token (`apns.rs`) | `ApnsTokens` object ("global") signs one token for the whole relay; each isolate keeps a copy for 50 minutes. |
| Sweeper every 60 s | Durable Object alarms: each mailbox deletes frames when they expire (30-day TTL), each slot at its expiry, each idle device after 180 days. |
| Push dispatcher and `Coalescer` (`push.rs`) | The recipient's `Device` object: one push at once, one trailing push at the end of the interval (an alarm), cancelled when the device logs in. |

A frame from the hub to the phone goes: hub socket → hub `Session` → phone `Device` (checks the grant, stores the frame) → phone `Session` (told that frames wait) → phone socket. The phone's ack goes phone `Session` → phone `Device`.

## Protocol parity

Checked against the Rust relay with the same black-box tests (`crates/relay/tests/external.rs`, 8 tests): URL paths, the challenge and auth messages, every error code and message, the `to` field, delivery ids (8-byte big-endian prefix), acks and redelivery of unacknowledged frames, grants, revoke, pairing slots (8 per device, 5 uses, 1 hour), the 1 MiB frame limit and the 64 KiB message slack, the login checks, HTTP status codes, headers and bodies for `/`, `/healthz`, `/metrics` (401 with `WWW-Authenticate: Bearer`, 404 without a token) and the WebSocket path, and the Prometheus text (same names, help, order).

Config: the Worker reads the Rust relay's environment variable names, with the same defaults and clamps, as Worker vars (`wrangler.jsonc`) and secrets.

| Variable | On Workers |
| --- | --- |
| `BIRDSONG_RELAY_TTL_DAYS`, `_IDLE_DEVICE_DAYS`, `_MAX_FRAME_BYTES`, `_MAILBOX_BYTES`, `_MAILBOX_FRAMES`, `_STORE_MAX_BYTES`, `_CONNECTS_PER_MINUTE`, `_MAX_CONNECTIONS_PER_IP`, `_REGISTRATIONS_PER_HOUR`, `_FRAMES_PER_SECOND`, `_BYTES_PER_SECOND`, `_WAKE_INTERVAL_SECS` | Vars, same meaning. |
| `BIRDSONG_RELAY_METRICS_TOKEN` | Secret. |
| `BIRDSONG_RELAY_APNS_KEY` | Secret: the `.p8` PEM text (`\n` escapes accepted). There is no `_FILE` form. |
| `BIRDSONG_RELAY_APNS_KEY_ID`, `_TEAM_ID`, `_TOPIC`, `_SANDBOX` | Vars, same meaning. |
| `BIRDSONG_RELAY_APNS_BASE_URL` | New, Worker only: another APNs base URL (tests, or an HTTP/2 forwarder; see below). |
| `_LISTEN`, `_DB`, `_TLS_CERT`, `_TLS_KEY`, `_TRUST_PROXY`, `_CLIENT_IP_HEADER`, `_MAX_PENDING`, `_METRICS_LISTEN`, `RUST_LOG` | Not used. Cloudflare terminates TLS and sets `CF-Connecting-IP`; storage is in the Durable Objects. |
| `BIRDSONG_RELAY_MAX_CONNECTIONS` | Not used (see gaps). |

## Known gaps

What differs from the Rust relay, and why:

1. **Pong order.** The runtime answers the exact text `{"t":"ping"}` at once, ahead of replies to messages sent before it. The Rust relay answers in order. The apps use ping only as a keepalive, so they do not notice. Tests that need a barrier send `{"t":"ping","barrier":true}`, which both relays handle in order. Answering pings in the object would wake it every 30 s per connected Mac, and cost duration.
2. **Close codes.** After a failed login, a login timeout or an idle close, both relays send a close frame with no status (the client sees 1005). When a newer login replaces a connection, or a message is over the frame limit plus 64 KiB, the Rust relay drops the TCP connection (1006). A Worker cannot do that: it closes with 1000 ("replaced by a newer login") or 1009 ("message too big"). The apps treat every close the same way.
3. **Idle timeout.** The Rust relay closes a logged-in connection that sends nothing for 120 s. The Worker checks this only when a frame arrives for that device. A silent connection is then closed and the device gets a wake push, as in the Rust relay. A periodic check would wake every session object every two minutes. Until then, a half-open connection keeps its per-IP session slot. At the per-IP cap the `Limiter` asks each recorded session whether it still has a socket and frees the dead ones.
4. **No global connection cap.** `BIRDSONG_RELAY_MAX_CONNECTIONS` guards one process's memory. Sessions here are separate objects, and a relay-wide counter would put one object in the path of every connect. Cloudflare's own limits and the per-IP limits apply. `MAX_PENDING` and the header and TLS timeouts are the edge's job; `pending_connections` and `pending_refused_total` are always 0.
5. **Store limit is approximate.** `BIRDSONG_RELAY_STORE_MAX_BYTES` is checked against a relay-wide total that each mailbox refreshes every 30 s (plus its own new frames). Under a burst from many devices the store can pass the limit by what was written in those 30 s.
6. **Metrics lag by about a second.** Counters and gauges reach `/metrics` when the objects send their changes (about once a second). No change is lost: changes wait in the object's storage until they are sent. One exception: if Cloudflare resets a session object without running its close handler, the `sessions` gauge stays one too high.
7. **Rate limits per connection.** The per-device frame and byte buckets live in the `Session` object's memory. A newer login replaces the old connection, so this is per device in practice. If the object leaves memory (only after it was idle for some seconds), the buckets start full, as they would be by then.
8. **Push concurrency.** The Rust relay has at most 64 pushes in flight and a queue of 8192 wake requests. Here each `Device` object sends its own pushes; there is no relay-wide cap or queue.
9. **APNs needs HTTP/2.** Apple's push service accepts only HTTP/2. The Worker sends pushes with `fetch()`, and the request shape is tested against a mock. Whether Cloudflare's outbound `fetch()` reaches `api.push.apple.com` over HTTP/2 could not be tested here (no account and no Apple key). Test it once after the first deploy (see below). If Apple refuses the requests, set `BIRDSONG_RELAY_APNS_BASE_URL` to a small HTTP/2 forwarder that you run elsewhere.
10. **Signature edge cases.** The Rust relay uses ed25519-dalek's `verify_strict`. The Worker uses WebCrypto Ed25519 and also refuses small-order public keys and small-order `R` points, like `verify_strict`. Signatures with non-canonical point encodings can still be judged differently. Devices sign with standard libraries and never make such signatures.
11. **JSON numbers.** JavaScript cannot tell `1` from `1.0`, so the Worker accepts `1.0` where serde wants an integer. Delivery ids are per mailbox (they start at 1 for each device) instead of relay-wide; clients only compare ids within one connection.
12. **Health check.** `/healthz` checks that the `MetricsStore` object answers (the Rust relay checks its SQLite file). Each check is one Durable Object request.
13. **Placement.** Each device object lives in one Cloudflare location, near where it was first used. A phone far from its Mac's region has some extra latency per frame.

## Deploy

You need a Cloudflare account. The Free plan runs SQLite-backed Durable Objects. The paid plan ($5 per month) raises the daily limits; see costs below.

```bash
cd deploy/relay/cloudflare
npm ci
npx wrangler login                         # opens a browser to sign in
npx wrangler deploy                        # creates the Worker and the Durable Object classes
openssl rand -hex 32 | npx wrangler secret put BIRDSONG_RELAY_METRICS_TOKEN
npx wrangler secret put BIRDSONG_RELAY_APNS_KEY < AuthKey_ABCDE12345.p8
```

Then set the APNs ids. Edit `BIRDSONG_RELAY_APNS_KEY_ID` and `BIRDSONG_RELAY_APNS_TEAM_ID` in `wrangler.jsonc` (they are not secret) and deploy again. Set `BIRDSONG_RELAY_APNS_SANDBOX` to `"1"` only for development builds of the iPhone app. Without the key, wake pushes are off.

The Worker is now at `https://birdsong-relay.<your-subdomain>.workers.dev`. Check it:

```bash
curl https://birdsong-relay.<your-subdomain>.workers.dev/healthz       # {"protocol":1,"status":"ok"}
BIRDSONG_RELAY_URL=wss://birdsong-relay.<your-subdomain>.workers.dev \
  cargo test -p birdsong-relay --test external -- --ignored --test-threads 1
```

(The external tests use `wss://` through the client library; the two plain-HTTP checks in `health_and_metrics` and `root_names_the_relay` need a `ws://` URL, so run those against `wrangler dev`.)

**Custom domain.** Add the domain (for example `trybirdsong.org`) to the same Cloudflare account as a zone. Uncomment the `routes` entry in `wrangler.jsonc` (`relay.trybirdsong.org`, `custom_domain: true`) and deploy. Cloudflare creates the DNS record and the certificate. The apps then use `wss://relay.trybirdsong.org`, the default in `RelayConfig`.

**Check APNs once.** Pair a development build of the iPhone app with `BIRDSONG_RELAY_APNS_SANDBOX=1`, put the app in the background, and send a message on the Mac. Then look at `pushes_sent_total` and `pushes_failed_total` in `/metrics`, or at the Worker's logs (`npx wrangler tail`). A failure logs Apple's answer, never the token.

**Metrics.** `GET /metrics` with `Authorization: Bearer <token>`. There is no private listener; give the token to the scraper.

**Logs.** Workers Logs are on (`observability` in `wrangler.jsonc`). The relay logs counts and errors only: never frames, tokens, keys or device ids.

**Change limits.** Edit the vars in `wrangler.jsonc` and deploy. Running sessions keep their sockets.

**Remove it.** `npx wrangler delete`. This deletes the Worker and all Durable Object data. Devices then pair again with the next relay.

## Costs

Pricing at the time of writing; check [Durable Objects pricing](https://developers.cloudflare.com/durable-objects/platform/pricing/).

- **Free plan:** 100,000 Durable Object requests per day, 13,000 GB-s duration per day, 100,000 SQLite rows written per day, 5 GB stored. When a daily limit is reached, objects do not start until 00:00 UTC.
- **Paid plan ($5 per month):** 1 million requests, 400,000 GB-s, 50 million rows written and 5 GB stored per month included; then $0.15 per million requests, $12.50 per million GB-s, $1.00 per million rows written, $0.20 per GB-month.

What the relay uses:

- A connection costs a few requests (the upgrade, the login). Incoming WebSocket messages count 20 to 1. Pings are answered by the runtime with no duration charge. Idle hibernated sessions cost nothing.
- A frame costs about three object requests (sender's session to the recipient's mailbox, the mailbox to the recipient's session, the session's fetch) and, counting its ack, roughly 10 to 20 SQLite rows written (the frame, its index entries, its deletion, metric counters). Most of the row writes are metric counters.
- So the Free plan carries roughly 5,000 to 10,000 frames per day: a few tens of active users, as a busy user's Mac sends a few frames per minute. The paid plan's included 50 million rows carry a few million frames per month.
- Storage: frames are deleted when acknowledged or after 30 days. One device object holds at most 64 MiB (the mailbox quota).

## Develop and test

```bash
npm ci
npx tsc --noEmit          # types
npx vitest run            # unit and integration tests in workerd (Miniflare)
npx wrangler dev --local  # the relay on http://127.0.0.1:8787, no account needed
```

`wrangler dev --local` reads secrets from `.dev.vars` (git-ignored), for example `BIRDSONG_RELAY_METRICS_TOKEN=local-test-token`. Run the Rust black-box tests against it:

```bash
npx wrangler dev --local --port 18787 &
BIRDSONG_RELAY_URL=ws://127.0.0.1:18787 BIRDSONG_RELAY_METRICS_TOKEN=local-test-token \
  cargo test -p birdsong-relay --test external -- --ignored --test-threads 1
```

The external tests make about 20 connections from one address; the default limit is 30 per minute. Wait a minute between runs, or start `wrangler dev` with `--var BIRDSONG_RELAY_CONNECTS_PER_MINUTE:1000`.

The vitest suites (`test/`):

- `proto.test.ts`: base64url and serde-compatible message parsing, frame headers, Ed25519 with small-order points, token buckets.
- `relay.test.ts`: HTTP routes and the metrics token; login, key pinning, login timeout, registration limits; store-and-forward, acks and redelivery, quota, unpaired and forged frames, oversized messages, revoke; the TTL alarm; idle-device forgetting; pairing slot limits and expiry; hibernation (sessions evicted mid-conversation); replaced logins; per-IP rate and session caps; metrics.
- `apns.test.ts`: the ES256 provider token (verified with the public key), its caching and re-signing, the request shape against a mock APNs, `410` and `403` handling, wake pushes with coalescing and the trailing alarm, no push to a connected phone, and the idle close that lets a push through.

The tests generate a throwaway APNs key per run (`vitest.config.ts`). No key is in the repository.
