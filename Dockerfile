# syntax=docker/dockerfile:1.7

FROM rust:1.99.1-bookworm AS builder
WORKDIR /build

# aws-lc-sys (rustls crypto provider) needs CMake and Perl in addition to the
# C toolchain already provided by the official Rust image.
RUN apt-get update \
    && apt-get install -y --no-install-recommends cmake perl \
    && rm -rf /var/lib/apt/lists/*

COPY Cargo.toml Cargo.lock ./
COPY crates ./crates

# BuildKit cache mounts are not committed to the stage filesystem. The binary
# is copied to /build/somov-server inside the same RUN so the runtime stage can
# COPY it from a normal layer.
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/build/target,sharing=locked \
    cargo build --locked --release -p somov-server \
    && cp /build/target/release/somov-server /build/somov-server

FROM debian:bookworm-slim AS runtime

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --system --gid 10001 somov \
    && useradd --system --uid 10001 --gid somov --create-home --home-dir /home/somov --shell /usr/sbin/nologin somov \
    && mkdir -p /data/tokens /data/cache \
    && chown -R somov:somov /data

COPY --from=builder /build/somov-server /usr/local/bin/somov-server

RUN chmod 0755 /usr/local/bin/somov-server

USER somov
WORKDIR /home/somov

ENV SOMOV_BIND=0.0.0.0:3000 \
    SOMOV_LOG=info \
    SOMOV_TOKEN_STORAGE_DIR=/data/tokens

EXPOSE 3000
STOPSIGNAL SIGTERM

HEALTHCHECK --interval=30s --timeout=5s --start-period=15s --retries=3 \
    CMD curl --noproxy '*' --fail --silent --show-error --max-time 3 http://127.0.0.1:3000/health || exit 1

LABEL org.opencontainers.image.title="SoMov server" \
      org.opencontainers.image.description="SoMov native Axum server (Docker/Linux)" \
      org.opencontainers.image.licenses="MIT OR Apache-2.0"

ENTRYPOINT ["/usr/local/bin/somov-server"]

