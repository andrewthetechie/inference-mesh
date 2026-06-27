# syntax=docker/dockerfile:1

# Build the controller crate from the repository root workspace:
#   docker build -f deploy/controller/Dockerfile .

FROM rust:1-bookworm AS builder
WORKDIR /build

COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY test-support ./test-support
COPY integration-tests ./integration-tests

RUN cargo build --release -p controller

FROM debian:bookworm-slim AS runtime

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/*

# Non-root runtime user with a writable state directory for SQLite.
# Mount a volume at /var/lib/controller and set CONTROLLER_SQLITE_PATH to a file
# under that path (for example /var/lib/controller/controller.db).
RUN groupadd --gid 1000 controller \
    && useradd --uid 1000 --gid controller --system \
        --home-dir /var/lib/controller --shell /usr/sbin/nologin controller \
    && mkdir -p /var/lib/controller \
    && chown controller:controller /var/lib/controller

COPY --from=builder /build/target/release/controller /usr/local/bin/controller
COPY crates/controller/migrations /build/crates/controller/migrations

USER controller
WORKDIR /var/lib/controller

ENTRYPOINT ["/usr/local/bin/controller"]
