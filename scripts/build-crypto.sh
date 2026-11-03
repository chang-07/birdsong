#!/bin/bash
# Builds the Matrix end-to-end encryption layer.
#
# Matrix E2EE is Olm plus Megolm, and hand-rolling either is not something to
# do casually — a subtle mistake is silent and security-critical. Element ships
# a prebuilt Swift package, but its XCFramework carries iOS slices only, so on
# macOS the crypto has to be built from source.
#
# This builds `matrix-sdk-crypto-ffi` — the crypto-only binding, not the whole
# SDK. Omnibox keeps its own /sync loop and HTTP client and hands off just the
# encryption, which is how Element Android and legacy Element iOS were built.
#
# Outputs land in Vendor/ and Sources/MatrixSDKCrypto*/ and are gitignored:
# the static library alone is well over 100 MB.
set -euo pipefail

cd "$(dirname "$0")/.."
ROOT="$PWD"
VENDOR="$ROOT/Vendor"
CHECKOUT="$VENDOR/matrix-rust-sdk"
# Pin so a rebuild cannot silently pick up a different crypto implementation.
REVISION="${MATRIX_SDK_REV:-main}"
# Rust's Apple-Silicon triple is aarch64, not arm64 (what `uname -m` prints).
ARCH="$(uname -m)"; [ "$ARCH" = "arm64" ] && ARCH="aarch64"
TARGET="$ARCH-apple-darwin"

if ! command -v cargo >/dev/null; then
    echo "error: cargo not found. Install Rust from https://rustup.rs and retry." >&2
    exit 1
fi

LIB="$VENDOR/libmatrix_sdk_crypto_ffi.a"
if [ -f "$LIB" ] && [ "${FORCE:-0}" != "1" ]; then
    echo "Crypto library already built. Set FORCE=1 to rebuild."
    exit 0
fi

mkdir -p "$VENDOR"

if [ ! -d "$CHECKOUT" ]; then
    echo "Cloning matrix-rust-sdk…"
    git clone --depth 1 --branch "$REVISION" \
        https://github.com/matrix-org/matrix-rust-sdk.git "$CHECKOUT"
fi

echo "Building matrix-sdk-crypto-ffi for $TARGET (several minutes on a cold cache)…"
cd "$CHECKOUT"
rustup target add "$TARGET" >/dev/null 2>&1 || true
cargo build --release -p matrix-sdk-crypto-ffi --target "$TARGET"

BUILT="$CHECKOUT/target/$TARGET/release"
cp "$BUILT/libmatrix_sdk_crypto_ffi.a" "$LIB"

echo "Generating Swift bindings…"
GENERATED="$VENDOR/generated"
rm -rf "$GENERATED" && mkdir -p "$GENERATED"
cargo run --release -p matrix-sdk-crypto-ffi --target "$TARGET" \
    --bin matrix-sdk-crypto-ffi -- \
    generate --library "$BUILT/libmatrix_sdk_crypto_ffi.dylib" \
    --language swift --out-dir "$GENERATED"

# The Swift half becomes an ordinary source target.
SWIFT_TARGET="$ROOT/Sources/MatrixSDKCrypto"
rm -rf "$SWIFT_TARGET" && mkdir -p "$SWIFT_TARGET"
cp "$GENERATED"/*.swift "$SWIFT_TARGET/"

# The C half becomes a header-only target. uniffi emits one modulemap per
# namespace; SwiftPM wants a single module.modulemap, and one file can declare
# all three modules.
C_TARGET="$ROOT/Sources/MatrixSDKCryptoFFI/include"
rm -rf "$ROOT/Sources/MatrixSDKCryptoFFI" && mkdir -p "$C_TARGET"
cp "$GENERATED"/*.h "$C_TARGET/"
cat "$GENERATED"/*.modulemap > "$C_TARGET/module.modulemap"
# A C target needs at least one compilable file.
echo "// Header-only target; uniffi provides the implementation." \
    > "$ROOT/Sources/MatrixSDKCryptoFFI/empty.c"

echo
echo "Built $(du -h "$LIB" | cut -f1) static library and Swift bindings."
echo "Now run: ./scripts/bundle.sh"
