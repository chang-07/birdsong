# Birdsong status (2026-12-25)

Birdsong is a Rust workspace (`crates/*`) with a GPUI macOS app and a command-line tool. The original Swift app (Omnibox) has been deleted. This page says what works now and what is unfinished. [README.md](../README.md) covers building and running.

## Working

- **Sources.** IMAP/SMTP mail with password or OAuth (Google, Microsoft 365, Fastmail), Apple Mail, iMessage/SMS, Beeper through Beeper Desktop's local API, Matrix with end-to-end encryption, and Calendar (Calendar app, Google, Outlook, read-only). Demo accounts are built in.
- **Outbox approval gate.** Drafts from the assistant, the MCP server or auto-draft land as `pending` in the outbox. Only a person approves them, in the app (⌘5); `birdsong approve` refuses. The MCP server has no approve tool. Approval cards show To, Cc, subject and account from the stored envelope. "Send all" asks for confirmation and sends one draft at a time, stopping at the first failure. Sends interrupted by a quit are marked failed on the next launch.
- **MCP server.** `birdsong mcp` serves search, list/read for chats, mail and events, the three draft tools and `list_outbox`. `mark_read` is only offered when the server is started with `--allow-mark-read`; the app's own assistant never gets it. The MCP host app (Terminal, Claude) needs its own Full Disk Access for the iMessage, WhatsApp and Apple Mail tools.
- **Assistant.** Ask, summarize and suggest-reply run Claude Code with the MCP server as its only tool source. Auto-draft is off by default, and onboarding says message text goes to Anthropic. Birdsong check-ins are on by default (see Privacy in the README).
- **Built-in chat connectors (Beta).** Telegram (MTProto through `grammers`), Slack (Web API with a user token), Microsoft Teams (Graph) and Google Chat (Chat API) live in `crates/chats`. Each needs a one-time app registration by the user. They are marked Beta ("tested with sample data only"): tested only with canned API data, not yet against real accounts. The CLI and MCP server read their chats from the store (`crates/cli/src/builtin.rs`). WhatsApp, Instagram, Messenger and Discord stay on Beeper, because they have no official API for personal chats.
- **WhatsApp (local).** `crates/local/src/whatsapp` reads WhatsApp for Mac's own database and hands sends to the WhatsApp app (draft only: the person presses Send). Tested against fixtures and once against a real WhatsApp for Mac database (`examples/whatsapp_probe.rs`, counts only). Chats with people who are not in WhatsApp's address book have no phone number, so their drafts go to the clipboard. Message types Birdsong does not show (system notices, polls and some others) are skipped, so a few unread items can be missing.
- **Settings and themes.** Settings (⌘,) has General, Appearance, Assistant, Privacy, Accounts, Shortcuts and About sections and replaces the On/Off items in the Birdsong menu. Appearance follows the system or is fixed to Light or Dark, with five dark themes (Black, Graphite, Slate, Dusk, Forest), three light themes (White, Paper, Mist) and seven accents (Sky, the default, plus Blue, Teal, Green, Orange, Pink and Mono) that color unread marks, focus, the assistant and your own bubbles; the choice is saved as `appearance.theme` in user defaults. Accounts no longer has a default shortcut. Not yet checked on screen: the snapshot scenes `15-settings-*` to `25-*` need a run on a Mac with a screen.
- **Drafts to approve.** Each draft shows its recipient, network, who wrote it and its age; chat drafts show as the bubble they will become, email drafts with To, Cc and Subject. Discard is on the left, Edit and Send on the right.
- **Backgrounds and chat look.** The home screen shows a smooth sky (Moonlight, with a dawn version on light themes), Aurora color fields in the accent, Quiet, or None; pick one in Settings > Appearance. Chats and assistant replies show a still, quieter version. Both kinds of conversation use the same bubbles (14 pt, 18 pt corners with a tail), the same composer and the same send button.
- **Full Disk Access.** Onboarding has a guided step that checks by itself. While the app runs it checks every 15 seconds and shows a banner when iMessage or Apple Mail cannot read their data.
- **Discord.** Sends through Beeper are allowed. The old policy block was removed; a draft to a Discord chat carries a warning that Discord may ban accounts that send automated messages.
- **Mail.** STARTTLS on port 587 works, so Microsoft 365 accounts can send as well as read. Refresh tokens that rotate (Microsoft, Fastmail) are saved under a lock shared by the app and the CLI.
- **Release packaging.** `scripts/bundle-rs.sh` builds a universal app (arm64 and x86_64, joined with `lipo`) with `MACOSX_DEPLOYMENT_TARGET=14.0`; `BIRDSONG_ARCH=native` builds only the host arch. CFBundleShortVersionString comes from the workspace version and CFBundleVersion from the git commit count. `scripts/notarize.sh` signs with a Developer ID, notarizes and builds the DMG. The app is MIT licensed (`LICENSE`); `THIRD_PARTY_NOTICES` (from `scripts/third-party-notices.sh`, which runs `cargo about`) is bundled in `Contents/Resources` and opens from Settings › About › Licenses and Help › Third-Party Licenses.
- **Logs and crash records.** Logs go to stderr and to `~/Library/Logs/Birdsong/birdsong.log`, rotated at about 5 MB with one older file kept. The default level is `warn` for Birdsong's crates and `error` for the rest; `RUST_LOG` overrides it. A panic hook writes the panic message, location and a backtrace to the log. Help › Reveal Logs in Finder and Settings › About › Reveal Logs show the folder.
- **Update check.** `crates/app/src/update.rs` asks GitHub for the latest release of `chang-07/birdsong` at launch (at most once a day, stored as `update.lastCheck` in user defaults) and from Birdsong › Check for Updates… or Settings › About. A newer `vX.Y.Z` tag opens a dialog whose Download button opens the release page; the launch check shows that dialog once per version. Nothing is installed automatically and network errors are silent at launch.
- **CLI.** It shares IMAP, MIME and OAuth code with the app through the mail crate. The golden tests in `crates/cli/tests/golden.rs` pin its output.

