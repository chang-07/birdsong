# Birdsong

Birdsong is a macOS app that puts mail, iMessage, Beeper chats, Matrix rooms and your calendar in one inbox. You read, search and reply in one window. An assistant built on Claude Code can read the same data and queue draft replies, but nothing is sent until you approve it in the app.

It is a Rust workspace with a GPUI front end. It began as a Swift app called Omnibox; if you ran that build, read [Upgrading from the Omnibox build](#upgrading-from-the-omnibox-build). [docs/STATUS.md](docs/STATUS.md) has the current state.

## Sources

| Source | How it connects |
| --- | --- |
| Mail (IMAP and SMTP) | Password, or OAuth sign-in for Google, Microsoft 365 and Fastmail. |
| Apple Mail | Reads the mail Mail.app already has in `~/Library/Mail`. Needs Full Disk Access. |
| iMessage and SMS | Reads `~/Library/Messages/chat.db` (Full Disk Access). Sends by asking Messages to send (Automation). |
| Beeper | Talks to Beeper Desktop's local API (`localhost:23373`) with an access token you create in Beeper's developer settings. Reaches WhatsApp, Instagram, Messenger, LinkedIn, Signal and the other networks Beeper bridges. |
| Chat networks without Beeper | WhatsApp, Instagram, Messenger, Signal, Discord, Telegram, Slack, LinkedIn, X, Google Messages, Google Voice and Bluesky, through a helper program in the app (`birdsong-bridge`), one process per account. |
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

The script builds `crates/app` as the bundle executable (`Contents/MacOS/Birdsong`) and puts the command-line tool next to it as `Contents/MacOS/birdsong-cli`. The old names `OmniboxCLI` and `omnibox` are kept there as symlinks. It signs with the first valid Apple Development identity it finds, or with `BIRDSONG_SIGN_IDENTITY` if set. With an ad-hoc signature, macOS forgets the permissions below on every rebuild.

If `bridge/build.sh` exists, the script also builds the chat network helper, which needs Go, and puts it at `Contents/MacOS/birdsong-bridge`. Set `BIRDSONG_SKIP_BRIDGE=1` to leave it out.

To build in Birdsong's own Google and Microsoft sign-in, put the ids in `~/.config/birdsong/oauth.env` first; see [docs/oauth-registration.md](docs/oauth-registration.md). Without them, each person enters their own client ID in the app.

The script installs nothing outside the output folder. To also install the command-line tool as `~/.local/bin/birdsong` (with `~/.local/bin/omnibox` as a link to it), run it with `BIRDSONG_INSTALL=1`.

## Tests

```bash
cargo test --workspace
cargo clippy --workspace --all-targets
```

`scripts/snapshot-m2.sh` renders the app's screenshot scenes on chang-m2. The app needs a screen and chang-m2 has no Rust toolchain, so the script builds here and copies the app over. The window opens on chang-m2, not on this Mac.

## Where things live

Everything is under `~/Library/Application Support/Birdsong/`:

- `config.json`: the account list (no secrets).
- `birdsong.sqlite`: the message store and the outbox.
- `bridges/<account id>/`: one folder per chat network account, with its sign-in and the helper's database. Mode 0700.
- `secrets/`: passwords, OAuth refresh tokens (each with the client ID it belongs to) and Matrix tokens, one file each, mode 0600.
- `media/`, `avatars/`, `link-previews/`, `crypto/`: caches and Matrix key state.

Set `BIRDSONG_HOME` to use a different folder. The tests and the snapshot script do this so they never touch your real data.

## Drafts, approval and the MCP server

Anything the assistant writes goes into an outbox as a pending draft. Open **Drafts to approve** (⌘⇧E) to read, edit, approve or reject each one. Approval is enforced in code: the draft tools only queue, and the MCP server has no approve tool. The `birdsong approve <id>` command exists for a person at a terminal.

`birdsong mcp` is a stdio MCP server for Claude Code or any other MCP client. Its tools:

- Read: `search`, `list_accounts`, `list_chats`, `read_chat`, `list_mail`, `read_mail`, `list_events`, `list_outbox`
- Queue drafts: `draft_message`, `draft_email`, `draft_email_reply`
- `mark_read`, which sends read receipts to other people. The app's own assistant is not allowed to call it.

Register it with Claude Code. Point at the copy inside the app:

```bash
claude mcp add birdsong -s user -- /Applications/Birdsong.app/Contents/MacOS/birdsong-cli mcp
```

or, if you built with `BIRDSONG_INSTALL=1`, at the installed one:

```bash
claude mcp add birdsong -s user -- ~/.local/bin/birdsong mcp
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
- Birdsong has no server of its own. It talks to your mail, Matrix, Beeper and chat network providers directly, and the database stays on your Mac.
- **Mail server lookup.** For a provider that is not built in, Birdsong asks the mail domain itself for its settings, then the public database at `autoconfig.thunderbird.net`. It sends only the domain, never the address.

## Layout

| Crate | What it holds |
| --- | --- |
| `crates/core` | Store, outbox, config, secrets, the sync engine. |
| `crates/mail` | IMAP, SMTP, MIME, OAuth, Apple Mail. |
| `crates/matrix` | Matrix client, end-to-end encryption, Beeper. |
| `crates/bridge` | Runs the chat network helper and stores what it reports. The protocol is in [bridge/PROTOCOL.md](bridge/PROTOCOL.md). |
| `crates/local` | iMessage, contacts, calendar, demo accounts. |
| `crates/cli` | The `birdsong` command and MCP server. |
| `crates/app` | The GPUI app. |

## Upgrading from the Omnibox build

The first launch of this version renames things on disk. Nothing is deleted.

- **Data folder.** `~/Library/Application Support/Omnibox` is moved to `.../Birdsong`, and a symlink is left at the old path, so an older `omnibox` binary still finds its data.
- **Database.** `omnibox.sqlite` becomes `birdsong.sqlite`, but only when Birdsong is the one process using it. If an `omnibox mcp` that Claude Code started still has it open, the rename waits for a later launch. A symlink `omnibox.sqlite` is left behind.
- **Bundle id.** `com.omnibox.app` is now `work.chang.birdsong`. macOS treats this as a different app, so it asks again for Full Disk Access, Contacts, Automation, Calendars and notifications, and Open at Login has to be turned on again. Add the new app under Full Disk Access by hand. The Keychain may ask once to let the new app read the Matrix key passphrase; choose Always Allow.
- **Saved settings.** Shortcuts, zoom, link previews and auto-draft are copied from the old bundle id.
- **Claude Code.** Re-register the MCP server with the `claude mcp add birdsong` command above (and `claude mcp remove omnibox -s user` for the old entry). The tools are now named `mcp__birdsong__*`. Saved assistant conversations are kept: their history folder under `~/.claude/projects` is renamed with the data folder.
