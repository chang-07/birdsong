#!/bin/zsh
# Measures Birdsong's memory and CPU on chang-m2 with a scripted workload.
#
#   scripts/bench-m2.sh <label> [runs]       (default 3 runs)
#
# Builds this checkout with `--features bench` (crates/app/src/bench.rs) into
# target/bench, copies the app and a generated data dir to chang-m2, and runs it
# <runs> times, each on a fresh copy of the data dir. Each run appends JSON lines
# (one per phase: launch, settle, idle_before, browse, idle_after, closed) to
# bench-results/<label>.jsonl here. Everything on m2 lives under
# ~/m2-e2e/birdsong-bench-<label> and is removed at the end. Runs from different
# checkouts take turns through a lock dir on m2, so timings don't overlap.
#
# The data dir (target/bench-fixture/home) is made once: a 2,800-conversation /
# 35,000-message store from crates/core/examples/perf.rs plus 900 avatars from
# scripts/bench/make-fixture.py. Delete that folder to regenerate it.
set -euo pipefail

LABEL="${1:?usage: bench-m2.sh <label> [runs]}"
RUNS="${2:-3}"
ROOT="${0:A:h:h}"
HOST=chang-m2
REMOTE="m2-e2e/birdsong-bench-$LABEL"
FIXTURE="${BENCH_FIXTURE:-$ROOT/target/bench-fixture}"
OUT="$ROOT/bench-results"
mkdir -p "$OUT"

if [ ! -f "$FIXTURE/home/birdsong.sqlite" ]; then
    echo "Generating the benchmark data dir in $FIXTURE…"
    rm -rf "$FIXTURE" && mkdir -p "$FIXTURE/home"
    python3 "$ROOT/scripts/bench/make-fixture.py" "$FIXTURE/home"
    (cd "$ROOT" && PERF_DB="$FIXTURE/home/birdsong.sqlite" PERF_CONVS=2800 PERF_MSGS=35000 PERF_RUNS=1 \
        cargo run -q --release -p birdsong-core --example perf >/dev/null)
    sqlite3 "$FIXTURE/home/birdsong.sqlite" 'PRAGMA wal_checkpoint(TRUNCATE);' >/dev/null
    echo 1 > "$FIXTURE/home/onboarded"
fi

STAGE="$(mktemp -d)"
cleanup() {
    rm -rf "$STAGE"
    ssh "$HOST" "pkill -f '$REMOTE/[B]irdsong.app/' 2>/dev/null; rm -rf \"\$HOME/$REMOTE\"; rmdir \"\$HOME/m2-e2e/birdsong-bench.lock\" 2>/dev/null; true" || true
}
trap cleanup EXIT

echo "Building $LABEL with the bench feature…"
BIRDSONG_INSTALL=0 BIRDSONG_APP_FEATURES=bench CARGO_TARGET_DIR="$ROOT/target/bench" \
    "$ROOT/scripts/bundle-rs.sh" "$STAGE/out" >/dev/null

ssh "$HOST" "mkdir -p \"\$HOME/$REMOTE\""
rsync -a --delete "$STAGE/out/Birdsong.app/" "$HOST:$REMOTE/Birdsong.app/"
rsync -a --delete "$FIXTURE/home/" "$HOST:$REMOTE/fixture/"

echo "Waiting for the m2 bench lock…"
until ssh "$HOST" 'mkdir -p "$HOME/m2-e2e" && mkdir "$HOME/m2-e2e/birdsong-bench.lock" 2>/dev/null'; do sleep 10; done

for i in $(seq 1 "$RUNS"); do
    echo "Run $i/$RUNS on $HOST…"
    ssh "$HOST" "REMOTE='$REMOTE' RUN='$i' LABEL='$LABEL' zsh -s" <<'REMOTE_SCRIPT'
set -e
D="$HOME/$REMOTE"
codesign --force --sign - --timestamp=none "$D/Birdsong.app/Contents/MacOS/birdsong-cli" >/dev/null 2>&1 || true
codesign --force --sign - --timestamp=none "$D/Birdsong.app" >/dev/null 2>&1 || true
rm -rf "$D/home" && cp -R "$D/fixture" "$D/home"
rm -f "$D/run.jsonl"
(caffeinate -u -t 400 >/dev/null 2>&1 &)
open -n "$D/Birdsong.app" --env BIRDSONG_BENCH_OUT="$D/run.jsonl" --env BIRDSONG_HOME="$D/home" \
    --env BIRDSONG_BENCH_VISITS="${BIRDSONG_BENCH_VISITS:-300}"
sleep 3
for s in $(seq 1 360); do
    pgrep -f "$REMOTE/[B]irdsong.app/" >/dev/null || break
    sleep 1
done
pkill -f "$REMOTE/[B]irdsong.app/" 2>/dev/null || true
REMOTE_SCRIPT
    ssh "$HOST" "cat \"\$HOME/$REMOTE/run.jsonl\" 2>/dev/null" | sed "s/^{/{\"label\":\"$LABEL\",\"run\":$i,/" | tee -a "$OUT/$LABEL.jsonl"
done
