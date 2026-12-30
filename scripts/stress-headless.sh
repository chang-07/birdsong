#!/bin/zsh
# Presses every shortcut from every page, types in every field, and sends random clicks
# and keys to the app. See crates/app/src/stress.rs. No window opens.
#
#   scripts/stress-headless.sh [output-dir]                (default /tmp/birdsong-stress)
#   scripts/stress-headless.sh [output-dir] <data-folder>  also opens every conversation of
#       that data folder. It works on a copy without accounts, so nothing connects or sends.
#
# BIRDSONG_ONLY_REAL=1 runs only that last part. BIRDSONG_SEEDS sets the random runs (default "1 2 3 4"), BIRDSONG_EVENTS their length.
set -euo pipefail

ROOT="${0:A:h:h}"
OUT="${1:-/tmp/birdsong-stress}"
REAL="${2:-}"
mkdir -p "$OUT"
OUT="${OUT:A}"
cd "$ROOT"
BIN="$(cargo test -p birdsong-app --features snapshot --bin birdsong-app --no-run --message-format=json 2>/dev/null |
    sed -n 's/.*"executable":"\([^"]*\)".*/\1/p' | tail -1)"
[ -x "$BIN" ] || { echo "error: the test build failed" >&2; exit 1; }

FAKE=""
trap '[ -z "$FAKE" ] || rm -rf "$FAKE"' EXIT
fresh() {
    [ -z "$FAKE" ] || rm -rf "$FAKE"
    FAKE="$(mktemp -d)"
    FAKE="${FAKE:A}"
    DATA="$FAKE/Library/Application Support/Birdsong"
    mkdir -p "$DATA"
    touch "$FAKE/.birdsong-journey" "$DATA/onboarded"
}
run() {
    env -i PATH=/usr/bin:/bin TMPDIR="${TMPDIR:-/tmp}" HOME="$FAKE" BIRDSONG_HOME="$DATA" BIRDSONG_CLAUDE=/usr/bin/false \
        BIRDSONG_JOURNEY_DIR="$OUT" BIRDSONG_SEED="${2:-1}" BIRDSONG_EVENTS="${BIRDSONG_EVENTS:-3000}" BIRDSONG_SHOTS="${BIRDSONG_SHOTS:-0}" \
        ${BIRDSONG_ROUGH:+BIRDSONG_ROUGH=1} "$BIN" "stress::$1" --ignored --exact --nocapture 2>&1 | grep -v '^$' || FAILED=1
}
demo() {
    fresh
    cat > "$DATA/config.json" <<'JSON'
{"accounts": [
  {"id": "demo-mail", "kind": "demo", "label": "Demo Mail", "address": "you@demo.example", "presentsAs": "email"},
  {"id": "demo-chat", "kind": "demo", "label": "Demo Chat", "address": "@you:demo.omnibox", "presentsAs": "matrix"}
]}
JSON
}
FAILED=0
if [ -z "${BIRDSONG_ONLY_REAL:-}" ]; then
for t in every_shortcut_from_every_page typing_never_reaches_the_chats escape_closes_each_sheet sheets_protect_the_page_behind; do
    echo "== $t"
    demo
    run "$t"
done
for seed in ${=BIRDSONG_SEEDS:-1 2 3 4}; do
    echo "== random use, seed $seed"
    demo
    run random_use_does_not_crash "$seed"
done
fi
if [ -n "$REAL" ]; then
    echo "== every conversation in a copy of $REAL"
    fresh
    /usr/bin/sqlite3 -readonly "$REAL/birdsong.sqlite" ".backup '$DATA/birdsong.sqlite'"
    [ -d "$REAL/avatars" ] && cp -cR "$REAL/avatars" "$DATA/avatars"
    echo '{"accounts": []}' > "$DATA/config.json"
    run every_conversation_opens
fi
exit $FAILED
