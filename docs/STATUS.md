# Birdsong status (2026-12-03)

Birdsong is a Rust workspace (`crates/*`) with a GPUI macOS app and a command-line tool. The original Swift app (Omnibox) has been deleted. This page says what works now and what is unfinished. [README.md](../README.md) covers building and running.

## Working

- **Sources.** IMAP/SMTP mail with password or OAuth (Google, Microsoft 365, Fastmail), Apple Mail, iMessage/SMS, Beeper through Beeper Desktop's local API, Matrix with end-to-end encryption, and Calendar (Calendar app, Google, Outlook, read-only). Demo accounts are built in.
- **Outbox approval gate.** Drafts from the assistant, the MCP server or auto-draft land as `pending` in the outbox. Only a person approves them, in the app (⌘⇧E) or with `omnibox approve`. The MCP server has no approve tool. Approval cards show To, Cc, subject and account from the stored envelope. "Send all" asks for confirmation and sends one draft at a time, stopping at the first failure. Sends interrupted by a quit are marked failed on the next launch.
- **MCP server.** `omnibox mcp` serves search, list/read for chats, mail and events, the three draft tools, `list_outbox`, and `mark_read`. The app's own assistant runs with `mark_read` disallowed.
- **Assistant.** Ask, summarize and suggest-reply run Claude Code with the MCP server as its only tool source. Auto-draft is off by default, and onboarding says message text goes to Anthropic. Birdsong check-ins are on by default (see Privacy in the README).
- **Discord.** Sends through Beeper are allowed. The old policy block was removed; a draft to a Discord chat carries a warning that Discord may ban accounts that send automated messages.
- **Mail.** STARTTLS on port 587 works, so Microsoft 365 accounts can send as well as read. Refresh tokens that rotate (Microsoft, Fastmail) are saved under a lock shared by the app and the CLI.
- **CLI.** It shares IMAP, MIME and OAuth code with the app through the mail crate. The golden tests in `crates/cli/tests/golden.rs` pin its output.

## Checks (2026-12-03, main plus the cleanup branch)

- `cargo clippy --workspace --all-targets`: no warnings.
- `cargo test --workspace`: 321 passed, 0 failed, 9 ignored (live-network and manual fixtures).

## Unfinished or known limits

- **Names on disk still say Omnibox.** The data folder (`~/Library/Application Support/Omnibox`), `omnibox.sqlite`, the bundle id `com.omnibox.app`, the `omnibox` command, `OmniboxCLI`, the MCP server name `omnibox` and the Keychain service names are unchanged, because renaming them moves user data and resets macOS permissions. A separate change does that with a migration.
- **The CLI keeps its own small HTTP client** (`crates/cli/src/http.rs`, `net.rs`) for the Beeper and calendar GET requests. The mail crate has no generic HTTP client to replace it with.
- **Beeper needs Beeper Desktop running on the same Mac.** Its API listens on localhost only.
- **Calendar is read-only.** Birdsong cannot create or change events.
- **macOS only.** There is no Linux or Windows build.
- **Screenshots need a second Mac.** `scripts/snapshot-m2.sh` builds here and renders on chang-m2. It has not been run since it was rewritten for the Rust app.
- **Secrets are files, not Keychain items.** They are in `secrets/` with mode 0600. The CLI can still read an older Keychain entry and copies it into the files.

## Not planned here

`docs/agent-spec.md` is the original Swift-era design note. Its architecture sketch (`OmniboxKit`, `omnibox-mcp`, `omniboxd`) no longer matches the code; the outbox and safety sections still describe the intent.
