#!/bin/bash
# Verifies the mail OAuth path the app uses: loads the real config, and for each
# IMAP account refreshes an access token through CredentialResolver, then logs
# in over XOAUTH2 and selects the inbox. Read-only, headless, no secrets printed.
set -euo pipefail
cd "$(dirname "$0")/../.."
OUT="$(mktemp -d)/mailcheck"
swiftc -O -swift-version 6 -parse-as-library \
  Sources/OmniboxKit/Database.swift Sources/OmniboxKit/Models.swift Sources/OmniboxKit/Connector.swift \
  Sources/OmniboxKit/MessageStore.swift Sources/OmniboxKit/Outbox.swift Sources/OmniboxKit/Keychain.swift \
  Sources/OmniboxKit/OAuth.swift Sources/OmniboxKit/Configuration.swift Sources/OmniboxKit/CredentialResolver.swift \
  Sources/OmniboxKit/IMAPClient.swift Sources/OmniboxKit/LineConnection.swift Sources/OmniboxKit/MIME.swift \
  Sources/OmniboxKit/SMTPClient.swift Sources/OmniboxKit/StartTLSConnection.swift \
  scripts/mail-check/main.swift -o "$OUT"
"$OUT"
