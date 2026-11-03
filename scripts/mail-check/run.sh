#!/bin/bash
# Verifies the mail OAuth path the app uses: loads the real config, and for each
# IMAP account asks CredentialResolver for an access token (reads the file-store
# refresh token and refreshes against the provider). Read-only, headless, no
# secrets printed. Fastmail/UWO need per-provider token endpoints (follow-up);
# today this passes for the Gmail accounts.
set -euo pipefail
cd "$(dirname "$0")/../.."
OUT="$(mktemp -d)/mailcheck"
swiftc -O -swift-version 6 \
  Sources/OmniboxKit/Database.swift Sources/OmniboxKit/Models.swift Sources/OmniboxKit/Connector.swift \
  Sources/OmniboxKit/MessageStore.swift Sources/OmniboxKit/Outbox.swift Sources/OmniboxKit/Keychain.swift \
  Sources/OmniboxKit/OAuth.swift Sources/OmniboxKit/Configuration.swift Sources/OmniboxKit/CredentialResolver.swift \
  scripts/mail-check/main.swift -o "$OUT"
"$OUT"
