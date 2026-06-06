# syntax=docker/dockerfile:1

# ---- Build stage ----
FROM rust:1.82-slim AS builder

# Install Go (required by netbird-embed cgo build)
ENV GO_VERSION=1.22.5
ENV GOPATH=/root/go
ENV PATH=${PATH}:/usr/local/go/bin:${GOPATH}/bin

RUN apt-get update && apt-get install -y --no-install-recommends \
        build-essential curl ca-certificates pkg-config libssl-dev \
    && curl -fsSL https://go.dev/dl/go${GO_VERSION}.linux-amd64.tar.gz \
    | tar -C /usr/local -xz \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /usr/src/app
COPY Cargo.toml Cargo.lock ./
COPY crates/common crates/common
COPY crates/metering-proxy crates/metering-proxy

ARG TARGETARCH
RUN case "${TARGETARCH}" in \
        amd64)  TARGET="x86_64-unknown-linux-musl"  ;; \
        arm64)  TARGET="aarch64-unknown-linux-musl" ;; \
        *)      echo "Unsupported arch: ${TARGETARCH}" && exit 1 ;; \
    esac \
    && rustup target add "${TARGET}" \
    && CC=musl-gcc \
       PKG_CONFIG_PATH=/usr/lib/ssl/pkgconfig \
       GO=/usr/local/go/bin/go \
       GOROOT=/usr/local/go \
       cargo build --release --features netbird --target "${TARGET}" -p metering-proxy

# ---- Runtime stage ----
FROM debian:bookworm-slim

RUN apt-get update && apt-get install -y --no-install-recommends \
        ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd -r metering && useradd -r -g metering -d /app metering

COPY --from=builder /usr/src/app/target/*/release/metering-proxy /usr/local/bin/metering-proxy

RUN mkdir -p /app && chown metering:metering /app
USER metering
WORKDIR /app

EXPOSE 8081

ENTRYPOINT ["metering-proxy"]
CMD ["--config", "/app/metering-proxy.toml"]
