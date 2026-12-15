#!/bin/bash
# Builds birdsong-bridge for Apple silicon: bridge/build.sh <out-file>
#
# Needs Go 1.27 (older versions fetch it) and the Xcode command line tools. Signal also needs
# git, rustup, cmake and protoc the first time: its library, libsignal_ffi, is built from
# a pinned commit and kept in ~/Library/Caches/birdsong-bridge.
#
#   BRIDGE_SKIP_SIGNAL=1             leave out Signal
#   LIBSIGNAL_DIR=<dir>              use the libsignal_ffi.a in <dir>
#   BIRDSONG_TELEGRAM_API_ID, BIRDSONG_TELEGRAM_API_HASH
#                                    Birdsong's own key from https://my.telegram.org;
#                                    without it the build has no Telegram
set -euo pipefail

if [ $# -ne 1 ]; then
    echo "usage: bridge/build.sh <out-file>" >&2
    exit 2
fi
case "$1" in /*) OUT="$1" ;; *) OUT="$PWD/$1" ;; esac
cd "$(dirname "$0")"

# The commit that mautrix-signal's generated bindings belong to (v0.109.3).
LIBSIGNAL_COMMIT=ed4fb2a9f2d5b531db2bc16ecf047533aad185f1

export GOOS=darwin GOARCH=arm64 CGO_ENABLED=1 GOFLAGS=-mod=readonly
export MACOSX_DEPLOYMENT_TARGET=14.0

TAGS=goolm # end-to-end encryption in Go, where the default is a C library
if [ "${BRIDGE_SKIP_SIGNAL:-0}" != 1 ]; then
    TAGS=goolm,signal
    if [ -z "${LIBSIGNAL_DIR:-}" ]; then
        LIBSIGNAL_DIR="$HOME/Library/Caches/birdsong-bridge/libsignal-$LIBSIGNAL_COMMIT"
        if [ ! -f "$LIBSIGNAL_DIR/libsignal_ffi.a" ]; then
            for tool in git cargo rustup cmake protoc; do
                if ! command -v "$tool" >/dev/null; then
                    echo "error: Signal needs $tool (try: brew install rustup cmake protobuf)." >&2
                    echo "       BRIDGE_SKIP_SIGNAL=1 builds without Signal." >&2
                    exit 1
                fi
            done
            echo "Building libsignal. This takes a few minutes, once."
            SOURCE="$(mktemp -d)"
            trap 'rm -rf "$SOURCE"' EXIT
            git -C "$SOURCE" init --quiet
            git -C "$SOURCE" fetch --quiet --depth 1 https://github.com/signalapp/libsignal.git "$LIBSIGNAL_COMMIT"
            git -C "$SOURCE" checkout --quiet FETCH_HEAD
            # The prefix maps keep this Mac's paths out of the library.
            (
                cd "$SOURCE"
                export CFLAGS="-ffile-prefix-map=$SOURCE=libsignal -ffile-prefix-map=$HOME=home"
                export CXXFLAGS="$CFLAGS"
                export RUSTFLAGS="-Ctarget-feature=-crt-static --remap-path-prefix=$SOURCE=libsignal --remap-path-prefix=$HOME=home"
                RUSTC_WRAPPER="" cargo build --locked -p libsignal-ffi --profile=release --target aarch64-apple-darwin
            )
            mkdir -p "$LIBSIGNAL_DIR"
            mv "$SOURCE/target/aarch64-apple-darwin/release/libsignal_ffi.a" "$LIBSIGNAL_DIR/libsignal_ffi.a.new"
            mv "$LIBSIGNAL_DIR/libsignal_ffi.a.new" "$LIBSIGNAL_DIR/libsignal_ffi.a"
        fi
    fi
    export LIBRARY_PATH="$LIBSIGNAL_DIR${LIBRARY_PATH:+:$LIBRARY_PATH}"
fi

NETWORKS=github.com/chang-07/birdsong/bridge/networks
LDFLAGS="-s -w -buildid="
if [ -n "${BIRDSONG_TELEGRAM_API_ID:-}" ]; then
    LDFLAGS+=" -X $NETWORKS.telegramID=$BIRDSONG_TELEGRAM_API_ID -X $NETWORKS.telegramHash=${BIRDSONG_TELEGRAM_API_HASH:?is missing}"
fi

mkdir -p "$(dirname "$OUT")"
go build -p 4 -trimpath -buildvcs=false -tags "$TAGS" -ldflags "$LDFLAGS" -o "$OUT" .
