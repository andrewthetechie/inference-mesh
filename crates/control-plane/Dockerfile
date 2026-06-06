# syntax=docker/dockerfile:1

# ---- Build stage ----
FROM rust:1.82-slim AS builder

RUN apt-get update && apt-get install -y --no-install-recommends \
        build-essential pkg-config libssl-dev \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /usr/src/app
COPY Cargo.toml Cargo.lock ./
COPY crates/common crates/common
COPY crates/control-plane crates/control-plane

ARG TARGETARCH
RUN case "${TARGETARCH}" in \
        amd64)  TARGET="x86_64-unknown-linux-musl"  ;; \
        arm64)  TARGET="aarch64-unknown-linux-musl" ;; \
        *)      echo "Unsupported arch: ${TARGETARCH}" && exit 1 ;; \
    esac \
    && rustup target add "${TARGET}" \
    && CC=musl-gcc \
       PKG_CONFIG_PATH=/usr/lib/ssl/pkgconfig \
       cargo build --release --target "${TARGET}" -p control-plane

# ---- Runtime stage ----
FROM debian:bookworm-slim

RUN apt-get update && apt-get install -y --no-install-recommends \
        ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd -r controlplane && useradd -r -g controlplane -d /app controlplane

COPY --from=builder /usr/src/app/target/*/release/control-plane /usr/local/bin/control-plane

RUN mkdir -p /app && chown controlplane:controlplane /app
USER controlplane
WORKDIR /app

EXPOSE 8080

ENTRYPOINT ["control-plane"]
CMD []
