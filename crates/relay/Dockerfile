# syntax=docker/dockerfile:1.7
#
# birdsong-relay for linux/amd64 and linux/arm64. Build from the repository root:
#
#   docker build -f crates/relay/Dockerfile -t birdsong-relay .
#   docker buildx build --platform linux/amd64,linux/arm64 -f crates/relay/Dockerfile -t <registry>/birdsong-relay:<tag> --push .
#
# The build stage runs on the build machine's own architecture and cross-compiles
# with Debian's cross gcc, so a multi-arch build needs no emulation. To get bare
# binaries for systemd hosts, see deploy/relay/build-linux.sh.

FROM --platform=$BUILDPLATFORM rust:1-bookworm AS build
ARG TARGETARCH
ARG BUILDARCH
RUN set -eux; \
    case "$TARGETARCH" in \
      amd64) pkg=gcc-x86-64-linux-gnu; libc=libc6-dev-amd64-cross ;; \
      arm64) pkg=gcc-aarch64-linux-gnu; libc=libc6-dev-arm64-cross ;; \
      *) echo "unsupported TARGETARCH $TARGETARCH"; exit 1 ;; \
    esac; \
    if [ "$TARGETARCH" != "$BUILDARCH" ]; then \
      apt-get update; apt-get install -y --no-install-recommends "$pkg" "$libc"; rm -rf /var/lib/apt/lists/*; \
    fi
RUN case "$TARGETARCH" in amd64) t=x86_64-unknown-linux-gnu ;; arm64) t=aarch64-unknown-linux-gnu ;; esac; \
    rustup target add "$t" && echo "$t" > /target-triple
ENV CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=x86_64-linux-gnu-gcc \
    CC_x86_64_unknown_linux_gnu=x86_64-linux-gnu-gcc \
    AR_x86_64_unknown_linux_gnu=x86_64-linux-gnu-ar \
    CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc \
    CC_aarch64_unknown_linux_gnu=aarch64-linux-gnu-gcc \
    AR_aarch64_unknown_linux_gnu=aarch64-linux-gnu-ar \
    CARGO_PROFILE_RELEASE_SPLIT_DEBUGINFO=off \
    CARGO_PROFILE_RELEASE_DEBUG=false \
    CARGO_PROFILE_RELEASE_STRIP=symbols
WORKDIR /src
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target,id=relay-target-$TARGETARCH \
    t="$(cat /target-triple)"; \
    cargo build --release --locked -p birdsong-relay --target "$t" \
 && cp "target/$t/release/birdsong-relay" /usr/local/bin/birdsong-relay

# Bare binary, for `--target binary --output type=local,...` (deploy/relay/build-linux.sh).
FROM scratch AS binary
COPY --from=build /usr/local/bin/birdsong-relay /birdsong-relay

FROM debian:bookworm-slim AS runtime
RUN groupadd --system --gid 10001 relay \
 && useradd --system --uid 10001 --gid 10001 --home-dir /data relay \
 && mkdir -p /data && chown relay:relay /data
COPY --from=build /usr/local/bin/birdsong-relay /usr/local/bin/birdsong-relay
COPY deploy/relay/entrypoint.sh /usr/local/bin/relay-entrypoint
ENV BIRDSONG_RELAY_LISTEN=0.0.0.0:8443 \
    BIRDSONG_RELAY_DB=/data/relay.sqlite \
    RUST_LOG=info
VOLUME ["/data"]
EXPOSE 8443
# Starts as root only to fix the volume's owner (Fly volumes and some bind mounts
# are root-owned), then drops to uid 10001.
ENTRYPOINT ["/usr/local/bin/relay-entrypoint"]
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s CMD ["/usr/local/bin/birdsong-relay", "healthcheck"]
