#!/bin/bash
# Builds Birdsong.app from the Rust crates: the GPUI app (crates/app) as the
# bundle executable (Contents/MacOS/Birdsong) and the CLI (crates/cli) beside it as
# Contents/MacOS/birdsong-cli. The old names OmniboxCLI and omnibox stay as symlinks to
# it, so MCP registrations and scripts from before the rename keep working.
#
#   scripts/bundle-rs.sh <output-dir>
#
# Environment:
#   BIRDSONG_INSTALL=1       also install the CLI as ~/.local/bin/birdsong, with
#                            ~/.local/bin/omnibox as a symlink to it (off by default;
#                            building never touches anything outside <output-dir>)
#   BIRDSONG_SIGN_IDENTITY   override the signing identity
#   BIRDSONG_APP_FEATURES    extra cargo features for birdsong-app, e.g. "snapshot"
#   BIRDSONG_ARCH            universal (default): build arm64 and x86_64 and join them
#                            with lipo; native: build only this Mac's arch (faster)
#   CARGO_TARGET_DIR         build somewhere other than <repo>/target
#
# The bundle version comes from the workspace version in Cargo.toml
# (CFBundleShortVersionString) and the git commit count (CFBundleVersion).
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

# Match LSMinimumSystemVersion in Info.plist.
export MACOSX_DEPLOYMENT_TARGET=14.0
ARCH_MODE="${BIRDSONG_ARCH:-universal}"
case "$ARCH_MODE" in
    universal) TRIPLES=(aarch64-apple-darwin x86_64-apple-darwin) ;;
    native) TRIPLES=() ;;
    *)
        echo "error: BIRDSONG_ARCH must be universal or native, not '$ARCH_MODE'" >&2
        exit 64
        ;;
esac

FEATURE_ARGS=()
if [ -n "${BIRDSONG_APP_FEATURES:-}" ]; then
    FEATURE_ARGS=(--features "birdsong-app/${BIRDSONG_APP_FEATURES//,/,birdsong-app/}")
fi
build() {
    (cd "$ROOT" && cargo build --release -p birdsong-app -p birdsong-cli ${FEATURE_ARGS[@]+"${FEATURE_ARGS[@]}"} "$@")
}

STAGE_BIN="$(mktemp -d)"
trap 'rm -rf "$STAGE_BIN"' EXIT
APP_BIN="$STAGE_BIN/birdsong-app"
CLI_BIN="$STAGE_BIN/birdsong"
if [ "$ARCH_MODE" = native ]; then
    echo "Building (release, $(uname -m) only)…"
    build
    cp "$TARGET/release/birdsong-app" "$APP_BIN"
    cp "$TARGET/release/birdsong" "$CLI_BIN"
else
    INSTALLED="$(rustup target list --installed 2>/dev/null || true)"
    for triple in "${TRIPLES[@]}"; do
        if ! grep -qx "$triple" <<<"$INSTALLED"; then
            echo "Installing the Rust target $triple…"
            rustup target add "$triple"
        fi
    done
    APP_PARTS=()
    CLI_PARTS=()
    for triple in "${TRIPLES[@]}"; do
        echo "Building (release, $triple)…"
        build --target "$triple"
        APP_PARTS+=("$TARGET/$triple/release/birdsong-app")
        CLI_PARTS+=("$TARGET/$triple/release/birdsong")
    done
    for bin in "${APP_PARTS[@]}" "${CLI_PARTS[@]}"; do
        if [ ! -x "$bin" ]; then
            echo "error: no executable at $bin" >&2
            exit 1
        fi
    done
    lipo -create "${APP_PARTS[@]}" -output "$APP_BIN"
    lipo -create "${CLI_PARTS[@]}" -output "$CLI_BIN"
fi
for bin in "$APP_BIN" "$CLI_BIN"; do
    if [ ! -x "$bin" ]; then
        echo "error: no executable at $bin" >&2
        exit 1
    fi
    echo "$(basename "$bin"): $(lipo -archs "$bin")"
done

VERSION="$(awk '/^\[workspace.package\]/ {p = 1; next} /^\[/ {p = 0} p && /^version *=/ {gsub(/[" ]/, "", $0); sub(/^version=/, "", $0); print; exit}' "$ROOT/Cargo.toml")"
if [ -z "$VERSION" ]; then
    echo "error: no version under [workspace.package] in $ROOT/Cargo.toml" >&2
    exit 1
fi
BUILD_NUMBER="$(git -C "$ROOT" rev-list --count HEAD 2>/dev/null || echo 1)"

EXECUTABLE="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleExecutable' "$PLIST" 2>/dev/null || echo Birdsong)"

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$APP_BIN" "$APP/Contents/MacOS/$EXECUTABLE"
cp "$CLI_BIN" "$APP/Contents/MacOS/birdsong-cli"
# Compatibility names for the Swift-era bundle layout and the `omnibox` command.
ln -s birdsong-cli "$APP/Contents/MacOS/OmniboxCLI"
ln -s birdsong-cli "$APP/Contents/MacOS/omnibox"
cp "$PLIST" "$APP/Contents/Info.plist"
/usr/libexec/PlistBuddy -c "Set :CFBundleShortVersionString $VERSION" -c "Set :CFBundleVersion $BUILD_NUMBER" "$APP/Contents/Info.plist"
for doc in LICENSE THIRD_PARTY_NOTICES; do
    if [ -f "$ROOT/$doc" ]; then
        cp "$ROOT/$doc" "$APP/Contents/Resources/$doc.txt"
    else
        echo "warning: no $doc at $ROOT/$doc; it will be missing from the bundle" >&2
    fi
done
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
    && codesign --force --sign "$IDENTITY" --timestamp=none "$APP/Contents/MacOS/birdsong-cli" >/dev/null 2>&1 \
    && codesign --force --sign "$IDENTITY" --timestamp=none "$APP" >/dev/null 2>&1; then
    echo "Signed with $(security find-identity -v -p codesigning | awk -v id="$IDENTITY" '$2 == id {sub(/^[^"]*"/, ""); sub(/"$/, ""); print; exit}')"
else
    { codesign --force --sign - --timestamp=none "$APP/Contents/MacOS/birdsong-cli" \
        && codesign --force --sign - --timestamp=none "$APP"; } >/dev/null 2>&1 \
        || echo "warning: could not sign the bundle" >&2
    echo "warning: ad-hoc signed; Full Disk Access resets on every rebuild" >&2
fi

echo "Built $APP (version $VERSION, build $BUILD_NUMBER, $ARCH_MODE)"

if [ "${BIRDSONG_INSTALL:-0}" = 1 ]; then
    BIN_DIR="$HOME/.local/bin"
    mkdir -p "$BIN_DIR"
    TMP="$BIN_DIR/.birdsong.new.$$"
    LINK="$BIN_DIR/.omnibox.new.$$"
    if cp "$APP/Contents/MacOS/birdsong-cli" "$TMP" && chmod 755 "$TMP" && mv -f "$TMP" "$BIN_DIR/birdsong" \
        && ln -s birdsong "$LINK" && mv -f "$LINK" "$BIN_DIR/omnibox"; then
        echo "Installed the CLI as $BIN_DIR/birdsong ($BIN_DIR/omnibox is a link to it)"
    else
        rm -f "$TMP" "$LINK"
        echo "warning: could not install the CLI to $BIN_DIR" >&2
    fi
else
    echo "The CLI was not installed. Set BIRDSONG_INSTALL=1 to install it as ~/.local/bin/birdsong."
fi
echo "Run it with:  open \"$APP\""
