#!/bin/bash
# Signs Birdsong.app for distribution outside the App Store, has Apple notarize it,
# staples the ticket and wraps it in a DMG.
#
#   scripts/notarize.sh <Birdsong.app> [<output-dir>]
#
# Needs, once:
#   1. A "Developer ID Application" certificate in the login keychain
#      (Xcode > Settings > Accounts > Manage Certificates > + > Developer ID Application).
#   2. A notarytool profile:
#        xcrun notarytool store-credentials birdsong \
#          --apple-id <apple id> --team-id <team id> --password <app-specific password>
#
# Environment:
#   BIRDSONG_DEVELOPER_ID   the Developer ID identity (hash or name); default: the first one found
#   BIRDSONG_NOTARY_PROFILE the notarytool keychain profile; default: birdsong
set -euo pipefail

if [ $# -lt 1 ] || [ ! -d "$1" ]; then
    echo "usage: $0 <Birdsong.app> [<output-dir>]" >&2
    exit 64
fi
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
APP="$(cd "$1" && pwd)"
OUT="${2:-$(dirname "$APP")}"
mkdir -p "$OUT"
OUT="$(cd "$OUT" && pwd)"
ENTITLEMENTS="$ROOT/Resources/Birdsong.entitlements"
PROFILE="${BIRDSONG_NOTARY_PROFILE:-birdsong}"
IDENTITY="${BIRDSONG_DEVELOPER_ID:-$(security find-identity -v -p codesigning | awk '/Developer ID Application/ {print $2; exit}')}"
if [ -z "$IDENTITY" ]; then
    echo "error: no Developer ID Application certificate in the keychain (see the header of this script)" >&2
    exit 1
fi
if ! xcrun notarytool history --keychain-profile "$PROFILE" >/dev/null 2>&1; then
    echo "error: no notarytool profile '$PROFILE' (see the header of this script)" >&2
    exit 1
fi

VERSION="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$APP/Contents/Info.plist")"
EXECUTABLE="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleExecutable' "$APP/Contents/Info.plist")"
for bin in "$APP/Contents/MacOS/$EXECUTABLE" "$APP/Contents/MacOS/birdsong-cli"; do
    ARCHS="$(lipo -archs "$bin")"
    case " $ARCHS " in
        *" arm64 "*) case " $ARCHS " in *" x86_64 "*) ;; *) echo "warning: $(basename "$bin") is $ARCHS only; Intel Macs cannot run it (build without BIRDSONG_ARCH=native)" >&2 ;; esac ;;
        *) echo "warning: $(basename "$bin") is $ARCHS only; Apple silicon needs arm64" >&2 ;;
    esac
done

echo "Signing with the hardened runtime…"
# Inside out: the helper executable first, then the bundle.
codesign --force --timestamp --options runtime --sign "$IDENTITY" "$APP/Contents/MacOS/birdsong-cli"
codesign --force --timestamp --options runtime --entitlements "$ENTITLEMENTS" --sign "$IDENTITY" "$APP"
codesign --verify --deep --strict --verbose=2 "$APP"

echo "Notarizing the app…"
ZIP="$OUT/Birdsong-$VERSION.zip"
rm -f "$ZIP"
ditto -c -k --keepParent "$APP" "$ZIP"
xcrun notarytool submit "$ZIP" --keychain-profile "$PROFILE" --wait
xcrun stapler staple "$APP"
rm -f "$ZIP"

echo "Building the DMG…"
DMG="$OUT/Birdsong-$VERSION.dmg"
STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT
ditto "$APP" "$STAGE/Birdsong.app"
ln -s /Applications "$STAGE/Applications"
rm -f "$DMG"
hdiutil create -volname "Birdsong" -srcfolder "$STAGE" -fs HFS+ -format UDZO "$DMG" >/dev/null
codesign --force --timestamp --sign "$IDENTITY" "$DMG"
xcrun notarytool submit "$DMG" --keychain-profile "$PROFILE" --wait
xcrun stapler staple "$DMG"

echo "Checking with Gatekeeper…"
spctl --assess --type execute --verbose=2 "$APP"
spctl --assess --type open --context context:primary-signature --verbose=2 "$DMG"
echo "Done: $DMG ($EXECUTABLE $VERSION)"
