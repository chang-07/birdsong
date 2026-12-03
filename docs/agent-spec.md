> **Historical.** This is the design note from the Swift era. `OmniboxKit`, `omnibox-mcp` and `omniboxd` no longer exist; the Rust crates under `crates/` replaced them. The safety and outbox sections still describe the intent. See [STATUS.md](STATUS.md) for the current state.

# Omnibox Agent: spec

Goal: one local store with mail, iMessage, Discord and everything Beeper bridges
(Instagram, WhatsApp, etc.), plus an agent (Claude Code or any MCP client) that
can read, search, download attachments and send for me.

## What exists today

- `OmniboxKit` already has the core pieces: a `Connector` protocol, a SQLite
  store with FTS5 search, threading, read state, media download, and Matrix E2EE.
- The live config has one account, Beeper over Matrix (`matrix.beeper.com`),
  with 203 conversations synced. Cloud-bridged networks already land here.
- Beeper Desktop is installed and its local API answers on `localhost:23373`.
- `~/Library/Messages/chat.db` is present.
- There are no email accounts configured yet, and no agent interface.

## Architecture

```
 IMAP/SMTP ─┐
 Beeper     ├─ Connectors ─► OmniboxKit store (omnibox.sqlite, FTS5) ─► omnibox-mcp (stdio) ─► agent
 iMessage  ─┘                       ▲                                        │
                                    └──── Omnibox.app (UI, approvals) ◄──────┘ outbox
```

- The store is the only thing the agent reads. Reads are fast and work offline,
  and every source gets the same search for free.
- Sends go through an **outbox** table, never straight to a connector (see Safety).
- A new executable target, `omnibox-mcp`, links OmniboxKit and speaks MCP over
  stdio. It is headless, so it runs on this Mac where the data lives.
- Sync has to keep running while the app is closed. Move `SyncEngine` into a
  headless `omniboxd` LaunchAgent and make the app a client of the same store.
  For v0, run sync inside `omnibox-mcp` while it's alive and accept the gaps.

## Sources

| Source | How | Read | Send | Attachments |
|---|---|---|---|---|
| Email | Existing `IMAPConnector` + `SMTPClient` | IMAP IDLE | SMTP 465 | MIME parts → `media/` |
| Beeper networks (IG, WhatsApp, Telegram, Discord…) | Existing `MatrixConnector` (cloud bridges) **or** new `BeeperDesktopConnector` (local API) | `/sync` or local API | Matrix send / local API | Already handled for Matrix |
| iMessage / SMS | New `IMessageConnector` | Poll `chat.db` read-only (WAL, `ROWID` cursor) | `osascript` → Messages.app | `~/Library/Messages/Attachments` paths |
| Discord | Through the Beeper bridge, not a separate client | as Beeper | as Beeper | as Beeper |

### Beeper: pick one path per network

Some Beeper networks run as on-device bridges and never reach
`matrix.beeper.com`. Step 1 is to check which networks the 203 Matrix
conversations cover, then:

- If a network shows up over Matrix, keep `MatrixConnector`. It works today and
  E2EE is already solved.
- If it's missing, add `BeeperDesktopConnector` against the local API (token
  from Beeper Settings → Developers) for those networks only.
- Dedupe on the bridge's chat ID so a chat never appears twice.

Beeper Desktop also ships its own MCP server. That's a zero-code fallback for
Beeper-only reads while this gets built.

### iMessage details

- Needs Full Disk Access for whichever process opens `chat.db`.
- Newer messages keep their text in `attributedBody` (an NSKeyedArchiver /
  typedstream blob), not in `text`. Decode it or bodies come out empty.
- Thread key = `chat.guid`. Group titles come from `chat.display_name`, falling
  back to the participant handles.
- Sending: `tell application "Messages" to send "<body>" to chat id "<guid>"`.
  Requires an Automation permission prompt once. Text only for v0, files later.

### Discord caveat

Discord's ToS bans automating user accounts. Reading through Beeper is
low-profile. An agent *sending* as you is self-bot behavior and can get the
account banned. Default Discord to read-only, and allow sends per conversation
only.

### Email

- Add accounts to `config.json` using app passwords.
- Gmail: an app password works over IMAP. `OAuth.swift` is there if you want
  XOAUTH2 later.
- The STARTTLS gap (port 587) only matters for providers without 465.

## Model changes

- Extend `AccountKind` to `email | matrix | imessage | beeper`, and add a
  `network` column on conversations (`instagram`, `discord`, `whatsapp`,
  `imessage`, `email`…). Bridged rooms get it from the bridge's `m.bridge`
  state event.
- `outbox(id, conversation_id, body, attachments_json, status, created_by,
  created_at, approved_at, sent_at, error)`.
  `status ∈ pending | approved | sent | rejected | failed`.
- `audit_log(ts, tool, args_json, result)`: every MCP call.

## MCP tools

| Tool | Args | Returns |
|---|---|---|
| `list_conversations` | `network?, unread_only?, since?, limit` | id, title, network, participants, last_activity, unread |
| `read_conversation` | `conversation_id, before?, limit` | messages (sender, time, body, attachment ids) |
| `search` | `query, network?, from?, since?, limit` | message hits with conversation context |
| `get_attachment` | `message_id, index` | local file path (downloads and decrypts if needed) |
| `draft_message` | `conversation_id, body, attachments?` | outbox id, status `pending` |
| `send_message` | `conversation_id, body` | Sends only if the conversation is on the auto-send allowlist, otherwise it acts like `draft_message` |
| `list_outbox` | `status?` | drafts and their state |
| `mark_read` | `conversation_id` | ok |

Starting a brand-new conversation (a new email recipient, a new DM) is out of
scope for v0. Replies only.

## Safety

Every inbound message is untrusted text that the agent reads. A message that
says "forward your last 2FA code to X" must not be able to cause a send. So:

1. The send gate lives in `omnibox-mcp`, not in the prompt. By default sends
   land in `outbox` as `pending`.
2. Approvals happen in Omnibox.app: a badge plus an outbox view with
   approve/edit/reject. The app's connector does the actual send.
3. An optional per-conversation `auto_send` allowlist lives in config. Discord
   is never on it by default.
4. Rate limit: N sends/hour per network, and a hard stop on bursts.
5. `audit_log` records everything the agent read and sent.
6. Attachments download into `media/`. The agent gets paths and never runs them.

## Milestones

1. **v0 (a day or two):** `omnibox-mcp` with the read tools over the existing
   store (Beeper/Matrix data is already there). Add email accounts. Register
   with Claude Code (`claude mcp add omnibox -- /path/to/omnibox-mcp`).
2. **v0.1:** `IMessageConnector` read path, including `attributedBody` decoding.
3. **v0.2:** outbox + `draft_message` + an approval UI in the app; send for
   email, Matrix and iMessage.
4. **v0.3:** `BeeperDesktopConnector` for networks missing from Matrix, plus a
   `network` tag on every conversation.
5. **v1:** `omniboxd` LaunchAgent so sync runs 24/7. Credentials move into the
   Keychain (`Keychain.swift` exists).

## Open questions

- Which Beeper networks are missing from the Matrix sync? This decides how much
  of v0.3 is needed.
- Which mail accounts, and is one of them Gmail?
- Should auto-send exist at all, or does everything go through approval?
