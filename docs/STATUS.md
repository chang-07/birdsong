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

**Mail — Gmail (schangchang.li@, shengchang7.li@).** OAuth via the refresh
tokens imported from Thunderbird + Thunderbird's Google client. `CredentialResolver`
refreshes them from the file-store secret; `IMAPClient` authenticates XOAUTH2.
Verified: refresh → connect → XOAUTH2 → `SELECT INBOX` success, and the app's
`config.json → resolver → access token` path for both accounts.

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
$BIN draft "<chatID>" "your message" --network Instagram --title "…"   # queues pending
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
- **Mail: Fastmail (hi@chang.work) and UWO (sli3244@uwo.ca) are not wired.**
  `CredentialResolver` hardcodes Google's token endpoint; Microsoft/Fastmail
  need per-provider endpoints threaded through config. Their refresh tokens are
  extracted but not provisioned.
- **External agent via raw Beeper MCP bypasses the gate.** To keep approval
  enforced, the agent must draft through `OmniboxCLI`/the app, not send through
  the Beeper MCP directly. (A dedicated `omnibox-mcp` would close this.)
- iMessage connector not started.
- Matrix crypto build was broken on this machine; fixed both bugs
  (`arm64`→`aarch64`, binding-generator bin name) so the full package links.

## Config

`~/Library/Application Support/Omnibox/config.json` now has Beeper + the two
Gmail accounts; secrets are 0600 files under `Omnibox/secrets/`. A timestamped
backup of the previous config sits beside it.
