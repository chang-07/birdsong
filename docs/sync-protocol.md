# Birdsong sync protocol (version 1)

This document describes how the Birdsong Mac app (the **hub**) and paired phones exchange data. The code is in `crates/sync` (`birdsong-sync`). The relay server is in `crates/relay`; [relay.md](relay.md) covers how to run it.

## Goals and roles

- The Mac is the hub. It reads every source (mail, iMessage, Matrix and the rest) into its store.
- A phone keeps a **replica**: a recent window of conversations, messages, drafts and accounts. It sends **commands** back to the hub: send a message, approve or discard a draft, mark read, archive, mute. In version 1 the phone never talks to chat services directly.
- Everything between devices is end-to-end encrypted. A relay or a network path carries only sealed frames. It does not learn message content, names, contacts, conversation titles or which conversation a frame is about.
- One hub can have several phones. Each phone can be revoked on its own.

The stack, from the bottom:

| Layer | What it does | Code |
| --- | --- | --- |
| Transport | Moves opaque frames between device ids. Relay (WebSocket) or P2P (iroh). | `transport/` |
| Frame | Seals one payload for one peer: header, padding, XChaCha20-Poly1305. | `frame.rs` |
| Link | Per-pair keys and replay protection (`SecureChannel`). | `frame.rs`, `pairing.rs` |
| Sync messages | Hello, batches, acks, commands, results. JSON. | `protocol.rs` |
| Hub / replica | Change feed, snapshots, flow control, command handling. | `hub.rs`, `replica.rs` |

## Keys and identities

Every device has a long-term **identity**, made on first use and never sent anywhere:

- an Ed25519 key pair (`sign`): signs pairing transcripts and relay logins;
- an X25519 key pair (`dh`): static Diffie-Hellman at pairing time.

The **device id** is the first 16 bytes of `SHA-256("birdsong-device-id" || ed25519_public_key)`. A relay checks that an id matches its key, so nobody can use an id without the key.

The hub keeps its identity and paired devices in a JSON file with mode 0600 (`HubState::save`, intended for the Birdsong `secrets/` folder). A phone keeps its identity and its link to the hub in the Keychain or a 0600 file (`PhoneState`).

Primitives (all from the RustCrypto and dalek projects): Ed25519 (`ed25519-dalek`, strict verification), X25519 (`x25519-dalek`, low-order points refused), HKDF-SHA256 (`hkdf`, `sha2`), XChaCha20-Poly1305 (`chacha20poly1305`), OS randomness (`getrandom`).

## Pairing

### The offer (QR code)

The hub makes a `PairingOffer`:

| Field | Size | Meaning |
| --- | --- | --- |
| version | 1 byte | `1` |
| pairing_id | 16 bytes | random |
| secret | 32 bytes | random, one-time |
| hub sign key | 32 bytes | Ed25519 public key |
| hub dh key | 32 bytes | X25519 public key |
| expires_at | 8 bytes, BE | unix seconds (default: 10 minutes) |
| relay_url | u16 BE length + UTF-8 | for example `wss://relay.trybirdsong.org`; empty for none |
| p2p_hint | u16 BE length + UTF-8 | opaque hint for a P2P transport (for example an iroh ticket); empty for none |
| hub_name | u16 BE length + UTF-8 | shown on the phone |

The QR payload is `BIRDSONG1:` followed by the RFC 4648 base32 (no padding) of those bytes. Upper-case base32 fits the QR alphanumeric mode. Decoders accept lower case, spaces and dashes, so the same text can be typed.

The offer contains the secret. The hub shows it on its own screen only and never sends it to the relay.

### Derived values

All HKDF calls use SHA-256, `salt = pairing_id`, `ikm = secret`:

| Name | info string | Use |
| --- | --- | --- |
| relay token | `birdsong/pair/v1/relay-token` | proves knowledge of the offer to the relay |
| request key | `birdsong/pair/v1/request` | seals the pair request |
| accept key | `birdsong/pair/v1/accept` | seals the pair accept |

