# Birdsong relay

`birdsong-relay` (`crates/relay`) is the small server behind **On-server sync**. Phones and the Mac connect to it over a WebSocket. It stores sealed frames for devices that are offline and forwards them when they connect. It cannot read them. The protocol is in [sync-protocol.md](sync-protocol.md).

The Birdsong project runs a relay at `wss://relay.trybirdsong.org` (the default in `RelayConfig`). Anyone can run their own and put its URL in the Mac's `config.json` (`"sync": {"relayUrl": "wss://relay.example.org"}`, then turn iPhone sync off and on in Settings › iPhone); the URL travels to the phone in the pairing QR code.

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

**What it logs:** start-up, sweep counts and errors. It never logs frame bytes, push tokens or full device ids. Set `RUST_LOG=debug` only for troubleshooting.

## Run it

```bash
cargo build --release -p birdsong-relay
BIRDSONG_RELAY_DB=/var/lib/birdsong-relay/relay.sqlite \
BIRDSONG_RELAY_TLS_CERT=/etc/letsencrypt/live/relay.example.org/fullchain.pem \
BIRDSONG_RELAY_TLS_KEY=/etc/letsencrypt/live/relay.example.org/privkey.pem \
  target/release/birdsong-relay
```

With Docker (build from the repository root):

```bash
docker build -f crates/relay/Dockerfile -t birdsong-relay .
docker run -d --name birdsong-relay -p 8443:8443 -v birdsong-relay:/data birdsong-relay
```

The container listens on port 8443 with plain HTTP. Put a TLS-terminating proxy (Caddy, nginx, a cloud load balancer) in front, or mount a certificate and set the two TLS variables. The client also accepts `ws://`, for local tests only; always publish a `wss://` URL.

Example Caddyfile:

```
relay.example.org {
    reverse_proxy 127.0.0.1:8443
}
```

With a proxy in front, set `BIRDSONG_RELAY_TRUST_PROXY=1` so rate limits use the client address from `X-Forwarded-For`. Do not set it when the relay is reachable directly: clients could then pick their own address.

### Configuration

All settings are environment variables. All are optional.

| Variable | Default | Meaning |
| --- | --- | --- |
| `BIRDSONG_RELAY_LISTEN` | `0.0.0.0:8443` | Address and port. |
| `BIRDSONG_RELAY_DB` | `relay.sqlite` | SQLite file. `:memory:` keeps nothing (tests). |
| `BIRDSONG_RELAY_TLS_CERT`, `BIRDSONG_RELAY_TLS_KEY` | unset | PEM certificate chain and key. Set both or neither. |
| `BIRDSONG_RELAY_TTL_DAYS` | `30` | Undelivered frames are deleted after this. |
| `BIRDSONG_RELAY_MAX_FRAME_BYTES` | `1048576` | Largest frame accepted (the protocol maximum is 1 MiB). |
| `BIRDSONG_RELAY_MAILBOX_BYTES` | `67108864` | Per-device mailbox size (64 MiB). |
| `BIRDSONG_RELAY_MAILBOX_FRAMES` | `20000` | Per-device mailbox frame count. |
| `BIRDSONG_RELAY_CONNECTS_PER_MINUTE` | `30` | WebSocket connections per IP address. Over the limit: HTTP 429. |
| `BIRDSONG_RELAY_FRAMES_PER_SECOND` | `50` | Frames per device, bursts up to 10×. |
| `BIRDSONG_RELAY_BYTES_PER_SECOND` | `4194304` | Bytes per device, bursts up to 4×. |
| `BIRDSONG_RELAY_TRUST_PROXY` | unset | `1` to read the client address from `X-Forwarded-For`. |
| `BIRDSONG_RELAY_IDLE_DEVICE_DAYS` | `180` | Forget devices with no grants, no frames and no login for this long. |
| `RUST_LOG` | `info` | Log level. |

## Endpoints

| Path | Use |
| --- | --- |
| `GET /healthz` | `200 {"status":"ok","protocol":1}` when the database answers, `503` otherwise. Use it for load-balancer and uptime checks. |
| `GET /v1/ws` | The device WebSocket. |
| `GET /` | A one-line description. |

## How it works

1. **Login.** On connect the relay sends a random 32-byte challenge. The device signs `"birdsong-relay-auth-v1" || challenge || device_id` with its Ed25519 key. The relay checks the signature and that the id is derived from the key. The first login registers the key; later logins must use the same key.
2. **Grants.** Frames flow only between devices with a grant. A grant is created by the hub (`grant`) after a phone posted a pair request to one of the hub's pairing slots. A device cannot grant itself access to another device's mailbox. Either side can remove the grant (`revoke`); that also deletes frames waiting from the other side.
3. **Pairing slots.** The hub opens a slot with the SHA-256 of a token derived from the QR secret (at most 8 open slots per device, at most 1 hour each). The phone posts its pair request with the token. A slot accepts at most 5 posts.
4. **Mailboxes.** Every accepted frame is stored for its recipient, then delivered at once if the recipient is connected. Delivery messages carry an 8-byte delivery id; the device acknowledges ids and the relay deletes those frames. Unacknowledged frames are sent again on the next connection. At most 64 frames are in flight per connection.
5. **Wake-up hook.** When a frame is stored for a device that is not connected and that registered a push token, the relay calls `WakeNotifier::wake` (at most once a minute per device). The default `NoopNotifier` does nothing. An APNs implementation would send a silent background push with no content; the app then connects and fetches. APNs credentials are not part of this version.
6. **Sweeper.** Every minute it deletes expired frames, slots and pair posts, idle devices, and idle rate-limit entries.

## Operations

- **Backups.** The database holds public keys, grants and undelivered ciphertext. Losing it means phones and Macs log in again automatically (keys are re-registered on first login), but grants are lost: devices must pair again. Back up `relay.sqlite` (and its `-wal` file) if you want to avoid that. A backup reveals nothing beyond the metadata listed above.
- **Scaling.** One process with SQLite handles many thousands of devices. Connections are pinned to one process (the notify map is in memory), so run one instance per database. To scale out, shard devices by id across instances behind a router, or replace `Db` with a shared store and a pub/sub for notifications.
- **Quotas.** A full mailbox makes the relay refuse new frames for that device (`quota_exceeded`). The hub then stops sending until the phone reconnects and acks; nothing breaks. Raise the limits for heavy users.
- **Upgrades.** Restarting drops connections; clients reconnect with backoff (250 ms to 60 s, with jitter) and resume. The relay protocol version is in the challenge; a client that does not speak it stops and retries slowly.
- **Abuse.** Per-IP connection limits and per-device frame and byte limits apply. Device registration is open (it costs a key pair), so put the relay behind a provider that absorbs floods if it is public.
