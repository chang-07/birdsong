# iroh-relay (https://crates.io/crates/iroh-relay) built from source.
FROM rust:1-bookworm AS build
ARG IROH_RELAY_VERSION=1.7.0
RUN cargo install iroh-relay --version "=${IROH_RELAY_VERSION}" --features server --locked --root /out

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/* \
 && groupadd --system --gid 10002 iroh && useradd --system --uid 10002 --gid 10002 iroh
COPY --from=build /out/bin/iroh-relay /usr/local/bin/iroh-relay
COPY entrypoint.sh /usr/local/bin/iroh-relay-entrypoint
USER iroh
EXPOSE 3340
ENTRYPOINT ["/usr/local/bin/iroh-relay-entrypoint"]
