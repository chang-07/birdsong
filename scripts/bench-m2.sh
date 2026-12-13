#!/bin/zsh
# Measures Birdsong's memory and CPU on chang-m2 with a scripted workload.
#
#   scripts/bench-m2.sh <label> [runs]       (default 3 runs)
#
# Run it from the checkout to measure. The checkout is rsynced to chang-m2 and built
# there with `--features bench` (crates/app/src/bench.rs), using the target dir that
# scripts/m2-cargo.sh shares. The app then runs <runs> times, each on a fresh copy of a
# generated data dir, and each run appends one JSON line per phase (launch, settle,
# idle_before, browse, idle_after, closed) to bench-results/<label>.jsonl here, and
# `vmmap --summary` at idle_before, browse and idle_after goes to bench-results/vmmap/.
# Runs from different checkouts take turns through a lock dir on m2.
#
# The data dir is made once and kept on m2 at ~/m2-e2e/birdsong-bench-fixture: a
# 2,800-conversation / 35,000-message store seeded by crates/core/examples/perf.rs
# plus 900 avatars from scripts/bench/make-fixture.py (made here; m2 has no PIL).
# Remove that folder on m2 to regenerate it. BENCH_FIXTURE_REMOTE picks another data dir
# on m2; BENCH_PROFILE=1 (or BENCH_PROFILE_RUN=<n> for one run) runs with MallocStackLogging and saves `malloc_history -allBySize`
# next to the vmmap summaries (slow; for finding what holds memory, not for timings).
# BENCH_ENV="K=V K2=V2" passes extra environment to the app, e.g.
# BIRDSONG_BENCH_SCROLL_MS=8000 to add a scrolling stretch after browsing that logs
# frame intervals (a "scroll" phase), or the GPUI_* switches in vendor/README.md.
# vmmap suspends the app for ~0.5 s, so keep the scroll clear of the captures: with the
# default 30 s idle stretches it runs well before the after_browse capture.
# BENCH_SAMPLE=1 also saves `sample`s of every thread while the window idles (10 s)
# while it browses (6 s), and while it scrolls (8 s, with BIRDSONG_BENCH_SCROLL_MS);
# BENCH_SAMPLE=scroll samples only the scroll. BENCH_DEACTIVATE=1 runs the app as a
# background window (Finder brought to the front after launch).
set -euo pipefail

LABEL="${1:?usage: bench-m2.sh <label> [runs]}"
RUNS="${2:-3}"
ROOT="$(git rev-parse --show-toplevel)"
NAME="${ROOT:t}"
HOST=chang-m2
CARGO_BASE=m2-e2e/birdsong-cargo
FIXTURE="${BENCH_FIXTURE_REMOTE:-m2-e2e/birdsong-bench-fixture}"
REMOTE="m2-e2e/birdsong-bench-$LABEL"
OUT="$ROOT/bench-results"
mkdir -p "$OUT"

cleanup() {
    ssh "$HOST" "pkill -f '$REMOTE/out/[B]irdsong.app/' 2>/dev/null; rm -rf \"\$HOME/$REMOTE\"; rmdir \"\$HOME/m2-e2e/birdsong-bench.lock\" 2>/dev/null; true" || true
}

FREE_GB=$(ssh "$HOST" "df -g / | awk 'NR==2{print \$4}'")
# The floor is 20 GB; lower it (M2_MIN_FREE_GB) only with the owner's explicit OK.
if [ "$FREE_GB" -lt "${M2_MIN_FREE_GB:-20}" ]; then
    echo "error: chang-m2 has only ${FREE_GB} GB free" >&2
    exit 1
fi

rsync -a --delete --exclude /target --exclude /bench-results --exclude /.build --exclude '*.app' \
    --exclude /video --exclude /.git "$ROOT/" "$HOST:$CARGO_BASE/src/$NAME/"

