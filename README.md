# Birdsong

One inbox for email and Matrix. A native macOS app that pulls every inbound
conversation — IMAP mailboxes and Matrix rooms — into a single timeline you can
read, search, and reply to without switching apps.

Native Swift and SwiftUI, no third-party dependencies: Network.framework for
IMAP/SMTP, URLSession for the Matrix client-server API, and the system SQLite
for storage and search.

## Build and run

```bash
./scripts/bundle.sh && open Birdsong.app
```

That produces a real `Birdsong.app` you can move to `/Applications`. It builds
with SwiftPM and assembles the bundle by hand, so only the Command Line Tools
are required — no full Xcode install.

Run the tests with:

```bash
./scripts/test.sh
```

## First launch

Omnibox ships with two credential-free demo accounts — one presenting as email,
one as Matrix — so the unified inbox is populated the moment you open it. They
generate live traffic every 45–70 seconds so you can watch messages land.

Configuration lives at:

```
~/Library/Application Support/Omnibox/config.json
```

Replace the demo entries with real accounts and relaunch.

### An IMAP mailbox

```json
{
  "id": "fastmail",
  "kind": "imap",
  "label": "Fastmail",
  "address": "you@example.com",
  "displayName": "Your Name",
  "mailbox": "INBOX",
  "backfill": 150,
  "imap": { "host": "imap.fastmail.com", "port": 993, "user": "you@example.com", "password": "…" },
  "smtp": { "host": "smtp.fastmail.com", "port": 465, "user": "you@example.com", "password": "…" }
}
```

Use an app-specific password wherever the provider offers one. `smtp` is
optional — without it the account is read-only and replies are refused with a
clear message rather than failing silently.

### A Matrix account

```json
{
  "id": "matrix-org",
  "kind": "matrix",
  "label": "Matrix",
  "address": "@you:matrix.org",
  "homeserver": "https://matrix.org",
  "password": "…"
}
```

Supply `accessToken` instead of `password` if you already have one; when you log
in with a password the resulting token is cached so later launches skip the
login round trip.

## What it does

- **One timeline.** Every conversation from every account, ordered by activity,
  with a colour chip identifying the source.
- **Real threading.** Mail threads on the RFC 5322 `References` root rather than
  on subject lines, so replies group correctly and `Re:` chains stay together.
  Matrix threads by room.
- **Search across everything.** SQLite FTS5 over every message from every
  account, with prefix matching so results narrow as you type.
- **Reply in place.** Sends via SMTP for mail and the Matrix send API for rooms,
  from the same composer.
- **Read state that travels.** Marking a conversation read locally also pushes
  an IMAP `\Seen` flag or a Matrix read receipt upstream.
- **Archive, mute, unread filters**, a dock badge, and notifications for new
  inbound traffic while the app is in the background.

Live sync uses IMAP `IDLE` and Matrix `/sync` long-polling, both with
exponential backoff and automatic reconnection.

## Layout

```
Sources/OmniboxKit/     the engine — no UI code
  Models.swift          the shared shapes an email and a room message collapse into
  Database.swift        thin wrapper over the system SQLite
  MessageStore.swift    schema, the unified feed query, FTS search
  Connector.swift       the protocol every source implements
  IMAPClient.swift      IMAP4rev1 subset: login, select, fetch, store, idle
  SMTPClient.swift      implicit-TLS SMTP, plus the RFC 5322 message builder
  MIME.swift            header/multipart/encoding parsing and thread keys
  IMAPConnector.swift   mailbox → unified store
  MatrixConnector.swift client-server API → unified store
  DemoConnector.swift   credential-free account for a populated first launch
  SyncEngine.swift      owns the connectors, publishes one change stream

Sources/Omnibox/        the SwiftUI app
Tests/OmniboxKitTests/  43 tests over the store, MIME, and the wire formats
```

Adding a source means implementing `Connector` and returning `IncomingMessage`
values; everything downstream — threading, search, unread, archive, the feed —
comes for free.

## Known limits

- SMTP requires implicit TLS (port 465). `STARTTLS` on 587 is not supported,
  because Network.framework cannot upgrade a live connection in place.
- Credentials sit in `config.json` (mode `0600`), not the Keychain.
- Matrix end-to-end encrypted rooms are not decrypted; encrypted messages will
  not appear as readable text.
- The bundle is ad-hoc signed. Distributing it to another Mac needs a real
  signing identity and notarisation.
