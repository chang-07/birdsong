#!/bin/zsh
# Uses the app as a new user does, over five starts, and saves a PNG of each page.
# See crates/app/src/journey.rs for the steps and checks.
#
#   scripts/journey-headless.sh [output-dir]      (default /tmp/birdsong-journey)
#
# It draws to memory: no window opens. HOME is a throwaway folder, so it never reads
# real messages, accounts or settings.
set -euo pipefail

ROOT="${0:A:h:h}"
OUT="${1:-/tmp/birdsong-journey}"
mkdir -p "$OUT"
OUT="${OUT:A}"
cd "$ROOT"
BIN="$(cargo test -p birdsong-app --features snapshot --bin birdsong-app --no-run --message-format=json 2>/dev/null |
    sed -n 's/.*"executable":"\([^"]*\)".*/\1/p' | tail -1)"
[ -x "$BIN" ] || { echo "error: the test build failed" >&2; exit 1; }

FAKE="$(mktemp -d)"
FAKE="${FAKE:A}"
trap 'rm -rf "$FAKE"' EXIT
touch "$FAKE/.birdsong-journey"
for part in 1_first_start 2_reopened_by_macos 3_daily_use 4_next_day 5_broken_config; do
    echo "== part $part"
    env -i PATH=/usr/bin:/bin TMPDIR="${TMPDIR:-/tmp}" HOME="$FAKE" BIRDSONG_HOME="$FAKE/Library/Application Support/Birdsong" \
        BIRDSONG_JOURNEY_DIR="$OUT" RUST_BACKTRACE=0 \
        "$BIN" "journey::part_$part" --ignored --exact --nocapture
done
ls "$OUT"
