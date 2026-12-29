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
#   BIRDSONG_BUILD           override the build number (CFBundleVersion)
#   CARGO_TARGET_DIR         build somewhere other than <repo>/target
#
# The bundle version comes from the workspace version in Cargo.toml
# (CFBundleShortVersionString). The build number (CFBundleVersion) is
# MAJOR*10000 + MINOR*100 + PATCH of that version, so it only goes up when the
# version does, whatever branch is built. BIRDSONG_BUILD overrides it.
#
# Local paths ($HOME and the repo folder) are remapped in the binaries, and the
# debug info goes to .dSYM bundles in <output-dir>/dSYMs for crash symbolication.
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

VERSION="$(awk '/^\[workspace.package\]/ {p = 1; next} /^\[/ {p = 0} p && /^version *=/ {gsub(/[" ]/, "", $0); sub(/^version=/, "", $0); print; exit}' "$ROOT/Cargo.toml")"
if [ -z "$VERSION" ]; then
    echo "error: no version under [workspace.package] in $ROOT/Cargo.toml" >&2
    exit 1
fi
if [[ ! "$VERSION" =~ ^([0-9]+)\.([0-9]+)\.([0-9]+)$ ]]; then
    echo "error: workspace version '$VERSION' is not MAJOR.MINOR.PATCH" >&2
    exit 1
fi
V_MAJOR=$((10#${BASH_REMATCH[1]}))
V_MINOR=$((10#${BASH_REMATCH[2]}))
V_PATCH=$((10#${BASH_REMATCH[3]}))
if [ -z "${BIRDSONG_BUILD:-}" ] && { [ "$V_MINOR" -gt 99 ] || [ "$V_PATCH" -gt 99 ]; }; then
    echo "error: MINOR and PATCH must be 0-99 for the build number (version $VERSION); set BIRDSONG_BUILD" >&2
    exit 1
fi
BUILD_NUMBER="${BIRDSONG_BUILD:-$((V_MAJOR * 10000 + V_MINOR * 100 + V_PATCH))}"
if [[ ! "$BUILD_NUMBER" =~ ^[0-9]+(\.[0-9]+){0,2}$ ]]; then
    echo "error: BIRDSONG_BUILD must be digits (with up to two dots), not '$BUILD_NUMBER'" >&2
    exit 64
fi

# Keep this Mac's paths out of the binaries (panic locations, debug info). Later
# remappings win, so the repo (inside $HOME) comes last. CARGO_ENCODED_RUSTFLAGS
# separates flags with 0x1f, so paths with spaces survive.
SEP=$'\x1f'
REMAP="--remap-path-prefix=$HOME=~${SEP}--remap-path-prefix=$ROOT=/birdsong"
if [ -n "${CARGO_ENCODED_RUSTFLAGS:-}" ]; then
    export CARGO_ENCODED_RUSTFLAGS="$CARGO_ENCODED_RUSTFLAGS${SEP}$REMAP"
elif [ -n "${RUSTFLAGS:-}" ]; then
    read -r -a EXTRA_FLAGS <<<"$RUSTFLAGS"
    JOINED="$(IFS="$SEP"; echo "${EXTRA_FLAGS[*]}")"
    export CARGO_ENCODED_RUSTFLAGS="$JOINED${SEP}$REMAP"
    unset RUSTFLAGS
else
    export CARGO_ENCODED_RUSTFLAGS="$REMAP"
fi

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
DSYM_DIR="$OUT/dSYMs"
rm -rf "$DSYM_DIR"
# Copies the .dSYM bundles cargo writes next to the binaries (split-debuginfo = "packed").
keep_dsyms() {
    local from="$1" to="$2" name
    mkdir -p "$to"
    for name in birdsong-app birdsong; do
        if [ -d "$from/$name.dSYM" ]; then
            rm -rf "$to/$name.dSYM"
            # -L: cargo leaves name.dSYM as a link into deps/.
            cp -RL "$from/$name.dSYM" "$to/$name.dSYM"
        else
            echo "warning: no $from/$name.dSYM; crash reports from this build cannot be symbolicated" >&2
        fi
    done
}
if [ "$ARCH_MODE" = native ]; then
    echo "Building (release, $(uname -m) only)…"
    build
    cp "$TARGET/release/birdsong-app" "$APP_BIN"
    cp "$TARGET/release/birdsong" "$CLI_BIN"
    keep_dsyms "$TARGET/release" "$DSYM_DIR/$(uname -m)"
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
        keep_dsyms "$TARGET/$triple/release" "$DSYM_DIR/$triple"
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
    # The identity can be a SHA-1 hash or a (part of a) certificate name; show the name.
    SIGNER="$(security find-identity -v -p codesigning 2>/dev/null \
        | awk -v id="$IDENTITY" '{name = $0; sub(/^[^"]*"/, "", name); sub(/".*$/, "", name)} $2 == id || index(name, id) {print name; exit}' || true)"
    echo "Signed with ${SIGNER:-$IDENTITY}"
else
    { codesign --force --sign - --timestamp=none "$APP/Contents/MacOS/birdsong-cli" \
        && codesign --force --sign - --timestamp=none "$APP"; } >/dev/null 2>&1 \
        || echo "warning: could not sign the bundle" >&2
    echo "warning: ad-hoc signed; Full Disk Access resets on every rebuild" >&2
fi

echo "Built $APP (version $VERSION, build $BUILD_NUMBER, $ARCH_MODE)"
echo "Debug symbols: $DSYM_DIR"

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
