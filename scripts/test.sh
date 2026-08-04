#!/bin/bash
# Runs the test suite.
#
# swift-testing ships inside the Command Line Tools rather than the toolchain's
# default search paths, so without full Xcode installed the framework has to be
# pointed at explicitly — at compile time and again at load time.
set -euo pipefail

DEVELOPER_DIR="$(xcode-select -p)"
FRAMEWORKS="$DEVELOPER_DIR/Library/Developer/Frameworks"
LIBRARIES="$DEVELOPER_DIR/Library/Developer/usr/lib"

if [ ! -d "$FRAMEWORKS/Testing.framework" ]; then
    # A full Xcode install puts swift-testing where SwiftPM already looks.
    exec swift test "$@"
fi

exec swift test \
    -Xswiftc -F -Xswiftc "$FRAMEWORKS" \
    -Xlinker -F -Xlinker "$FRAMEWORKS" \
    -Xlinker -rpath -Xlinker "$FRAMEWORKS" \
    -Xlinker -rpath -Xlinker "$LIBRARIES" \
    "$@"