if ! ssh "$HOST" "test -f \"\$HOME/$FIXTURE/home/birdsong.sqlite\""; then
    echo "Generating the benchmark data dir on $HOST…"
    STAGE="$(mktemp -d)"
    python3 "$ROOT/scripts/bench/make-fixture.py" "$STAGE/home" >/dev/null
    echo 1 > "$STAGE/home/onboarded"
    ssh "$HOST" "rm -rf \"\$HOME/$FIXTURE\" && mkdir -p \"\$HOME/$FIXTURE\""
    rsync -a "$STAGE/home/" "$HOST:$FIXTURE/home/"
    rm -rf "$STAGE"
    ssh "$HOST" "cd \"\$HOME/$CARGO_BASE/src/$NAME\" && PERF_DB=\"\$HOME/$FIXTURE/home/birdsong.sqlite\" PERF_CONVS=2800 PERF_MSGS=35000 PERF_RUNS=1 \
        CARGO_TARGET_DIR=\"\$HOME/$CARGO_BASE/target-$NAME\" \$HOME/.cargo/bin/cargo run -q --release -p birdsong-core --example perf >/dev/null \
        && sqlite3 \"\$HOME/$FIXTURE/home/birdsong.sqlite\" 'PRAGMA wal_checkpoint(TRUNCATE);' >/dev/null"
fi

echo "Building $LABEL on $HOST with the bench feature…"
ssh "$HOST" "cd \"\$HOME/$CARGO_BASE/src/$NAME\" && rm -rf \"\$HOME/$REMOTE\" && mkdir -p \"\$HOME/$REMOTE\" && \
    PATH=\"\$HOME/.cargo/bin:\$PATH\" BIRDSONG_INSTALL=0 BIRDSONG_APP_FEATURES=bench BIRDSONG_SIGN_IDENTITY=- \
    CARGO_TARGET_DIR=\"\$HOME/$CARGO_BASE/target-$NAME\" scripts/bundle-rs.sh \"\$HOME/$REMOTE/out\" >/dev/null 2>&1" \
    || { echo "error: build failed on $HOST" >&2; exit 1; }

echo "Waiting for the m2 bench lock…"
until ssh "$HOST" 'mkdir "$HOME/m2-e2e/birdsong-bench.lock" 2>/dev/null'; do sleep 10; done
trap cleanup EXIT

for i in $(seq 1 "$RUNS"); do
    echo "Run $i/$RUNS on $HOST…"
    PROFILE_THIS="${BENCH_PROFILE:-}"
    [ "$i" = "${BENCH_PROFILE_RUN:-0}" ] && PROFILE_THIS=1
    ssh "$HOST" "REMOTE='$REMOTE' FIXTURE='$FIXTURE' VISITS='${BIRDSONG_BENCH_VISITS:-300}' IDLE='${BIRDSONG_BENCH_IDLE_MS:-30000}' PROFILE='$PROFILE_THIS' SAMPLE='${BENCH_SAMPLE:-}' SAMPLE_AT='${BENCH_SAMPLE_AT:-}' DEACTIVATE='${BENCH_DEACTIVATE:-}' LIVE='${BENCH_LIVE_INTERVAL:-}' EXTRA_ENV='${BENCH_ENV:-}' zsh -s" <<'REMOTE_SCRIPT'
set -e
D="$HOME/$REMOTE"
rm -rf "$D/home" && cp -R "$HOME/$FIXTURE/home" "$D/home"
# BENCH_LIVE_INTERVAL=<s> makes every demo account deliver a message that often, to
# put hours of incoming traffic through the store in minutes.
[ -n "$LIVE" ] && sed -i '' -E "s/\"liveInterval\": [0-9.]+/\"liveInterval\": $LIVE/g" "$D/home/config.json"
rm -f "$D/run.jsonl" "$D/sample-at.txt" "$D/sample-idle.txt" "$D/sample-browsing.txt" "$D/sample-scrolling.txt"
(caffeinate -u -t 3600 >/dev/null 2>&1 &)
MSL=()
[ -n "$PROFILE" ] && MSL=(--env MallocStackLogging=lite)
for kv in ${=EXTRA_ENV}; do MSL+=(--env "$kv"); done
open -n "$D/out/Birdsong.app" "${MSL[@]}" --env BIRDSONG_BENCH_OUT="$D/run.jsonl" --env BIRDSONG_HOME="$D/home" \
    --env BIRDSONG_BENCH_VISITS="$VISITS" --env BIRDSONG_BENCH_IDLE_MS="$IDLE"
sleep 3
taken=""
# BENCH_DEACTIVATE=1 brings Finder to the front once the window is up, so Birdsong
# runs as an inactive (background) window, the way it mostly sits.
if [ -n "$DEACTIVATE" ]; then
    (for s in $(seq 1 600); do
        if grep -q '"phase":"launch"' "$D/run.jsonl" 2>/dev/null; then
            sleep 1; osascript -e 'tell application "Finder" to activate' >/dev/null 2>&1; break
        fi
        sleep 0.1
    done) &
