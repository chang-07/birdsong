#!/bin/zsh
# Renders the inbox, the Accounts sheet and the onboarding pages to PNG files.
#
#   scripts/snapshot-headless.sh [output-dir]      (default /tmp/birdsong-headless)
#
# It draws to memory. No window opens and no app starts, so it is safe on a Mac in use.
# It uses a throwaway data dir with two demo accounts, never the real one.
# BIRDSONG_SNAPSHOT_HEIGHT sets the window height (default 820, smallest 520).
set -euo pipefail

ROOT="${0:A:h:h}"
OUT="${1:-/tmp/birdsong-headless}"
HOME_DIR="$(mktemp -d)"
trap 'rm -rf "$HOME_DIR"' EXIT

cat > "$HOME_DIR/config.json" <<'JSON'
{
  "accounts": [
    {"id": "demo-mail", "kind": "demo", "label": "Demo Mail", "address": "you@demo.example", "presentsAs": "email"},
    {"id": "demo-chat", "kind": "demo", "label": "Demo Chat", "address": "@you:demo.omnibox", "presentsAs": "matrix"}
  ]
}
JSON

mkdir -p "$OUT"
cd "$ROOT"
BIRDSONG_HOME="$HOME_DIR" BIRDSONG_SNAPSHOT_DIR="${OUT:A}" \
    cargo test -p birdsong-app --features snapshot --bin birdsong-app headless::render_scenes -- --ignored --exact
ls "$OUT"
