# Omnibox — build status (2026-11-03)

Branch `beeper-connector` (pushed). Everything below is verified headless on
chang-m5 unless noted.

## Working and proven

**Messaging via Beeper (Discord, Instagram, Facebook, LinkedIn, WhatsApp,
Beeper/Matrix).** The local Beeper Desktop API is the backend, not Matrix
directly (Matrix was flaky).
- `BeeperClient` — REST wrapper; token from `$BEEPER_TOKEN` or the login
  keychain (`beeper-desktop-api` / `beeper`).
- `BeeperConnector` — maps chats/messages into the unified store.
- `OmniboxCLI` — the agent's read interface and a headless approval surface.

**Agent send gate (approval required).** `OutboxService` + `outbox`/`audit_log`
tables. A draft lands `pending` and only sends after approval — enforced in
code, not a prompt. **Discord is blocked** by policy (its bridge is a user
account; automated sends risk a ban). Unit tests 6/6 green.

**Mail — all four accounts.** Gmail x2 (schangchang.li@, shengchang7.li@),
UWO/Microsoft 365 (sli3244@uwo.ca), Fastmail (hi@chang.work). OAuth refresh
tokens imported from Thunderbird; `AccountConfig.oauthProvider`
(`google`/`microsoft`/`fastmail`) selects the token endpoint. Microsoft rotates
refresh tokens on every use; the resolver persists the new one. Verified for
all four: refresh → XOAUTH2 → `SELECT INBOX`. UWO is read-only for now:
Microsoft SMTP needs STARTTLS on 587 and `SMTPClient` only does implicit TLS.

**`omnibox mcp` — agent interface with the gate built in.** Stdio MCP server
with tools `list_accounts`, `list_chats`, `read_chat`, `list_mail`, `read_mail`,
`draft_message`, `list_outbox`. There is no approve tool. Drafts look up the
chat's real network from Beeper, and approval re-checks it before sending, so a
Discord chat is refused even if the caller lies about the network.

Live e2e done: a real message drafted → approved → sent to the "Note to self"
chat → confirmed on read-back. Discord refused. No message sent to any real
contact.

## How to use it today (headless, on m5)

```bash
cd ~/Personal/birdsong && swift build --product OmniboxCLI
export BEEPER_TOKEN=$(security find-generic-password -s beeper-desktop-api -a beeper -w)
BIN=.build/debug/OmniboxCLI
$BIN accounts
$BIN chats --limit 40
$BIN read "<chatID>" --limit 20
$BIN mail [--account fastmail] [--limit 15]
$BIN mail-read <account> <uid>
$BIN draft "<chatID>" "your message"   # queues pending; network looked up live
$BIN outbox --pending
$BIN approve "<id>"      # sends; Discord is refused
$BIN reject  "<id>"
```

Re-run the checks:
`./scripts/beeper-e2e/run.sh` (live send to Note-to-self) and
`./scripts/mail-check/run.sh` (Gmail OAuth).

## Not done / known limits

- **The SwiftUI app's Beeper features can't run under the machine rules yet.**
  The Beeper API is localhost-only on m5, and a GUI window on m5 is off-limits
  for the agent; chang-m2 can't reach m5's local API. The app builds and the
  approval UI (`OutboxView`, Cmd-Shift-E) compiles, but you run the GUI
  yourself on m5, or we expose Beeper to m2. The **CLI is the working Beeper
  surface today.**
- **Register the MCP server** (installed at `~/.local/bin/omnibox`):
  `claude mcp add omnibox -s user -- ~/.local/bin/omnibox mcp`. Remove the raw
  `beeper` MCP entry if you want the agent to have no ungated send path.
- UWO send needs STARTTLS in `SMTPClient`.
- Mail drafts through the approval gate aren't wired yet (chat drafts are).
- iMessage connector not started.
- Matrix crypto build was broken on this machine; fixed both bugs
  (`arm64`→`aarch64`, binding-generator bin name) so the full package links.

## Config

`~/Library/Application Support/Omnibox/config.json` now has Beeper + the two
Gmail accounts; secrets are 0600 files under `Omnibox/secrets/`. A timestamped
backup of the previous config sits beside it.
