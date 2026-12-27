# Build from the repository root:
#   docker build -f crates/relay/Dockerfile -t birdsong-relay .
FROM rust:1-bookworm AS build
WORKDIR /src
COPY . .
RUN cargo build --release --locked -p birdsong-relay \
 && cp target/release/birdsong-relay /usr/local/bin/birdsong-relay

FROM debian:bookworm-slim
RUN useradd --system --uid 10001 --home-dir /data relay \
 && mkdir -p /data && chown relay /data
COPY --from=build /usr/local/bin/birdsong-relay /usr/local/bin/birdsong-relay
USER relay
ENV BIRDSONG_RELAY_LISTEN=0.0.0.0:8443 \
    BIRDSONG_RELAY_DB=/data/relay.sqlite \
    RUST_LOG=info
VOLUME ["/data"]
EXPOSE 8443
ENTRYPOINT ["/usr/local/bin/birdsong-relay"]
