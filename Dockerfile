# syntax=docker/dockerfile:1.7
# ---------------------------------------------------------------------------
# Argus — multi-stage build. Produces a small runtime image carrying the three
# binaries: argus-node (daemon), argus-api (HTTP search API), argus (operator CLI).
#
# Build:  docker build -t argus:latest .
# Multi-arch (buildx):
#   docker buildx build --platform linux/amd64,linux/arm64 -t ghcr.io/OWNER/argus:latest --push .
# ---------------------------------------------------------------------------

# ---- Stage 1: build ----
FROM rust:1.100-slim AS builder
WORKDIR /app

# Build deps. pkg-config is handy for future native deps; kept minimal.
RUN apt-get update \
    && apt-get install -y --no-install-recommends pkg-config \
    && rm -rf /var/lib/apt/lists/*

# Copy manifests first so dependency compilation can be cached.
COPY Cargo.toml Cargo.lock* rust-toolchain.toml rustfmt.toml ./
COPY crates ./crates

# Release build of the whole workspace.
RUN cargo build --release --workspace \
    && strip -s target/release/argus-node target/release/argus-api target/release/argus || true

# ---- Stage 2: runtime ----
FROM debian:bookworm-slim AS runtime

# Runtime deps + an unprivileged user that owns the data directory. Creating the
# directory here (owned by `argus`) makes the mounted volume writable at runtime,
# since Docker seeds a fresh named volume with the image path's ownership.
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --home /var/lib/argus argus \
    && install -d -o argus -g argus /var/lib/argus

COPY --from=builder /app/target/release/argus-node /usr/local/bin/argus-node
COPY --from=builder /app/target/release/argus-api  /usr/local/bin/argus-api
COPY --from=builder /app/target/release/argus      /usr/local/bin/argus

# The self-hosted UI (argus-api serves everything under this directory).
COPY web /usr/local/share/argus/web

USER argus
WORKDIR /var/lib/argus
ENV ARGUS_DATA_DIR=/var/lib/argus \
    ARGUS_WEB_DIR=/usr/local/share/argus/web \
    RUST_LOG=info

VOLUME ["/var/lib/argus"]
# 4001/udp  P2P (QUIC)   |  8080/tcp  HTTP search API + self-hosted UI
EXPOSE 4001/udp 8080/tcp

ENTRYPOINT ["argus-node"]
CMD ["--role", "hoster,query", "--api-bind", "0.0.0.0:8080"]
