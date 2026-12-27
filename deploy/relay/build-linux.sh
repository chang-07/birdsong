#!/bin/sh
# Builds bare birdsong-relay binaries for Linux x86_64 and aarch64 (glibc 2.36+:
# Debian 12, Ubuntu 22.04 or newer) into out/relay-linux/<platform>/birdsong-relay.
# Needs Docker with buildx. Run from anywhere inside the repository.
set -eu
root="$(git rev-parse --show-toplevel)"
cd "$root"
buildx="docker buildx"
command -v docker-buildx >/dev/null 2>&1 && ! docker buildx version >/dev/null 2>&1 && buildx="docker-buildx"
$buildx build --platform "${PLATFORMS:-linux/amd64,linux/arm64}" -f crates/relay/Dockerfile \
  --target binary --output "type=local,dest=out/relay-linux" .
find out/relay-linux -name birdsong-relay -exec ls -l {} \;
