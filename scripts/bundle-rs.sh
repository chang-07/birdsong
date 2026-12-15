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
#   BIRDSONG_SKIP_BRIDGE=1   leave out the chat network helper (Contents/MacOS/birdsong-bridge),
#                            which needs Go; accounts that use it then show an error
#   BIRDSONG_APP_FEATURES    extra cargo features for birdsong-app, e.g. "snapshot"
#   CARGO_TARGET_DIR         build somewhere other than <repo>/target
#   BIRDSONG_OAUTH_ENV       file with Birdsong's own OAuth app registrations (default
#                            ~/.config/birdsong/oauth.env). Keep it out of the repo.
#                            KEY=value lines, see docs/oauth-registration.md:
#                              BIRDSONG_GOOGLE_CLIENT_ID, BIRDSONG_GOOGLE_CLIENT_SECRET,
#                              BIRDSONG_MICROSOFT_CLIENT_ID
#                            The same names in the environment win over the file.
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

# Birdsong's own sign-in ids are compiled in. The file is read, never run as a script,
# and the values are never printed.
OAUTH_ENV="${BIRDSONG_OAUTH_ENV:-$HOME/.config/birdsong/oauth.env}"
oauth_value() {
    local name="$1" value="${!1:-}"
    if [ -z "$value" ] && [ -f "$OAUTH_ENV" ]; then
        value="$(sed -n "s/^[[:space:]]*\(export[[:space:]]\{1,\}\)\{0,1\}$name[[:space:]]*=[[:space:]]*//p" "$OAUTH_ENV" \
            | tail -n 1 | sed -e 's/[[:space:]]*$//' -e 's/^"\(.*\)"$/\1/' -e "s/^'\(.*\)'\$/\1/")"
    fi
    printf '%s' "$value"
}
BIRDSONG_GOOGLE_CLIENT_ID="$(oauth_value BIRDSONG_GOOGLE_CLIENT_ID)"
BIRDSONG_GOOGLE_CLIENT_SECRET="$(oauth_value BIRDSONG_GOOGLE_CLIENT_SECRET)"
BIRDSONG_MICROSOFT_CLIENT_ID="$(oauth_value BIRDSONG_MICROSOFT_CLIENT_ID)"
export BIRDSONG_GOOGLE_CLIENT_ID BIRDSONG_GOOGLE_CLIENT_SECRET BIRDSONG_MICROSOFT_CLIENT_ID
if [ -n "$BIRDSONG_GOOGLE_CLIENT_ID" ] && [ -n "$BIRDSONG_GOOGLE_CLIENT_SECRET" ]; then
    echo "Google sign-in: Birdsong's own registration"
elif [ -n "$BIRDSONG_GOOGLE_CLIENT_ID$BIRDSONG_GOOGLE_CLIENT_SECRET" ]; then
    echo "error: Google sign-in needs both BIRDSONG_GOOGLE_CLIENT_ID and BIRDSONG_GOOGLE_CLIENT_SECRET" >&2
    exit 1
else
    echo "Google sign-in: none built in; each person enters their own client"
fi
if [ -n "$BIRDSONG_MICROSOFT_CLIENT_ID" ]; then
    echo "Microsoft sign-in: Birdsong's own registration"
else
    echo "Microsoft sign-in: none built in; each person enters their own app registration"
fi

echo "Building (release)…"
FEATURE_ARGS=()
if [ -n "${BIRDSONG_APP_FEATURES:-}" ]; then
    FEATURE_ARGS=(--features "birdsong-app/${BIRDSONG_APP_FEATURES//,/,birdsong-app/}")
fi
(cd "$ROOT" && cargo build --release -p birdsong-app -p birdsong-cli ${FEATURE_ARGS[@]+"${FEATURE_ARGS[@]}"})

APP_BIN="$TARGET/release/birdsong-app"
CLI_BIN="$TARGET/release/birdsong"
for bin in "$APP_BIN" "$CLI_BIN"; do
    if [ ! -x "$bin" ]; then
        echo "error: no executable at $bin" >&2
        exit 1
    fi
done

# The chat network helper is a separate Go program (AGPL-3.0, see bridge/PROTOCOL.md).
BRIDGE_BIN=""
if [ "${BIRDSONG_SKIP_BRIDGE:-0}" != 1 ] && [ -f "$ROOT/bridge/build.sh" ]; then
    echo "Building the chat network helper…"
    BRIDGE_BIN="$TARGET/release/birdsong-bridge"
    bash "$ROOT/bridge/build.sh" "$BRIDGE_BIN"
    if [ ! -x "$BRIDGE_BIN" ]; then
        echo "error: bridge/build.sh made no executable at $BRIDGE_BIN (BIRDSONG_SKIP_BRIDGE=1 builds without it)" >&2
        exit 1
    fi
fi

EXECUTABLE="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleExecutable' "$PLIST" 2>/dev/null || echo Birdsong)"

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$APP_BIN" "$APP/Contents/MacOS/$EXECUTABLE"
cp "$CLI_BIN" "$APP/Contents/MacOS/birdsong-cli"
HELPERS=("$APP/Contents/MacOS/birdsong-cli")
if [ -n "$BRIDGE_BIN" ]; then
    cp "$BRIDGE_BIN" "$APP/Contents/MacOS/birdsong-bridge"
    HELPERS+=("$APP/Contents/MacOS/birdsong-bridge")
fi
# Compatibility names for the Swift-era bundle layout and the `omnibox` command.
ln -s birdsong-cli "$APP/Contents/MacOS/OmniboxCLI"
ln -s birdsong-cli "$APP/Contents/MacOS/omnibox"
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
    && codesign --force --sign "$IDENTITY" --timestamp=none "${HELPERS[@]}" >/dev/null 2>&1 \
    && codesign --force --sign "$IDENTITY" --timestamp=none "$APP" >/dev/null 2>&1; then
    echo "Signed with $(security find-identity -v -p codesigning | awk -v id="$IDENTITY" '$2 == id {sub(/^[^"]*"/, ""); sub(/"$/, ""); print; exit}')"
else
    { codesign --force --sign - --timestamp=none "${HELPERS[@]}" \
        && codesign --force --sign - --timestamp=none "$APP"; } >/dev/null 2>&1 \
        || echo "warning: could not sign the bundle" >&2
    echo "warning: ad-hoc signed; Full Disk Access resets on every rebuild" >&2
fi

echo "Built $APP"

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
