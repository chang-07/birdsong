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

# Ad-hoc signature: enough for the app to launch, hold a keychain-free config,
# and register for notifications locally. Distribution needs a real identity.
codesign --force --sign - --timestamp=none "$APP" >/dev/null 2>&1 \
    || echo "warning: could not ad-hoc sign the bundle" >&2

echo "Built $APP"
echo "Run it with:  open $APP"
