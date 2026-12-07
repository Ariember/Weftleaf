# syntax=docker/dockerfile:1.7
# Multi-arch single-container build for weftleaf-server (linux/amd64, linux/arm64)
# Build from repository root:
#   docker build -f packaging/server/Dockerfile -t weftleaf-server:0.2.0 .

FROM rust:1-bookworm AS builder
WORKDIR /src

# Omit Windows-targeted rust-toolchain.toml so the container uses its native Linux toolchain
# while keeping workspace Cargo.toml + Cargo.lock intact for strict `--locked` builds.
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates

# Only compile the server package and its minimal dependencies (zero GPUI/notify/desktop crates).
RUN cargo build --release --locked -p weftleaf-server --bin weftleaf-server

FROM debian:bookworm-slim AS runtime
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --system --gid 10001 weftleaf \
    && useradd --system --uid 10001 --gid 10001 --home-dir /data --shell /usr/sbin/nologin weftleaf \
    && mkdir -p /data \
    && chown -R weftleaf:weftleaf /data

COPY --from=builder /src/target/release/weftleaf-server /usr/local/bin/weftleaf-server

ENV WEFTLEAF_DATA_DIR=/data
ENV WEFTLEAF_LISTEN=0.0.0.0:8787
ENV RUST_LOG=info

VOLUME ["/data"]
EXPOSE 8787

USER weftleaf:weftleaf
WORKDIR /data

HEALTHCHECK --interval=30s --timeout=5s --start-period=5s --retries=3 \
    CMD curl -fsS http://127.0.0.1:8787/healthz || exit 1

ENTRYPOINT ["/usr/local/bin/weftleaf-server"]
CMD ["serve"]
