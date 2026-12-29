# birdsong-mobile

The Rust side of the Birdsong iPhone app. It exposes a small API to Swift through
[UniFFI](https://mozilla.github.io/uniffi-rs/) (proc-macro style, no UDL file).

The Mac is the hub. The phone keeps a **replica** of the Mac's database
(`birdsong.sqlite`, the same schema as `birdsong-core`'s `Store`). This crate:

- opens the replica in a folder that the app passes in from its container;
- reads it for the UI: conversations, messages, search, drafts awaiting approval;
- queues the phone's changes (send, approve, discard, mark read, archive, mute) in a
  local command table, `mobile_commands`;
- tells the UI what changed, through a callback;
- pairs with the Mac and syncs with it (`BirdsongSync`), end-to-end encrypted, with
  `birdsong-sync`'s `PhoneClient`. See "Sync" below.

## Build for iOS

```sh
rustup target add aarch64-apple-ios aarch64-apple-ios-sim
scripts/build-ios-ffi.sh            # release; add --debug for a faster debug build
```

The script does these steps:

1. Builds `libbirdsong_mobile.a` for `aarch64-apple-ios` and `aarch64-apple-ios-sim`.
   Set `BIRDSONG_IOS_SIM_X86=1` to add an x86_64 simulator slice (for Intel Macs).
2. Runs the crate's own `uniffi-bindgen` binary (feature `bindgen`) in library mode
   on the device library. The bindings come from the metadata in that binary, so they
   always match it.
3. Packages `mobile/ios/Frameworks/BirdsongCore.xcframework`. Each slice has
   `Headers/birdsong_coreFFI/{birdsong_coreFFI.h,module.modulemap}`. The module map is
   in a subfolder, so it cannot clash with the module map of another xcframework.
4. Writes `mobile/ios/Sources/BirdsongCore/BirdsongCore.swift`.
5. Type-checks that Swift file against the simulator slice with `swiftc -typecheck`.
   It does not start a simulator or an app.

To use it in Xcode, add `BirdsongCore.xcframework` to the app target (Do Not Embed;
it is a static library), and add `BirdsongCore.swift` to the same target or to a
small Swift package that wraps both.

### What is committed

- **Committed:** the generated `BirdsongCore.swift`. With it, the Swift app can be
  read, reviewed and compiled against without a Rust toolchain. A change to the Rust
  API shows as a diff in that file in the same commit. Run the script after you change
  an exported item, and commit the new Swift file.
- **Ignored:** `mobile/ios/Frameworks/` (the xcframework, about 160 MB of static
  libraries) and everything under `target/`. Binaries do not belong in git. Build them
  with the script, locally or in CI.

The Swift file and the xcframework must come from the same build. UniFFI compares
API checksums at the first call and stops with an error if they differ. If you see
that error, run the script again.

## The Swift API

The namespace is `birdsong_core`. The Swift names are shown here.

```swift
let replica = try BirdsongReplica.open(directory: supportURL.path)  // creates birdsong.sqlite there

try replica.accounts() -> [Account]
try replica.counts() -> InboxCounts                       // includes draftsPending
try replica.conversations(filter: .inbox, accountId: nil, limit: 50, cursor: nil) -> ConversationPage
try replica.conversation(id:) -> ConversationSummary?
try replica.messages(conversationId:, before: nil, limit: 50) -> MessagePage   // oldest first
try replica.messageHtml(messageId:) -> String?
try replica.search(query:, limit:) -> [SearchResult]
try replica.pendingDrafts() -> [DraftItem]

// Commands. Each returns the command id.
try replica.sendMessage(conversationId:, body:)
try replica.approveDraft(draftId:, body: nil)             // body replaces the text when set
try replica.discardDraft(draftId:)
try replica.markRead(conversationId:, read: true)
try replica.setArchived(conversationId:, archived: true)
try replica.setMuted(conversationId:, muted: true)
try replica.queueCommand(command: OutboxCommand)          // the same, as one enum
try replica.queuedCommands(targetId: nil) -> [QueuedCommand]   // not yet delivered
try replica.retryCommand(id:) -> Bool                     // failed -> queued
try replica.dismissCommand(id:) -> Bool                   // delete a failed command

let sub = replica.subscribe(listener: myListener)         // keep `sub`; cancel() or release it to stop
```

Rules for the Swift side:

- **Paging.** `conversations` returns `nextCursor`. Pass it back to get the next page.
  It is `nil` on the last page. The order is `lastActivity` descending, with the id as
  the tie-break, so pages never repeat or skip a row. `messages` returns the newest
  page first. Pass the first message's id as `before` to get older messages, while
  `hasOlder` is true. `limit` is clamped to 1...500.
- **Threads.** Every call is synchronous and quick (local SQLite). Call `search`
  and the first page loads off the main actor. `ChangeListener.onChange` runs on the
  thread that made the change. Move to the main actor before you touch views.
- **Errors.** Every throwing call throws `MobileError`: `.Store` (database
  failure), `.NotFound` (unknown id) or `.Invalid` (empty body, bad cursor, draft no
  longer pending, decision already queued).
- **Changes.** `StoreChange` is `.conversations(ids:)`, `.messages(conversationId:)`,
  `.drafts`, `.commands` or `.all`. Reload only what is on screen.
- **Optimistic UI.** Mark read, archive and mute change the replica at once. A sent
  message is not written into `messages`: show the `queuedCommands(targetId:)` of a
  conversation as "sending" bubbles until the Mac's copy arrives. An approved or
  discarded draft disappears from `pendingDrafts()` while its command is on its way.
  It comes back if the command fails.
- **Approval.** Drafts are still approved only by a person. The phone approval
  is a command that the Mac carries out. The phone never sends anything itself.

## Sync

`BirdsongSync` (`src/engine.rs`) pairs this iPhone with the Mac and keeps the replica in
sync. It owns a small Tokio runtime. The Swift names are shown.

```swift
let sync = try BirdsongSync(replica: replica, keystore: KeychainKeyStore())

let check = try await sync.pair(payload: "BIRDSONG1:…", deviceName: "Chang's iPhone", mode: .relay)
// show check.confirmationCode ("042917" → "042 917") next to the Mac's code
try sync.confirmPairing(matches: true)   // false drops the pairing
try sync.start()                         // and sync.stop()
try sync.setMode(mode: .peerToPeer)      // or .relay; the pairing stays, sync restarts
try sync.setDirectOnly(on: true)         // P2P without n0's public relays and DNS discovery (off by default)
try sync.setRelayUrl(url: nil)           // nil: the relay from the pairing code, else wss://relay.trybirdsong.org
sync.syncStatus() -> SyncStatus          // state, mode, relayUrl, macName, macId, pairedAt, lastSync,
                                         // pendingCommands, lastError, directOnly
sync.setStatusListener(listener: l)      // SyncStatusListener.onStatus(status:), on a background thread
try await sync.unpair() -> Bool          // tells the Mac (goodbye) when it can, then stops, deletes keys
                                         // and link, wipes replica and queue; true when the Mac was told
try sync.registerPushToken(token: hex)   // APNs token, handed to the relay
try await sync.syncNow(timeoutMs: 25_000) -> Bool   // for BGAppRefreshTask and silent pushes
```

- **Keys.** The device identity and the link keys (with the replay counters) go
  through the Swift `KeyStore` callback (`load` / `store` / `remove`), which the app
  implements with the Keychain. Nothing secret is written to a file. Keys:
  `sync.identity`, `sync.hub-link`. A new identity is made after an unpair or a
  rejected confirmation code.
- **Confirmation.** `pair` runs the exchange and returns the 6-digit code. The link is
  saved only after `confirmPairing(matches: true)`.
- **Modes.** `SyncMode.relay` uses `birdsong-sync`'s relay client. `.peerToPeer` uses its
  iroh transport (`phone_transport`), which dials the Mac with the hint from the pairing
  code (saved in the link) and finds it again through mDNS and n0's DNS discovery.
  `setDirectOnly(on: true)` turns off n0's relays and DNS discovery. `pair` fails at once
  with `.Unavailable` when the Mac's code lacks the chosen mode.
- **Data.** Records from the Mac go into the replica's own tables through
  `src/replica_store.rs` (`ReplicaStore` for `birdsong-sync`): messages and email as
  text, attachment metadata only, no calendar events. Each batch is one transaction
  through `apply_remote`, so queued read, archive and mute commands stay applied.
  Phone-only tables: `mobile_sync_entities` (the hub's `seq` per entity, and the
  snapshot that named it) and `mobile_sync_meta` (cursor, last sync time, mode, relay
  URL, push token).
- **Commands.** Each queued command goes to the Mac under its queue id, which the Mac
  uses as its idempotency key. A retried failed command goes out as `<id>#<attempt>`,
  so the Mac runs it again instead of answering from its result cache. `Done` marks
  the command delivered; `Failed` marks it failed with the Mac's message. A send the
  Mac may or may not have made (`outcome_unknown`: the Mac stopped during it) is marked
  failed with "The Mac stopped while sending this. Check the chat to see if it was
  sent." and is never sent again on its own.
- **Revocation.** When the Mac removes the phone, the engine wipes the replica, the
  queue and the keys, and `syncStatus().state` becomes `.notPaired` with a `lastError`.
- **Errors.** `MobileError` gained `.NotPaired`, `.Unavailable(message)`,
  `.Sync(message)` and `.Keychain(message)`.

## The sync boundary

The boundary is `src/sync.rs`. It is Rust only and is not exported to Swift.
`crates/sync` links into the same static library. `src/engine.rs` is the engine that
plugs into it.

**Dependency direction.** `birdsong-mobile` will depend on `birdsong-sync`, not
the other way. `crates/sync` should depend only on `birdsong-core`. The glue
(`impl birdsong_mobile::SyncEngine for ...`) goes in this crate, or in a thin
adapter in `crates/sync` behind a feature flag, if that is easier.

### Plugging in

```rust
pub trait SyncEngine: Send + Sync {
    fn attached(&self, replica: Weak<BirdsongReplica>);  // keep the Weak; do not upgrade and store it
    fn commands_queued(&self);                            // must not block; wake the sender
}

replica.attach_sync(engine);   // Arc<BirdsongReplica>
```

`BirdsongSync::new` attaches a small engine that wakes the sync task when a command
is queued.

### In: apply remote changes

```rust
replica.apply_remote(|store: &Store| {
    store.upsert_account(&account)?;
    store.ingest_batch(&account.id, kind, &messages)?;
    store.set_archived(&conversation_id, archived)?;
    Ok(vec![StoreChange::Conversations { ids }, StoreChange::Messages { conversation_id }])
})?;
```

- Write with `Store`'s own methods. Do not replace the database file: the command
  table lives in the same file.
- After the closure, read, archive and mute commands that are still queued are
  applied again. This stops a snapshot from before the Mac saw a command from undoing
  it on screen.
- Return the changes that the UI must hear about, or `StoreChange::All` after a
  full resync. They go to every listener.
- `replica.store()` gives read access, for example to keep cursors in `sync_state`.

### Out: drain the outbox

```rust
let batch = replica.pending_commands(50)?;   // status = queued, ascending `seq`
// send them in order; the Mac carries each one out
replica.mark_delivered(&ids)?;              // the Mac has them; unknown ids are skipped
replica.mark_failed(&id, "why")?;            // the UI shows it, with retry and dismiss
replica.prune_delivered(cutoff_ms)?;         // housekeeping
```

Each `QueuedCommand` has a stable `id` (an uppercase UUID). Use it as the
idempotency key on the Mac, so a command that is delivered twice is carried out
once. The stored payload is the JSON of `OutboxCommand`, for example
`{"type":"send_message","conversation_id":"…","body":"hi"}`. A test pins this
shape, so the sync layer can carry it as it is.

### Table

```sql
mobile_commands(seq INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT UNIQUE, kind, target_id,
                payload JSON, status 'queued'|'delivered'|'failed', created_at, delivered_at, error)
```

This table is phone-only. It must not be replicated back to the Mac as a table.

## Tests

```sh
cargo test -p birdsong-mobile
```

The tests use a temp replica with fixture accounts, conversations and messages.
They cover paging, filters, search, drafts, the command queue, optimistic changes
against stale snapshots, listeners and the sync hooks. `src/sync_tests.rs` runs a real
hub (`birdsong-sync`'s `Hub` on a `birdsong-core` store) against `BirdsongSync` on the
in-memory transport: pair, confirm, snapshot, changes, a command round trip, a refused
command and its retry, restart, revocation and unpair.