The hub registers `SHA-256(relay token)` with the relay (`Transport::open_pairing`). The relay cannot derive the token or the keys from it.

### Exchange

```
phone                                   relay                                   hub
  | scan QR                                                                       |
  |-- PairPost(token, PairRequest frame) -->| SHA-256(token) matches open slot     |
  |                                         |-- frame ---------------------------->|
  |                                         |                verify, register device
  |                                         |<-- Grant(phone) ---------------------|
  |<-------------------------------------------- PairAccept frame -----------------|
  | verify hub signature, derive link keys                                         |
```

`transcript = SHA-256("birdsong/pair/v1" || pairing_id || hub_sign || hub_dh || phone_sign || phone_dh)`

**PairRequest** (frame kind 1, sealed with the request key, sender = phone, recipient = hub). JSON:

```json
{"proto":1,"device":{"sign":"<b64url>","dh":"<b64url>"},"device_name":"Chang's iPhone","platform":"ios","signature":"<b64url>"}
```

`signature` is the phone's Ed25519 signature over `transcript || "request"`.

The hub accepts it when the offer is open and not expired, the device id in the header matches the `sign` key, the signature verifies, and no other device has used this offer. A retry from the same device gets the same answer. An offer accepts at most 5 requests.

**PairAccept** (frame kind 2, sealed with the accept key, sender = hub, recipient = phone). JSON:

```json
{"proto":1,"hub_name":"Chang's Mac","signature":"<b64url>"}
```

`signature` is the hub's Ed25519 signature over `transcript || "accept"`. The phone checks it with the hub key from the QR code. This stops anyone who only knows the secret (for example someone who photographed the QR code) from posing as the hub.

### Link keys

```
root          = HKDF(salt = transcript, ikm = X25519(hub_dh, phone_dh) || secret, info = "birdsong/pair/v1/root")
hub→device    = HKDF(salt = transcript, ikm = root, info = "birdsong/pair/v1/hub->device")
device→hub    = HKDF(salt = transcript, ikm = root, info = "birdsong/pair/v1/device->hub")
sas           = first 4 bytes of HKDF(salt = transcript, ikm = root, info = "birdsong/pair/v1/sas"), BE u32 mod 10^6
```

Both screens can show the 6-digit `sas` (as `123 456`). If they differ, someone else paired: revoke the device. After pairing, both sides drop the secret.

Every phone has its own link keys with the hub. There is no key shared by all phones: a revoked phone cannot read traffic to the others, and revocation needs no key rotation.

## Frames

Every transport carries the same sealed frame:

```
offset size  field
0      1     version          1
1      1     kind             1 = pair request, 2 = pair accept, 3 = data
2      16    sender           device id
18     16    recipient        device id
34     8     counter          u64 big-endian
42     24    nonce            random
66     ..    ciphertext||tag  XChaCha20-Poly1305 of the padded plaintext, AAD = bytes 0..66
```

- The header is authenticated (it is the AEAD associated data) but not secret. A relay reads `sender` and `recipient` to route.
- Plaintext is `u32 BE payload length || payload || zero bytes`, padded to 256 bytes, then the next power of two up to 64 KiB, then whole 64 KiB steps. The relay sees only this padded size.
- A frame is at most 1 MiB (`MAX_FRAME_LEN`), header and tag included.
- Data frames use the link key for their direction. Nonces are random (24 bytes), so a lost counter can never repeat a nonce.

### Counters and replay

The sender's counter is `max(previous + 1, unix time in microseconds)`. It always moves forward, even if a device loses its saved counter.

The receiver accepts each counter once. It remembers the last 512 counters it accepted. It refuses a counter it has seen, and any counter at or below the lowest one it remembers. After a restart it refuses everything at or below the highest counter it saved. Frames dropped this way are recovered by the sync layer (see Recovery).

A receiver also refuses data frames whose sender or recipient is not the link it holds. Frames from a device the hub does not know (never paired, or revoked) are dropped.

