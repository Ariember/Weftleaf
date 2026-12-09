# syntax=docker/dockerfile:1.7
# Multi-arch single-container build for weftleaf-server (linux/amd64, linux/arm64)
# Build locally from repository root:
#   docker build -f packaging/server/Dockerfile -t weftleaf-server:0.3.0 .
# Build multi-arch with Buildx:
#   docker buildx build --platform linux/amd64,linux/arm64 -f packaging/server/Dockerfile .

ARG RUST_IMAGE=rust:1-bookworm

FROM --platform=$BUILDPLATFORM ${RUST_IMAGE} AS builder
ARG BUILDARCH
ARG TARGETARCH
WORKDIR /src

# Install cross-compilation toolchain only when building a foreign target architecture
# so multi-arch CI compiles Rust and bundled SQLite natively without slow QEMU emulation.
RUN set -eux; \
    BUILD_ARCH="${BUILDARCH:-$(dpkg --print-architecture)}"; \
    TARGET_ARCH="${TARGETARCH:-${BUILD_ARCH}}"; \
    case "${TARGET_ARCH}" in \
      amd64) RUST_TARGET="x86_64-unknown-linux-gnu" ;; \
      arm64) RUST_TARGET="aarch64-unknown-linux-gnu" ;; \
      *) echo "Unsupported TARGETARCH: ${TARGET_ARCH}" >&2; exit 1 ;; \
    esac; \
    if [ "${BUILD_ARCH}" != "${TARGET_ARCH}" ]; then \
      case "${TARGET_ARCH}" in \
        amd64) CROSS_PKGS="gcc-x86-64-linux-gnu libc6-dev-amd64-cross" ;; \
        arm64) CROSS_PKGS="gcc-aarch64-linux-gnu libc6-dev-arm64-cross" ;; \
      esac; \
      apt-get update; \
      apt-get install -y --no-install-recommends ${CROSS_PKGS}; \
      rm -rf /var/lib/apt/lists/*; \
      rustup target add "${RUST_TARGET}"; \
    fi

# Omit Windows-targeted rust-toolchain.toml so the container uses its native Linux toolchain
# while keeping workspace Cargo.toml + Cargo.lock intact for strict `--locked` builds.
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates

# Only compile the server package and its minimal dependencies (zero GPUI/notify/desktop crates).
RUN --mount=type=cache,id=weftleaf-cargo-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=weftleaf-cargo-git,target=/usr/local/cargo/git,sharing=locked \
    set -eux; \
    BUILD_ARCH="${BUILDARCH:-$(dpkg --print-architecture)}"; \
    TARGET_ARCH="${TARGETARCH:-${BUILD_ARCH}}"; \
    if [ "${BUILD_ARCH}" = "${TARGET_ARCH}" ]; then \
      cargo build --release --locked -p weftleaf-server --bin weftleaf-server; \
      install -Dm755 target/release/weftleaf-server /out/weftleaf-server; \
      strip /out/weftleaf-server; \
    else \
      case "${TARGET_ARCH}" in \
        amd64) \
          RUST_TARGET="x86_64-unknown-linux-gnu"; \
          export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER="x86_64-linux-gnu-gcc"; \
          export CC_x86_64_unknown_linux_gnu="x86_64-linux-gnu-gcc"; \
          export AR_x86_64_unknown_linux_gnu="x86_64-linux-gnu-ar"; \
          STRIP_BIN="x86_64-linux-gnu-strip"; \
          ;; \
        arm64) \
          RUST_TARGET="aarch64-unknown-linux-gnu"; \
          export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER="aarch64-linux-gnu-gcc"; \
          export CC_aarch64_unknown_linux_gnu="aarch64-linux-gnu-gcc"; \
          export AR_aarch64_unknown_linux_gnu="aarch64-linux-gnu-ar"; \
          STRIP_BIN="aarch64-linux-gnu-strip"; \
          ;; \
      esac; \
      cargo build --release --locked --target "${RUST_TARGET}" -p weftleaf-server --bin weftleaf-server; \
      install -Dm755 "target/${RUST_TARGET}/release/weftleaf-server" /out/weftleaf-server; \
      "${STRIP_BIN}" /out/weftleaf-server; \
    fi

FROM debian:bookworm-slim AS runtime
LABEL org.opencontainers.image.title="weftleaf-server" \
      org.opencontainers.image.description="Weftleaf Sync Protocol v1 self-hosted single-container server" \
      org.opencontainers.image.licenses="MIT OR Apache-2.0"

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --system --gid 10001 weftleaf \
    && useradd --system --uid 10001 --gid 10001 --home-dir /data --shell /usr/sbin/nologin weftleaf \
    && mkdir -p /data \
    && chown -R weftleaf:weftleaf /data

COPY --from=builder /out/weftleaf-server /usr/local/bin/weftleaf-server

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
