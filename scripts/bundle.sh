#!/bin/bash
# Builds Birdsong.app — a real, double-clickable Mac application bundle.
#
# Uses SwiftPM plus a hand-assembled bundle rather than xcodebuild, so it works
# on a machine with only the Command Line Tools installed.
set -euo pipefail

cd "$(dirname "$0")/.."

CONFIGURATION="${1:-release}"
APP="Birdsong.app"

echo "Building ($CONFIGURATION)…"
swift build -c "$CONFIGURATION"

BINARY="$(swift build -c "$CONFIGURATION" --show-bin-path)/Omnibox"
if [ ! -x "$BINARY" ]; then
    echo "error: no executable at $BINARY" >&2
    exit 1
fi

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"

cp "$BINARY" "$APP/Contents/MacOS/Omnibox"
cp "$(dirname "$BINARY")/OmniboxCLI" "$APP/Contents/MacOS/OmniboxCLI"
cp Resources/Info.plist "$APP/Contents/Info.plist"
printf 'APPL????' > "$APP/Contents/PkgInfo"

# Sign with a stable identity so macOS keeps Full Disk Access and keychain
# grants across rebuilds; an ad-hoc signature changes every build.
IDENTITY="${BIRDSONG_SIGN_IDENTITY:-$(security find-identity -v -p codesigning 2>/dev/null | awk '/Apple Development/ {print $2; exit}')}"
if [ -n "$IDENTITY" ] && codesign --force --sign "$IDENTITY" --timestamp=none "$APP" >/dev/null 2>&1; then
    echo "Signed with $(security find-identity -v -p codesigning | awk -v id="$IDENTITY" '$2 == id {sub(/^[^"]*"/, ""); sub(/"$/, ""); print; exit}')"
else
    codesign --force --sign - --timestamp=none "$APP" >/dev/null 2>&1 \
        || echo "warning: could not sign the bundle" >&2
    echo "warning: ad-hoc signed; Full Disk Access resets on every rebuild" >&2
fi

echo "Built $APP"
echo "Run it with:  open $APP"
