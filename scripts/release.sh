#!/bin/bash
# Builds a release: a universal, notarized DMG with its SHA-256, the debug symbols,
# release notes from CHANGELOG.md and a local tag. It pushes nothing and publishes
# nothing; at the end it prints the commands that do.
#
#   scripts/release.sh <X.Y.Z>
#
# Before you run it:
#   - set version = "X.Y.Z" under [workspace.package] in Cargo.toml and commit;
#   - add a "## [X.Y.Z]" section to CHANGELOG.md;
#   - set up scripts/notarize.sh once (see its header).
#
# Output in dist/:
#   Birdsong-X.Y.Z.dmg           the notarized, stapled DMG
#   Birdsong-X.Y.Z.dmg.sha256    its checksum (shasum -a 256 format)
#   Birdsong-X.Y.Z-dSYMs.zip     debug symbols, for crash symbolication (do not ship)
#   notes-X.Y.Z.md               the CHANGELOG section for the release page
#   latest.json                  only with BIRDSONG_DOWNLOAD_BASE, see below
#
# Environment:
#   BIRDSONG_DOWNLOAD_BASE  an https folder URL where the DMG will be hosted. When set,
#                           dist/latest.json is written for apps built with
#                           BIRDSONG_UPDATE_URL pointing at the hosted copy of it:
#                           { "version": "X.Y.Z", "url": "<base>/Birdsong-X.Y.Z.dmg", "notes": "…" }
#   BIRDSONG_NOTARIZE=0     skip notarization: the DMG keeps the build signature from
#                           scripts/bundle-rs.sh (Apple Development if there is one, else
#                           ad hoc). Gatekeeper blocks it on first open; users click
#                           Open Anyway in System Settings › Privacy & Security.
#   The variables of scripts/bundle-rs.sh and scripts/notarize.sh are passed through.
set -euo pipefail

if [ $# -ne 1 ]; then
    echo "usage: $0 <X.Y.Z>" >&2
    exit 64
fi
VERSION="${1#v}"
if [[ ! "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
    echo "error: '$1' is not a MAJOR.MINOR.PATCH version" >&2
    exit 64
fi
TAG="v$VERSION"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
DIST="$ROOT/dist"
cd "$ROOT"

BASE="${BIRDSONG_DOWNLOAD_BASE:-}"
BASE="${BASE%/}"
if [ -n "$BASE" ] && [[ ! "$BASE" =~ ^https://[^/]+ ]]; then
    echo "error: BIRDSONG_DOWNLOAD_BASE must be an https:// URL" >&2
    exit 64
fi

# ---------- checks ----------

WORKSPACE_VERSION="$(awk '/^\[workspace.package\]/ {p = 1; next} /^\[/ {p = 0} p && /^version *=/ {gsub(/[" ]/, "", $0); sub(/^version=/, "", $0); print; exit}' Cargo.toml)"
if [ "$WORKSPACE_VERSION" != "$VERSION" ]; then
    echo "error: Cargo.toml says version $WORKSPACE_VERSION, not $VERSION; bump it and commit first" >&2
    exit 1
fi
if [ -n "$(git status --porcelain)" ]; then
    echo "error: the working tree has changes; commit or remove them first:" >&2
    git status --short >&2
    exit 1
fi
if git rev-parse -q --verify "refs/tags/$TAG" >/dev/null; then
    echo "error: the tag $TAG already exists locally" >&2
    exit 1
fi
if git remote get-url origin >/dev/null 2>&1; then
    if REMOTE_TAGS="$(git ls-remote --tags origin "refs/tags/$TAG" 2>/dev/null)"; then
        if [ -n "$REMOTE_TAGS" ]; then
            echo "error: the tag $TAG already exists on origin" >&2
            exit 1
        fi
    else
        echo "warning: could not reach origin to check for the tag $TAG" >&2
    fi
fi
NOTES="$(awk -v v="$VERSION" '
    $0 ~ "^## \\[" v "\\]" {p = 1; next}
    p && /^## / {exit}
    p {print}
' CHANGELOG.md 2>/dev/null | sed -e '/./,$!d')"
if [ -z "$NOTES" ]; then
    echo "error: CHANGELOG.md has no \"## [$VERSION]\" section" >&2
    exit 1
fi

# ---------- build, notarize, package ----------

DMG_NAME="Birdsong-$VERSION.dmg"
mkdir -p "$DIST"
rm -rf "$DIST/build"
rm -f "$DIST/$DMG_NAME" "$DIST/$DMG_NAME.sha256" "$DIST/Birdsong-$VERSION-dSYMs.zip" "$DIST/notes-$VERSION.md" "$DIST/latest.json"

BIRDSONG_ARCH=universal BIRDSONG_INSTALL=0 "$ROOT/scripts/bundle-rs.sh" "$DIST/build"
if [ "${BIRDSONG_NOTARIZE:-1}" = 0 ]; then
    echo "Building the DMG (not notarized)…"
    codesign --verify --deep --strict "$DIST/build/Birdsong.app"
    STAGE="$(mktemp -d)"
    ditto "$DIST/build/Birdsong.app" "$STAGE/Birdsong.app"
    ln -s /Applications "$STAGE/Applications"
    hdiutil create -volname "Birdsong" -srcfolder "$STAGE" -fs HFS+ -format ULFO "$DIST/$DMG_NAME" >/dev/null
    rm -rf "$STAGE"
else
    "$ROOT/scripts/notarize.sh" "$DIST/build/Birdsong.app" "$DIST"
fi
if [ ! -f "$DIST/$DMG_NAME" ]; then
    echo "error: notarize.sh did not produce $DIST/$DMG_NAME" >&2
    exit 1
fi

(cd "$DIST" && shasum -a 256 "$DMG_NAME" > "$DMG_NAME.sha256")
if [ -d "$DIST/build/dSYMs" ]; then
    ditto -c -k --keepParent "$DIST/build/dSYMs" "$DIST/Birdsong-$VERSION-dSYMs.zip"
fi
printf '%s\n' "$NOTES" > "$DIST/notes-$VERSION.md"

if [ -n "$BASE" ]; then
    # plutil does the JSON escaping of the notes.
    FEED="$DIST/latest.json"
    plutil -create xml1 "$FEED"
    plutil -insert version -string "$VERSION" "$FEED"
    plutil -insert url -string "$BASE/$DMG_NAME" "$FEED"
    plutil -insert notes -string "$NOTES" "$FEED"
    plutil -convert json -r "$FEED"
fi

git tag -a "$TAG" -m "Birdsong $VERSION"

# ---------- what is left to do by hand ----------

echo
echo "Done. Files in $DIST:"
(cd "$DIST" && ls -1 "$DMG_NAME" "$DMG_NAME.sha256" "notes-$VERSION.md" 2>/dev/null; ls -1 "Birdsong-$VERSION-dSYMs.zip" latest.json 2>/dev/null || true)
echo
echo "Created the local tag $TAG. Nothing was pushed or published. To publish, run:"
echo
echo "  git push origin $TAG"
echo "  gh release create $TAG --draft --verify-tag --title \"Birdsong $VERSION\" \\"
echo "    --notes-file \"dist/notes-$VERSION.md\" \"dist/$DMG_NAME\" \"dist/$DMG_NAME.sha256\""
if [ -n "$BASE" ]; then
    echo
    echo "Then upload dist/$DMG_NAME to $BASE/ and dist/latest.json to the BIRDSONG_UPDATE_URL address."
fi
echo
echo "Keep dist/Birdsong-$VERSION-dSYMs.zip (do not publish it): it symbolicates crash backtraces."