## Sync messages

Data-frame payloads are JSON objects with a `"type"` field. Receivers ignore unknown fields. Unknown message types decode as `unknown` and are ignored. Unknown command names decode as `unknown` and are answered with `unsupported`.

### Phone → hub

| type | fields | meaning |
| --- | --- | --- |
| `hello` | `proto`, `min_proto`, `session`, `cursor` (or null), `policy` | Sent on every connect and after a gap. "This is what I have." `session` is a new random u64 each time. |
| `ack` | `id` | Batch `id` (and all before it) is applied. |
| `command` | `id`, `issued_at`, `command` | Run a command. `id` is chosen by the phone (UUID). |
| `ping` | `nonce` | Liveness. |

### Hub → phone

| type | fields | meaning |
| --- | --- | --- |
| `batch` | `id`, `session`, `kind`, `records`, `cursor` | Records to apply, and the cursor the replica reaches. `session` echoes the `hello` it answers. |
| `command_result` | `id`, `outcome` | Result of a command. Sent again for a repeated `id`. |
| `revoked` | | This phone was unpaired. Wipe the replica and the link. |

Phone → hub also has `goodbye` (no fields): the person unpaired this phone on the phone. The hub forgets the device exactly as in Revocation below (and sends `revoked`, which the phone ignores because it already wiped itself). The phone sends it only while sync runs, waits up to 4 seconds for a connection, and wipes itself either way; if the hub never gets it, the phone stays in the hub's list until someone removes it there.
| `error` | `code`, `message` | For example `unsupported_version`. |
| `pong` | `nonce` | |

### Cursors and the change feed

The hub's store keeps a **change log** (`crates/core/src/changes.rs`). While sync is on, SQLite triggers add a row for every insert, update and delete of accounts, conversations, messages and outbox drafts. A message change also marks its conversation (its unread count changed). The log keeps one row per entity: a new change replaces the row with a higher `seq`. Because the triggers are in the database, writes from the app, the CLI and `birdsong mcp` are all logged.

A **cursor** is `{"epoch": "<id>", "seq": <n>}`:

- `epoch` changes each time the log is turned on. A cursor from another epoch is void.
- `floor`: rows with `seq <= floor` were compacted away. A cursor below the floor is void.

The hub compacts the log up to the lowest cursor that every active phone has acknowledged. Phones not seen for 30 days do not hold compaction back; they get a snapshot when they return.

### Hello and resume

On `hello` the hub checks the version range (see Versioning), then:

- if `cursor` has the current epoch and `floor <= seq <= latest`, it sends **changes** after `seq`;
- otherwise it sends a **snapshot**.

If nothing changed, the hub still sends one empty changes batch, so the phone knows it is up to date.

### Batches

`kind` is one of:

```json
{"mode":"snapshot","snapshot":17,"part":0,"last":false}
{"mode":"changes","from":{"epoch":"…","seq":120}}
```

**Snapshot.** Part 0 starts a new snapshot. Parts arrive in order. Snapshot records replace what the replica holds, whatever their `seq`. On the `last` part the replica drops every entity this snapshot did not name and sets its cursor to the batch cursor. A snapshot covers: all accounts; pending, approved and failed drafts plus drafts newer than the policy cutoff; the most recently active conversations (up to `max_conversations`) with activity after the cutoff, each with its newest messages (up to `max_messages_per_conversation`) after the cutoff. Snapshot records carry the log's latest `seq` at the start of the snapshot. Changes made during the snapshot follow as change batches.

**Changes.** The replica applies a changes batch only if its cursor equals `from`. It applies each record unless it already holds a newer `seq` for that entity. Then it sets its cursor to the batch cursor.

A replica should apply each batch atomically (one database transaction), so a crash never leaves half a batch.

### Records

```json
{"op":"upsert","seq":131,"entity":{"entity":"message","id":"…","conversation_id":"…", …}}
{"op":"delete","seq":132,"kind":"message","id":"…"}
```

