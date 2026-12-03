# Birdsong

Birdsong is a macOS app that puts mail, iMessage, Beeper chats, Matrix rooms and your calendar in one inbox. You read, search and reply in one window. An assistant built on Claude Code can read the same data and queue draft replies, but nothing is sent until you approve it in the app.

It is a Rust workspace with a GPUI front end. It began as a Swift app called Omnibox. The Swift code is gone, but some on-disk names (data folder, database file, bundle id, the `omnibox` command) still say Omnibox. [docs/STATUS.md](docs/STATUS.md) has the current state.

## Sources

| Source | How it connects |
| --- | --- |
| Mail (IMAP and SMTP) | Password, or OAuth sign-in for Google, Microsoft 365 and Fastmail. |
| Apple Mail | Reads the mail Mail.app already has in `~/Library/Mail`. Needs Full Disk Access. |
| iMessage and SMS | Reads `~/Library/Messages/chat.db` (Full Disk Access). Sends by asking Messages to send (Automation). |
| Beeper | Talks to Beeper Desktop's local API (`localhost:23373`) with an access token you create in Beeper's developer settings. Reaches WhatsApp, Instagram, Messenger, LinkedIn, Signal and the other networks Beeper bridges. |
| Matrix | Any homeserver, with end-to-end encryption. |
| Calendar | The Calendar app, Google Calendar, or Outlook. Read-only. |
| Demo | Two accounts with scripted messages, for trying the app without credentials. |

Add accounts from **Birdsong › Accounts…** inside the app.

## Build and run

You need a recent stable Rust toolchain (edition 2024) and the Xcode command line tools.

```bash
scripts/bundle-rs.sh out        # builds out/Birdsong.app (release)
open out/Birdsong.app
```

The script builds `crates/app` as the bundle executable and puts the command-line tool next to it as `Contents/MacOS/OmniboxCLI`. It signs with the first valid Apple Development identity it finds, or with `BIRDSONG_SIGN_IDENTITY` if set. With an ad-hoc signature, macOS forgets the permissions below on every rebuild.

The script installs nothing outside the output folder. To also copy the command-line tool to `~/.local/bin/omnibox`, run it with `BIRDSONG_INSTALL=1`.

## Tests

```bash
cargo test --workspace
cargo clippy --workspace --all-targets
```

`scripts/snapshot-m2.sh` renders the app's screenshot scenes on chang-m2. The app needs a screen and chang-m2 has no Rust toolchain, so the script builds here and copies the app over. The window opens on chang-m2, not on this Mac.

## Where things live

Everything is under `~/Library/Application Support/Omnibox/`:

- `config.json`: the account list (no secrets).
- `omnibox.sqlite`: the message store and the outbox.
- `secrets/`: passwords, OAuth refresh tokens and Matrix tokens, one file each, mode 0600.
- `media/`, `avatars/`, `link-previews/`, `crypto/`: caches and Matrix key state.

Set `BIRDSONG_HOME` to use a different folder. The tests and the snapshot script do this so they never touch your real data.

## Drafts, approval and the MCP server

Anything the assistant writes goes into an outbox as a pending draft. Open **Drafts to approve** (⌘⇧E) to read, edit, approve or reject each one. Approval is enforced in code: the draft tools only queue, and the MCP server has no approve tool. The `omnibox approve <id>` command exists for a person at a terminal.

`omnibox mcp` is a stdio MCP server for Claude Code or any other MCP client. Its tools:

- Read: `search`, `list_accounts`, `list_chats`, `read_chat`, `list_mail`, `read_mail`, `list_events`, `list_outbox`
- Queue drafts: `draft_message`, `draft_email`, `draft_email_reply`
- `mark_read`, which sends read receipts to other people. The app's own assistant is not allowed to call it.

Register it with Claude Code. If you built with `BIRDSONG_INSTALL=1`:

```bash
claude mcp add omnibox -s user -- ~/.local/bin/omnibox mcp
```

Otherwise point at the copy inside the app:

```bash
claude mcp add omnibox -s user -- /Applications/Birdsong.app/Contents/MacOS/OmniboxCLI mcp
```

## Permissions

macOS asks for most of these when the app first needs them:

- **Full Disk Access** (System Settings › Privacy & Security): to read iMessage and Apple Mail data. Add the app by hand; macOS does not prompt for this one.
- **Contacts**: names and photos for the people in your messages. Birdsong never changes contacts.
- **Automation** (Messages and Mail): to send the replies you approve and to mark Mail messages read.
- **Calendars**: to show events. Birdsong never changes events.

## Privacy

The assistant runs the `claude` command (Claude Code) on your Mac. When you ask it a question, summarize a thread or ask for a suggested reply, the message text it reads is sent to Anthropic.

- **Auto-draft replies** do the same in the background, so they are **off by default**. Turn them on from the Birdsong menu.
- **Birdsong check-ins** (a daily brief and nudges in the Birdsong chat, between 8:00 and 23:00) also run Claude Code and are **on by default**. Turn them off from the Birdsong menu if you do not want that.
- Birdsong has no server of its own. It talks to your mail, Matrix and Beeper providers directly, and the database stays on your Mac.

## Layout

| Crate | What it holds |
| --- | --- |
| `crates/core` | Store, outbox, config, secrets, the sync engine. |
| `crates/mail` | IMAP, SMTP, MIME, OAuth, Apple Mail. |
| `crates/matrix` | Matrix client, end-to-end encryption, Beeper. |
| `crates/local` | iMessage, contacts, calendar, demo accounts. |
| `crates/cli` | The `omnibox` command and MCP server. |
| `crates/app` | The GPUI app. |
