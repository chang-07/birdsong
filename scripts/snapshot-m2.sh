#!/bin/zsh
set -e
cd "$(dirname "$0")/.."
OUT=${1:-/tmp/omnibox-snaps}
rsync -az --delete --exclude .build --exclude Birdsong.app --exclude Omnibox.app --exclude .git ./ chang-m2:m2-e2e/omnibox-snap/
ssh chang-m2 'cd ~/m2-e2e/omnibox-snap && BIRDSONG_INSTALL=0 ./scripts/bundle.sh >/dev/null 2>&1 && rm -rf snaps && mkdir snaps && (caffeinate -u -t 120 &) && open -n Birdsong.app --env OMNIBOX_SNAPSHOT_DIR=$HOME/m2-e2e/omnibox-snap/snaps
for i in $(seq 1 240); do sleep 0.5; [ -f snaps/9-shortcuts-light.png ] && ! pgrep -x Omnibox >/dev/null && break; done; true'
rm -rf "$OUT"; mkdir -p "$OUT"
scp -q 'chang-m2:m2-e2e/omnibox-snap/snaps/*' "$OUT/"
ls "$OUT"
