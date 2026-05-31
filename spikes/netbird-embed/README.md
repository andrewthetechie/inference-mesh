# netbird-embed-spike

Throwaway Phase S gate spike per `docs/plans/path-to-mvp.md`.

## Dependency Acquisition

- **Source:** crates.io — `netbird-embed = "0.3.1"`
- **Upstream repo:** https://github.com/tham-le/netbird-embed-rs
- **License:** BSD-3-Clause

## Prerequisites

- **Go toolchain:** Go >= 1.24 (the crate's build script compiles a Go C-shared library via CGO)
- **Rust:** edition 2021, MSRV 1.85 (per crate metadata)
- **CGO:** enabled by default when Go is on `$PATH`

## Results

| Check | Platform | Result | Notes |
|-------|----------|--------|-------|
| cargo build links | Linux-x86_64 | PASS | Binary 4.2 MB; embedded `libnetbird_embed.so` ~51 MB |
| cargo build links | macOS-arm64 | SKIP | Developer environment lacks macOS-arm64 host; reassign or defer to validate on real hardware |

## Stack

Self-hosted NetBird compose stack lives in `compose/`. Copy `compose/.env.example` to
`compose/.env`, fill in the placeholders, then run `docker compose -f compose/docker-compose.yml up -d`.

| Service    | Image                          | Published ports    | Role                              |
|------------|--------------------------------|--------------------|-----------------------------------|
| caddy      | `caddy:latest`                 | 80, 443 (TCP+UDP)  | Reverse proxy / TLS termination   |
| dashboard  | `netbirdio/dashboard:latest`   | — (behind caddy)   | NetBird web UI                    |
| signal     | `netbirdio/signal:latest`      | — (behind caddy)   | WebSocket signalling server       |
| relay      | `netbirdio/relay:latest`       | — (behind caddy)   | WebSocket relay (fallback path)   |
| management | `netbirdio/management:latest`  | — (behind caddy)   | Central management API            |
| coturn     | `coturn/coturn:latest`         | 3478 (UDP), 5349   | STUN/TURN relay                   |
| zitadel    | `ghcr.io/zitadel/zitadel`      | — (behind caddy)   | Bundled identity provider (IdP)   |
| zdb        | `postgres:16-alpine`           | — (internal)       | Zitadel PostgreSQL database       |
