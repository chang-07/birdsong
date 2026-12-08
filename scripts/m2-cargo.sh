#!/bin/zsh
# Runs cargo on chang-m2 against this checkout, so builds don't load this Mac.
#
#   scripts/m2-cargo.sh test --workspace
#   scripts/m2-cargo.sh clippy --workspace --all-targets
#   M2_PULL=target/release/examples/perf scripts/m2-cargo.sh build --release --example perf -p birdsong-core
#
# The checkout (without target/ and other build output) is rsynced to
# chang-m2:~/m2-e2e/birdsong-cargo/src/<checkout-name>, and cargo runs there with that
# checkout's own target dir (~/m2-e2e/birdsong-cargo/target-<checkout-name>). Sharing
# one is unsafe: cargo keys workspace crates by their path inside the workspace, so
# checkouts would reuse each other's artifacts. Remove the target dir when done. Paths in
# M2_PULL (space-separated, relative to the target dir) are copied back into this
# checkout's target/m2/. Refuses to start when m2 has under 20 GB free.
set -euo pipefail
# The checkout is the git worktree you run it from, so one copy serves every worktree.
ROOT="$(git rev-parse --show-toplevel)"
NAME="${ROOT:t}"
HOST=chang-m2
BASE=m2-e2e/birdsong-cargo
FREE_GB=$(ssh "$HOST" "df -g / | awk 'NR==2{print \$4}'")
if [ "$FREE_GB" -lt 20 ]; then
    echo "error: chang-m2 has only ${FREE_GB} GB free; not building" >&2
    exit 1
fi
rsync -a --delete --exclude /target --exclude /bench-results --exclude /.build --exclude '*.app' \
    --exclude /video --exclude /.git "$ROOT/" "$HOST:$BASE/src/$NAME/"
ARGS=$(printf '%q ' "$@")
ssh "$HOST" "cd \"\$HOME/$BASE/src/$NAME\" && CARGO_PROFILE_DEV_DEBUG=\${CARGO_PROFILE_DEV_DEBUG:-0} CARGO_PROFILE_TEST_DEBUG=\${CARGO_PROFILE_TEST_DEBUG:-0} CARGO_TARGET_DIR=\"\$HOME/$BASE/target-$NAME\" \$HOME/.cargo/bin/cargo $ARGS"
for p in ${=M2_PULL:-}; do
    mkdir -p "$ROOT/target/m2/${p:h}"
    rsync -a "$HOST:$BASE/target/$p" "$ROOT/target/m2/$p"
done