Entity types (`entity` field): `account`, `conversation`, `message`, `draft`, and `event` (reserved for calendar events; version 1 hubs do not send it yet). Field lists are in `protocol.rs`. Message records carry attachment **metadata** only (file name, MIME type, size); attachment content and email HTML are not synced in version 1. Bodies are cut to the policy's `max_body_bytes` on a character boundary, and `truncated` is set.

A message older than the phone's cutoff is skipped in changes. Deletes are always sent.

### Replica policy

The phone sends its policy in `hello`:

| Field | Default | Meaning |
| --- | --- | --- |
| `max_age_days` | 30 | Leave out messages older than this. |
| `max_messages_per_conversation` | 200 | Newest messages per conversation. |
| `max_conversations` | 500 | Most recently active conversations in a snapshot. |
| `max_body_bytes` | 16384 | Cut longer bodies. |
| `include_drafts` | true | Send outbox drafts. |

The phone also trims its own replica with the same policy after each snapshot and every hour (`ReplicaStore::compact`).

### Flow control

The hub keeps at most 4 unacknowledged batches per phone and aims for at most 192 KiB of records per batch. One conversation always goes into one batch; if its messages would not fit in a frame, bodies are shortened further. The phone acks each batch it applies. When the phone stops acking (it went offline), the hub stops sending. If the oldest unacknowledged batch is older than 60 seconds, the hub rewinds to the phone's last acknowledged cursor.

Batch ids are unique per hub and grow over time. The phone uses them only in `ack`.

### Recovery

The transport may lose, repeat or reorder frames. The protocol recovers this way:

