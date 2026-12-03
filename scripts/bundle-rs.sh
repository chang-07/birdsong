#!/bin/bash
# Builds Birdsong.app from the Rust crates: the GPUI app (crates/app) as the
# bundle executable and the omnibox CLI (crates/cli) beside it.
#
#   scripts/bundle-rs.sh <output-dir>
#
# Environment:
#   BIRDSONG_INSTALL=1       also copy the CLI to ~/.local/bin/omnibox (off by default;
#                            building never touches anything outside <output-dir>)
#   BIRDSONG_SIGN_IDENTITY   override the signing identity
#   BIRDSONG_APP_FEATURES    extra cargo features for birdsong-app, e.g. "snapshot"
#   CARGO_TARGET_DIR         build somewhere other than <repo>/target
set -euo pipefail

if [ $# -lt 1 ] || [ -z "$1" ]; then
    echo "usage: $0 <output-dir>" >&2
    exit 64
fi

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
mkdir -p "$1"
OUT="$(cd "$1" && pwd)"
APP="$OUT/Birdsong.app"
TARGET="${CARGO_TARGET_DIR:-$ROOT/target}"
PLIST="$ROOT/Resources/Info.plist"
ICON="$ROOT/Resources/AppIcon.icns"

if [ ! -f "$PLIST" ]; then
    echo "error: no Info.plist at $PLIST" >&2
    exit 1
fi

echo "Building (release)…"
FEATURE_ARGS=()
if [ -n "${BIRDSONG_APP_FEATURES:-}" ]; then
    FEATURE_ARGS=(--features "birdsong-app/${BIRDSONG_APP_FEATURES//,/,birdsong-app/}")
fi
(cd "$ROOT" && cargo build --release -p birdsong-app -p birdsong-cli ${FEATURE_ARGS[@]+"${FEATURE_ARGS[@]}"})

APP_BIN="$TARGET/release/birdsong"
CLI_BIN="$TARGET/release/omnibox"
for bin in "$APP_BIN" "$CLI_BIN"; do
    if [ ! -x "$bin" ]; then
        echo "error: no executable at $bin" >&2
        exit 1
    fi
done

EXECUTABLE="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleExecutable' "$PLIST" 2>/dev/null || echo Omnibox)"

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$APP_BIN" "$APP/Contents/MacOS/$EXECUTABLE"
cp "$CLI_BIN" "$APP/Contents/MacOS/OmniboxCLI"
cp "$PLIST" "$APP/Contents/Info.plist"
if [ -f "$ICON" ]; then
    cp "$ICON" "$APP/Contents/Resources/AppIcon.icns"
else
    echo "warning: no icon at $ICON; the bundle will use the generic icon" >&2
fi
printf 'APPL????' > "$APP/Contents/PkgInfo"

# Sign with a stable identity so macOS keeps Full Disk Access and keychain
# grants across rebuilds; an ad-hoc signature changes every build.
# Skip identities Apple has revoked: macOS treats apps signed with them as malware.
pick_identity() {
    local tmp hash
    tmp="$(mktemp)"
    for hash in $(security find-identity -v -p codesigning 2>/dev/null | awk '/Apple Development/ {print $2}'); do
        security find-certificate -a -Z -p 2>/dev/null \
            | awk -v h="$hash" '/SHA-1 hash:/ {keep = ($3 == h)} keep && /BEGIN/ {p = 1} p && keep {print} /END CERT/ {p = 0}' > "$tmp"
        if [ -s "$tmp" ] && security verify-cert -c "$tmp" -p codeSign -R ocsp -q >/dev/null 2>&1; then
            echo "$hash"
            break
        fi
    done
    rm -f "$tmp"
}
IDENTITY="${BIRDSONG_SIGN_IDENTITY:-$(pick_identity)}"
if [ -n "$IDENTITY" ] \
    && codesign --force --sign "$IDENTITY" --timestamp=none "$APP/Contents/MacOS/OmniboxCLI" >/dev/null 2>&1 \
    && codesign --force --sign "$IDENTITY" --timestamp=none "$APP" >/dev/null 2>&1; then
    echo "Signed with $(security find-identity -v -p codesigning | awk -v id="$IDENTITY" '$2 == id {sub(/^[^"]*"/, ""); sub(/"$/, ""); print; exit}')"
else
    { codesign --force --sign - --timestamp=none "$APP/Contents/MacOS/OmniboxCLI" \
        && codesign --force --sign - --timestamp=none "$APP"; } >/dev/null 2>&1 \
        || echo "warning: could not sign the bundle" >&2
    echo "warning: ad-hoc signed; Full Disk Access resets on every rebuild" >&2
fi

echo "Built $APP"

if [ "${BIRDSONG_INSTALL:-0}" = 1 ]; then
    DEST="$HOME/.local/bin/omnibox"
    mkdir -p "$(dirname "$DEST")"
    TMP="$DEST.new.$$"
    if cp "$APP/Contents/MacOS/OmniboxCLI" "$TMP" && chmod 755 "$TMP" && mv -f "$TMP" "$DEST"; then
        echo "Installed the omnibox CLI to $DEST"
    else
        rm -f "$TMP"
        echo "warning: could not install the CLI to $DEST" >&2
    fi
fi
if [ "${BIRDSONG_INSTALL:-0}" != 1 ]; then
    echo "The CLI was not installed. Set BIRDSONG_INSTALL=1 to copy it to ~/.local/bin/omnibox."
fi
echo "Run it with:  open \"$APP\""
