# syntax=docker/dockerfile:1

# ---- build stage ----------------------------------------------------------
FROM rust:1-bookworm AS builder
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY src ./src
RUN cargo build --release --locked --bin vault-sync

# ---- runtime stage --------------------------------------------------------
FROM debian:bookworm-slim AS runtime
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 1001 vaultsync \
    && useradd --uid 1001 --gid vaultsync --no-create-home --home-dir /nonexistent --shell /usr/sbin/nologin vaultsync \
    && mkdir -p /data \
    && chown 1001:1001 /data

COPY --from=builder /build/target/release/vault-sync /usr/local/bin/vault-sync

ENV VAULT_SYNC_DATA_DIR=/data \
    VAULT_SYNC_BIND=0.0.0.0:3102

EXPOSE 3102
USER 1001:1001

ENTRYPOINT ["/usr/local/bin/vault-sync"]
CMD ["serve"]

HEALTHCHECK --interval=30s --timeout=5s --start-period=15s --retries=3 \
    CMD ["/usr/local/bin/vault-sync", "healthcheck"]
