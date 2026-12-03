#!/bin/zsh
# Renders the app's screenshot scenes on chang-m2 and copies the PNGs back.
#
#   scripts/snapshot-m2.sh [output-dir]      (default /tmp/birdsong-snaps)
#
# chang-m2 has no Rust toolchain, so the snapshot build is made on this Mac:
#   1. scripts/bundle-rs.sh builds Birdsong.app with the `snapshot` feature into a
#      separate target dir (target/snapshot), so target/release stays a plain build.
#      Nothing is installed to ~/.local/bin.
#   2. The .app is rsynced to chang-m2:~/m2-e2e/birdsong-snap, together with a
#      throwaway data dir holding two demo accounts. BIRDSONG_HOME points the app at
#      that dir, so it never reads or writes the real data dir on m2.
#   3. The app is launched with BIRDSONG_SNAPSHOT_DIR (read by crates/app/src/main.rs),
#      renders its scenes (crates/app/src/snapshot.rs) and quits itself.
#   4. The PNGs are copied back, and ~/m2-e2e/birdsong-snap is removed on m2.
#
# The window opens on chang-m2, never on this Mac.
set -euo pipefail

ROOT="${0:A:h:h}"
OUT="${1:-/tmp/birdsong-snaps}"
HOST=chang-m2
REMOTE='m2-e2e/birdsong-snap'   # relative to $HOME on chang-m2
STAGE="$(mktemp -d)"

cleanup() {
    rm -rf "$STAGE"
    # Quit a stuck instance, then remove everything this script put on m2. The
    # [b] keeps pkill from matching the shell that runs this very command.
    ssh "$HOST" 'pkill -f "m2-e2e/[b]irdsong-snap/Birdsong.app/" 2>/dev/null; rm -rf "$HOME/m2-e2e/birdsong-snap"' || \
        echo "warning: could not clean ~/$REMOTE on $HOST; remove it by hand" >&2
}
trap cleanup EXIT

echo "Building the snapshot bundle on this Mac…"
BIRDSONG_INSTALL=0 \
BIRDSONG_APP_FEATURES=snapshot \
CARGO_TARGET_DIR="$ROOT/target/snapshot" \
    "$ROOT/scripts/bundle-rs.sh" "$STAGE/out"

mkdir -p "$STAGE/home"
cat > "$STAGE/home/config.json" <<'JSON'
{
  "accounts": [
    {"id": "demo-mail", "kind": "demo", "label": "Demo Mail", "address": "you@demo.example", "presentsAs": "email"},
    {"id": "demo-chat", "kind": "demo", "label": "Demo Chat", "address": "@you:demo.omnibox", "presentsAs": "matrix"}
  ]
}
JSON

echo "Copying to $HOST:~/$REMOTE…"
ssh "$HOST" 'rm -rf "$HOME/m2-e2e/birdsong-snap" && mkdir -p "$HOME/m2-e2e/birdsong-snap/snaps"'
rsync -a --delete "$STAGE/out/Birdsong.app/" "$HOST:$REMOTE/Birdsong.app/"
rsync -a "$STAGE/home/" "$HOST:$REMOTE/home/"

echo "Rendering on $HOST…"
# Quoted heredoc: everything below runs on m2, with m2's $HOME.
ssh "$HOST" 'zsh -s' <<'REMOTE_SCRIPT'
set -e
D="$HOME/m2-e2e/birdsong-snap"
# The bundle was signed on the other Mac; sign it ad hoc here so it launches cleanly.
codesign --force --sign - --timestamp=none "$D/Birdsong.app/Contents/MacOS/birdsong-cli" >/dev/null 2>&1 || true
codesign --force --sign - --timestamp=none "$D/Birdsong.app" >/dev/null 2>&1 || true
(caffeinate -u -t 300 >/dev/null 2>&1 &)
open -n "$D/Birdsong.app" \
    --env BIRDSONG_SNAPSHOT_DIR="$D/snaps" \
    --env BIRDSONG_HOME="$D/home"
# The app quits itself after the last scene. Give it up to five minutes.
sleep 3
for i in $(seq 1 300); do
    pgrep -f "m2-e2e/[b]irdsong-snap/Birdsong.app/" >/dev/null || break
    sleep 1
done
REMOTE_SCRIPT

rm -rf "$OUT"
mkdir -p "$OUT"
rsync -a "$HOST:$REMOTE/snaps/" "$OUT/"
if ! ls "$OUT"/*.png >/dev/null 2>&1; then
    echo "error: no snapshots were produced" >&2
    exit 1
fi
ls "$OUT"