- The phone ignores batches whose `session` is not the one of its latest `hello`: they answer an older `hello`.
- A batch of the current session that does not fit (a changes batch whose `from` is not the replica's cursor, or a snapshot part out of order) is not applied. The phone sends a new `hello` with a new session, so the rest of the old session's batches are ignored and one gap causes one `hello`.
- The phone sends `hello` on every reconnect.
- Repeated frames are dropped by replay protection; a repeated batch would be ignored anyway.

### Commands

```json
{"type":"command","id":"6f1c…","issued_at":1766800000000,"command":{"cmd":"mark_read","conversation_id":"…","read":true}}
```

| cmd | fields | hub action |
| --- | --- | --- |
| `send_message` | `conversation_id`, `body` | Queues a draft with `created_by = "phone:<name>"` and sends it. The person typed it, so there is no separate approval step. |
| `approve_draft` | `draft_id`, `edited_body` (optional) | Edits the pending draft if asked, then sends it. |
| `discard_draft` | `draft_id` | Rejects the pending draft. |
| `mark_read` | `conversation_id`, `read` | |
| `archive` | `conversation_id`, `archived` | |
| `mute` | `conversation_id`, `muted` | |

Outcomes:

```json
{"status":"done","detail":"<optional>"}
{"status":"failed","code":"not_found","message":"no such conversation"}
```

Failure codes: `not_found`, `invalid_state`, `unsupported`, `send_failed`, `internal`, `outcome_unknown` (the Mac stopped during a send; it may or may not have gone out). Phones should decode unknown codes as a generic failure.

- **Idempotent.** The hub remembers the last 1024 results by (device, command id) in its saved state. A repeated id gets the stored result and the command does not run again.
- **Crash safe.** Before a command runs, the hub saves an "in progress" mark for it, and removes the mark when it saves the result. If the hub stops between the two (a crash or a force quit), the next start settles each marked command: a `send_message` or `approve_draft` may have gone out, so its stored result becomes `failed` / `outcome_unknown` ("check the chat") and it never runs again. Other commands give the same end state when they run twice, so they run again when the phone retries. If the mark cannot be saved, a send is refused with `internal`.
- **Retries.** The phone keeps each command until its result arrives. It resends unanswered commands on every `hello` and every 30 seconds.
- **Stale sends.** `send_message` and `approve_draft` older than 24 hours (by `issued_at`) fail with `invalid_state` instead of sending late.
- The effect of a command (read state, archive flag, draft status, a new outbound message) reaches the phone through normal change batches.

The hub runs commands through the `CommandHandler` trait. `StoreCommandHandler` changes the store directly and sends through a `Dispatcher` that the app supplies. Without a dispatcher, `send_message` and `approve_draft` answer `unsupported` and queue nothing. The app should wrap the handler so that `mark_read` also sends read receipts through the connector, as the app does for its own mark-read.

### Revocation

`Hub::revoke(device)`:

1. sends `revoked` to the phone (best effort; a relay keeps it in the phone's mailbox);
2. forgets the device's keys and cached command results;
3. calls `Transport::revoke_peer`, which removes the relay grant and deletes frames waiting for the hub from that phone.

After that, frames from the phone fail at the relay (not authorized) and, if delivered anyway, at the hub (unknown device). A phone that receives `revoked` wipes its replica and its link.

### Cancelling a pairing

`Hub::cancel_pairing` (`HubControl::CancelPairing`, the Mac's Cancel button) drops every open offer at once and calls `Transport::close_pairing`. The P2P transport closes its slots and cuts off unknown devices that are connected but not authorized. The relay protocol has no message to close a slot, so the relay keeps it until it expires, but pair requests that still come through match no offer and are dropped.

## Versioning

- **Frame version** (header byte 0) changes only if the frame layout changes. Receivers drop unknown versions.
- **Sync protocol version** (`PROTOCOL_VERSION`, now 1; `MIN_PROTOCOL_VERSION`, now 1). The phone sends `proto` (the newest it speaks) and `min_proto` (the oldest). The hub answers `error` / `unsupported_version` if the ranges do not overlap. The pair request and pair accept also carry `proto`.
- **Offer version** is the first byte of the QR payload (`BIRDSONG1:` prefix).
- **Relay protocol version** (`RELAY_PROTOCOL`, now 1) is in the relay's challenge and the client's auth.
- **P2P wire version** is in the ALPN (`birdsong/sync/1`) and the pairing hint prefix (`iroh1`).
- Adding optional fields, message types, command names or entity types does not need a version bump: older peers ignore them. Changing the meaning of an existing field does.

## The Transport trait (for transport implementers)

```rust
#[async_trait]
pub trait Transport: Send + Sync + 'static {
    fn local_id(&self) -> DeviceId;
    async fn send(&self, to: DeviceId, frame: Vec<u8>) -> Result<(), TransportError>;
    async fn recv(&self) -> Option<Inbound>;                 // Inbound { from: DeviceId, frame: Vec<u8> }
    fn subscribe(&self) -> broadcast::Receiver<TransportEvent>;
    fn state(&self) -> ConnectionState;                      // Connecting | Connected | Disconnected | Closed

    // Defaults are no-ops (or plain send) for transports that need nothing more:
    async fn authorize_peer(&self, peer: DeviceId) -> Result<(), TransportError>;
    async fn revoke_peer(&self, peer: DeviceId) -> Result<(), TransportError>;
    async fn open_pairing(&self, slot: &PairingSlot) -> Result<(), TransportError>;
    async fn close_pairing(&self) -> Result<(), TransportError>;   // hub: Cancel
    async fn prepare_pairing(&self, timeout: Duration) -> bool;    // hub: before an offer
    async fn send_pairing(&self, to: DeviceId, slot: &PairingSlot, frame: Vec<u8>) -> Result<(), TransportError>;
    async fn register_push_token(&self, token: &str) -> Result<(), TransportError>;
    fn pairing_hint(&self) -> Option<String>;               // hub: fills PairingOffer::p2p_hint
    fn peer_mode(&self, peer: DeviceId) -> Option<TransportMode>;  // the mode a peer was heard in

    async fn close(&self);
}
```

`TransportEvent` is `State(ConnectionState)`, `Rejected { to, reason }`, `PeerOnline(id)` or `PeerOffline(id)`. `TransportError` is `NotConnected`, `Closed`, `TooLarge`, `Backpressure`, `Rejected(reason)` or `Other(reason)`.

### Contract

A transport is a dumb, best-effort pipe for sealed frames. It never sees plaintext and needs no keys beyond its own identity.

A transport **may**:

- lose frames;
- deliver a frame more than once;
- deliver frames out of order.

A transport **must**:

1. carry each frame of up to 1 MiB unchanged, as an opaque byte string;
2. give the sender's `DeviceId` with each inbound frame (it may read it from the frame header with `FrameHeader::parse`; the receiver checks it against the AEAD anyway);
3. deliver a frame only to the device named as its recipient;
4. emit `State(Connected)` each time frames can flow again after a break, and `State(Disconnected)` when they cannot. The phone sends `hello` on `Connected`, so a missing event means a phone that does not resume;
5. return quickly from `send`. `Ok` means "accepted for delivery". Return `NotConnected` or `Backpressure` instead of blocking for a long time. A failed send is treated as a lost frame;
6. let one task call `recv` while other tasks call `send` (all methods take `&self`);
7. after `revoke_peer(p)`, stop carrying frames between this device and `p`;
8. after `authorize_peer(p)`, carry frames between this device and `p` in both directions;
9. never log frame bytes, push tokens or full device ids.

Pairing: the hub calls `open_pairing(slot)` when it shows a QR code. If the app passes no `p2p_hint` to `Hub::start_pairing`, the hub takes it from `Transport::pairing_hint`. The phone calls `send_pairing(hub, slot, frame)` to deliver its pair request before it is authorized. The hub then calls `authorize_peer(phone)` and sends the pair accept with plain `send`. A transport with no access control can ignore the slot and forward the frame.

## Peer-to-peer transport (iroh)

Feature `p2p` of `birdsong-sync` (off by default). Code: `transport/p2p.rs` (`IrohTransport`), `transport/fanin.rs`, `transport/mode.rs`. It uses [iroh](https://iroh.computer) 1.7.

"Peer-to-peer" means a direct QUIC connection between the Mac and the phone: on the same Wi-Fi, and across the internet with NAT hole punching. A relay helps only to set up the connection, or carries it when no direct path works. A relay then sees QUIC packets it cannot decrypt (iroh's TLS 1.3), and inside them Birdsong's own sealed frames.

### Identity

The iroh secret key is `Identity::ed25519_secret()`. The iroh `EndpointId` is then the device's public signing key, and `DeviceId::from_sign_key(endpoint_id)` gives the device id. QUIC/TLS authenticates that key on every connection, so the transport knows which device is at the other end without an extra handshake. The hub learns each phone's key at pairing; the phone has the hub's key from the QR code.

### Connections and wire format

- ALPN: `birdsong/sync/1`.
- The phone dials the hub and keeps one connection up. After a loss it retries with exponential backoff (250 ms up to 60 s, 25% jitter). If the hub refuses it (not authorized, revoked), it waits the full 60 s between tries.
- The hub only listens. It does not dial phones.
- Each side opens one unidirectional QUIC stream per connection and writes records:

| Record | Layout |
| --- | --- |
| frame | `0x01`, u32 BE length, frame |
| pair request | `0x02`, slot token (32 bytes), u32 BE length, frame |
| welcome | `0x03` |

- A length over 1 MiB (`MAX_FRAME_LEN`) or an unknown record type closes the connection.
- The side that accepts the connection sends `welcome` first, once the peer is authorized. The dialer counts the link as up only when the welcome arrives. So a refused or revoked phone never reports a short `Connected`.
- The sender id of an inbound frame is the authenticated peer of the connection, not the frame header.

### Access control

- The allow-list holds device ids. `authorize_peer` adds one; `revoke_peer` removes it and stops new frames. Frames already queued (the hub's `revoked` message) still go out; then the hub ends its stream, the phone closes the connection after it has read everything, and the hub closes with the "revoked" code if the phone has not closed within 2 seconds.
- The allow-list is in memory. A hub must authorize its paired devices again at every start; `hub_transport` does this from the list it gets.
- An unknown device may connect only while a pairing slot is open (`open_pairing`). On such a connection the hub accepts only `pair request` records with a valid, unexpired slot token, whose frame is a pair request (kind 1) from that device to the hub, at most 5 per connection. Any data frame closes the connection. If the hub does not authorize the device within 2 minutes, it closes the connection.
- The phone authorizes its hub with `IrohTransport::add_peer(hub_sign_key, hint)`, which also starts the dialer.

### Pairing hint

The hub puts its addresses in `PairingOffer::p2p_hint` (`IrohTransport::pairing_hint`):

```
iroh1;r=https://euc1-1.relay.n0.iroh.link./;a=192.168.1.20:51820;a=[2001:db8::5]:51820
```

`r` is the hub's home relay, `a` a direct address (at most 6). The endpoint id is not in the hint: it is the hub signing key, which the offer carries. Unknown fields are ignored. The phone stores the hint in `HubLink::p2p_hint` and uses it after restarts too. Call `IrohTransport::wait_online` (or `Transport::prepare_pairing`, which calls it) before making the offer, so the hint holds the relay URL; the Mac waits up to 5 seconds. Addresses in the hint can go stale; discovery (below) finds the hub again.

The Mac listens on a fixed UDP port (`IrohConfig::port`, on every IPv4 and IPv6 interface). It picks a free port the first time and keeps it in `HubState::p2p_port`, so the direct addresses in a phone's saved hint stay valid across restarts. If another app holds the port, the Mac moves to a new free one.

### Discovery and relays

| Mechanism | Hub | Phone | Setting |
| --- | --- | --- | --- |
| mDNS on the LAN, service `birdsong-sync` | announces | browses only | `IrohConfig::local_discovery` |
| n0 DNS (signed pkarr records at `dns.iroh.link`) | publishes | looks up | `IrohConfig::dns_discovery` |
| Relays | yes | yes | `IrohConfig::relays` |
| Port mapping (UPnP, NAT-PMP, PCP) | yes | yes | `IrohConfig::port_mapping` |

"Use only direct connections" (`SyncConfig::direct_only` on the Mac, `BirdsongSync::set_direct_only` on the phone, off by default) sets `RelayChoice::Disabled` and turns DNS discovery off. mDNS stays on.

The build features `p2p-mdns`, `p2p-dns` and `p2p-portmap` (all in `p2p`) can be left out of a build that needs to be smaller; `p2p-core` is the transport alone. Sizes of the iOS release library (`aarch64-apple-ios` cdylib of `birdsong-mobile`, `strip -x` in brackets): relay only 5.82 MB (4.99), with `p2p-core` 14.75 MB (11.94); `p2p-dns` adds 0.26 MB, `p2p-mdns` 1.16 MB, `p2p-portmap` 1.44 MB; all of `p2p` 17.59 MB (14.16). The parts are 2.8 MB of the 11.8 MB that P2P adds, and each one helps the devices connect, so the Mac and the iPhone ship with all of `p2p`.

`RelayChoice::Public` (the default) uses iroh's public relays. **number 0** (n0.computer), the company that develops iroh, runs them in North America, Europe and Asia-Pacific (`use1-1`, `usw1-1`, `euc1-1`, `aps1-1` `.relay.n0.iroh.link`). `RelayChoice::Custom(urls)` uses self-hosted `iroh-relay` servers instead; the Birdsong project may host one next to `birdsong-relay` later. `RelayChoice::Disabled` allows direct paths only. DNS discovery uses n0's DNS service also when the relays are custom: turn it off to keep all traffic off n0's servers.

What these services can see: a relay sees the endpoint ids (public signing keys) and IP addresses of the two devices, and the size and timing of encrypted packets. n0's DNS service stores the hub's endpoint id, home relay and IP addresses. mDNS shows the hub's endpoint id and LAN addresses to devices on the same network. None of them sees frame content.

### State events

- A device that dials no one (the hub) is `Connected` once it listens. It emits `PeerOnline` / `PeerOffline` per phone.
- A phone is `Connecting` until the first welcome, `Connected` while the link to the hub is up, and `Disconnected` after a loss. Each reconnect emits `Connected` again, so the phone sends `hello`.

### No store and forward

A direct link cannot deliver to a sleeping phone or a Mac that is off. `send` then returns `NotConnected`. That is fine: the phone sends `hello` when it reconnects and the hub resumes from its cursor; the phone retries unanswered commands. Push wake-ups need the relay mode.

### Choosing the transport

`TransportMode` is `Relay` or `PeerToPeer` (serde: `relay`, `peer_to_peer`).

- `phone_transport(mode, identity, hub_public, p2p_hint, options)` builds the phone's transport.
- `hub_transport(modes, identity, paired_devices, options)` builds the hub's. With more than one mode it returns a `FanInTransport`, so the hub listens on the relay and on P2P at the same time and phones in either mode reach it.

The Mac (`crates/app/src/iphone.rs`) listens in the chosen mode and in the mode of each paired phone (kept in `sync-phones.json`, learned from `Transport::peer_mode` when the phone pairs or is heard). It passes the paired device ids at every start, because the P2P allow-list is in memory. The pairing offer carries the relay URL when the hub listens on the relay and the P2P hint when it listens on P2P, so a phone in either mode can use the same QR code. The phone (`crates/mobile`) refuses at once a code that lacks its mode.

`FanInTransport`:

- merges inbound frames from all parts;
- sends on the part the peer was last heard on; if that fails or the peer was never heard, it tries every part. A duplicate is harmless (replay protection);
- sends `authorize_peer`, `revoke_peer` and `open_pairing` to every part;
- reports the best state of its parts and passes on every `Connected`.

### Tests

`crates/relay/tests/modes.rs` runs a hub on `hub_transport([Relay, PeerToPeer])` with a local `birdsong-relay` and iroh on loopback: one phone pairs per mode, both sync, a P2P phone sends a command and says goodbye, and a cancelled offer pairs nobody. `crates/mobile/src/sync_tests.rs` runs the phone's `BirdsongSync` in P2P mode against a loopback hub.

`crates/sync/tests/p2p.rs` runs two endpoints in one process over loopback, with relays, DNS discovery, mDNS and port mapping off (`IrohConfig::loopback()`): pairing, full sync, a command round trip, live changes, resume after a hub restart and after a phone restart, a revoked phone refused, and transport-level access control.

## What a relay or network observer can see

| Visible | Not visible |
| --- | --- |
| Device ids, and which devices are paired with each other | Names of people, devices, accounts or conversations |
| Frame count, padded size and time | Message text, subjects, contacts, attachments |
| IP addresses of connecting devices | Which conversation or command a frame carries |
| P2P: endpoint ids (public signing keys) of both devices, to an iroh relay, n0's DNS service and the LAN (mDNS) | |
| APNs push token, if the phone registers one | Keys (link keys never leave the devices) |
| `SHA-256` of a pairing token, then the token itself | The pairing secret or anything derived from it except the token |

## Known limits (version 1)

- **No forward secrecy after pairing.** Link keys are static. Someone who steals a device's saved state can read frames to that device that they recorded earlier. A future version can add a ratchet or periodic re-keying.
- **No short code.** Pairing needs the QR code, or typing the long `BIRDSONG1:` text. A short typed code would need a PAKE (for example SPAKE2) through the relay.
- **Attachments and email HTML are not synced.** Only metadata.
- **Calendar events** have a reserved record type but are not sent yet.
- **A send cut off by a crash has an unknown result.** The hub does not send it again (see Commands); the person checks the chat.