## Checks (2026-12-25, this branch)

- `cargo clippy -p birdsong-app --all-targets`: no warnings.
- `cargo test -p birdsong-app`: 135 passed, 0 failed, 9 ignored.
- `scripts/bundle-rs.sh` cross build for `x86_64-apple-darwin` compiles; `lipo -info` shows both architectures.

## Unfinished or known limits

- **The Omnibox-to-Birdsong rename is new and only tested on temp dirs.** Data folder, database file, bundle id (`work.chang.birdsong`), CLI (`birdsong`, with `omnibox` and `OmniboxCLI` kept as links), MCP server name and Keychain service names all moved. The migration code is in `crates/core/src/paths.rs` and `crates/app/src/migrate.rs`. It has not been run on a real data folder yet. See "Upgrading from the Omnibox build" in the README.
- **The database rename can wait.** It needs the app to be the only process using the file, so an `omnibox mcp` that Claude Code left running delays it to a later launch. Until then the old file name is used.
- **Changing the bundle id reset macOS permissions** (Full Disk Access, Contacts, Automation, Calendars, notifications) and Open at Login. They have to be granted again.
- **The CLI keeps its own small HTTP client** (`crates/cli/src/http.rs`, `net.rs`) for the Beeper and calendar GET requests. The mail crate has no generic HTTP client to replace it with.
- **Beeper needs Beeper Desktop running on the same Mac.** Its API listens on localhost only.
- **Calendar is read-only.** Birdsong cannot create or change events.
- **macOS only.** There is no Linux or Windows build.
- **Screenshots need a Mac with a screen.** The snapshot scenes open a window. They have not been run since the script was rewritten for the Rust app.
- **Updates are manual.** The update check only tells you about a new release; you download the DMG and replace the app yourself.
- **The universal build has only been compiled, not run, on an Intel Mac.**
- **Secrets are files, not Keychain items.** They are in `secrets/` with mode 0600. The CLI can still read an older Keychain entry and copies it into the files.

## Not planned here

`docs/agent-spec.md` is the original Swift-era design note. Its architecture sketch (`OmniboxKit`, `omnibox-mcp`, `omniboxd`) no longer matches the code; the outbox and safety sections still describe the intent.