fi
# BENCH_SAMPLE_AT=<s> samples every thread for 1.5 s starting <s> seconds after the
# window opens, for catching a stall that the frame log timed.
if [ -n "$SAMPLE_AT" ]; then
    (for s in $(seq 1 600); do
        if grep -q '"phase":"launch"' "$D/run.jsonl" 2>/dev/null; then
            sleep "$SAMPLE_AT"
            sample "$(pgrep -f "$REMOTE/out/[B]irdsong.app/" | head -1)" 1.5 -mayDie -file "$D/sample-at.txt" >/dev/null 2>&1
            break
        fi
        sleep 0.1
    done) &
fi
# The scroll stretch starts when pre_scroll is logged, while the loop below may be
# sleeping toward a vmmap capture, so a separate watcher samples it.
if [ -n "$SAMPLE" ]; then
    (for s in $(seq 1 2400); do
        if grep -q '"phase":"pre_scroll"' "$D/run.jsonl" 2>/dev/null; then
            sample "$(pgrep -f "$REMOTE/out/[B]irdsong.app/" | head -1)" 8 -mayDie -file "$D/sample-scrolling.txt" >/dev/null 2>&1
            break
        fi
        grep -q '"phase":"idle_after"' "$D/run.jsonl" 2>/dev/null && break
        sleep 0.2
    done) &
fi
# Each phase is logged when it ends, so the quiet stretch named here starts when the
# phase before it is logged: settle -> idle (window open, before browsing),
# browse -> after_browse (window open), idle_after -> closed (window gone).
# Snapshots are taken 20 s into the stretch.
for s in $(seq 1 3600); do
    pid=$(pgrep -f "$REMOTE/out/[B]irdsong.app/" | head -1)
    [ -n "$pid" ] || break
    # Browsing starts when idle_before is logged and lasts about 10 s.
    if [ "$SAMPLE" = 1 ] && [[ " $taken " != *" browsing "* ]] && grep -q '"phase":"idle_before"' "$D/run.jsonl" 2>/dev/null; then
        taken="$taken browsing"
        sleep 1
        sample "$pid" 6 -mayDie -file "$D/sample-browsing.txt" >/dev/null 2>&1 || true
    fi
    for pair in settle:idle browse:after_browse idle_after:closed; do
        ph=${pair%%:*}; name=${pair##*:}
        if [[ " $taken " != *" $name "* ]] && grep -q "\"phase\":\"$ph\"" "$D/run.jsonl" 2>/dev/null; then
            taken="$taken $name"
            if [ "$name" = idle ] && [ "$SAMPLE" = 1 ]; then
                sleep 5
                sample "$pid" 10 -mayDie -file "$D/sample-$name.txt" >/dev/null 2>&1 || true
                sleep 5
            else
                sleep 20
            fi
            vmmap --summary "$pid" > "$D/vmmap-$name.txt" 2>/dev/null || true
            [ -n "$PROFILE" ] && malloc_history "$pid" -allBySize > "$D/mh-$name.txt" 2>/dev/null || true
        fi
    done
    sleep 1
done
pkill -f "$REMOTE/out/[B]irdsong.app/" 2>/dev/null || true
REMOTE_SCRIPT
    mkdir -p "$OUT/vmmap"
    rsync -a "$HOST:$REMOTE/sample-idle.txt" "$OUT/vmmap/$LABEL-$i-idle.sample.txt" 2>/dev/null || true
    rsync -a "$HOST:$REMOTE/sample-browsing.txt" "$OUT/vmmap/$LABEL-$i-browsing.sample.txt" 2>/dev/null || true
    rsync -a "$HOST:$REMOTE/sample-at.txt" "$OUT/vmmap/$LABEL-$i-at.sample.txt" 2>/dev/null || true
    rsync -a "$HOST:$REMOTE/sample-scrolling.txt" "$OUT/vmmap/$LABEL-$i-scrolling.sample.txt" 2>/dev/null || true
    for name in idle after_browse closed; do
        rsync -a "$HOST:$REMOTE/vmmap-$name.txt" "$OUT/vmmap/$LABEL-$i-$name.txt" 2>/dev/null || true
        rsync -a "$HOST:$REMOTE/mh-$name.txt" "$OUT/vmmap/$LABEL-$i-$name.malloc.txt" 2>/dev/null || true
    done
    ssh "$HOST" "cat \"\$HOME/$REMOTE/run.jsonl\" 2>/dev/null" | sed "s/^{/{\"label\":\"$LABEL\",\"run\":$i,/" | tee -a "$OUT/$LABEL.jsonl"
done
