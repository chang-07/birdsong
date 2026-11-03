#!/bin/bash
# Headless end-to-end test of the Beeper send gate against the live local API.
# Compiles only the crypto-free OmniboxKit sources (so it links without the
# Matrix crypto lib) plus the harness, then runs it. Sends ONE real message to
# a self-only "Note to self" chat and reads it back. No window; safe on any Mac.
#
# Usage:  BEEPER_TOKEN=$(security find-generic-password -s beeper-desktop-api -a beeper -w) ./scripts/beeper-e2e/run.sh
set -euo pipefail
cd "$(dirname "$0")/../.."
OUT="$(mktemp -d)/e2e"
swiftc -O -swift-version 6 \
  Sources/OmniboxKit/Database.swift Sources/OmniboxKit/Models.swift Sources/OmniboxKit/Connector.swift \
  Sources/OmniboxKit/MessageStore.swift Sources/OmniboxKit/Outbox.swift Sources/OmniboxKit/OutboxService.swift \
  Sources/OmniboxKit/BeeperClient.swift scripts/beeper-e2e/main.swift -o "$OUT"
: "${BEEPER_TOKEN:=$(security find-generic-password -s beeper-desktop-api -a beeper -w 2>/dev/null || true)}"
export BEEPER_TOKEN
"$OUT"
