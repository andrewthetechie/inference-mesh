# PRD-0006 — Deployment & Infrastructure

- **Status:** Draft
- **Date:** 2026-05-31
- **Depends on:** PRD-0002, PRD-0003, PRD-0004, PRD-0005 (the things being deployed)
- **Glossary:** [[Ingress]], [[Control plane]], [[Metering proxy]], [[Registry]]
- **ADRs:** ADR-0001, ADR-0002, ADR-0003, ADR-0004

## Context

The system is internal, run in production by a trusted collective. This PRD defines how the
central stack is deployed and operated, including self-hosted NetBird and Authentik. The
central server is **dual-homed**: a public HTTPS endpoint and a NetBird mesh participant.

## Goals

1. A reproducible central deployment of all components.
2. Secure custody of high-privilege secrets (NetBird management token, OIDC secret, DB creds).
3. Connectivity that survives residential NAT for Contributors.
4. Distributable agent builds for the supported platforms.

## Non-goals

- No Kubernetes/orchestration platform (explicit project non-goal). Compose for MVP.
- No multi-region/HA; single central deployment for MVP.

## Functional requirements

### Topology (central server)
- `docker-compose` (MVP) running: **Traefik**, **metering-proxy**, **control-plane**,
  **Postgres**, **Prometheus**, **Grafana**, plus self-hosted **NetBird** (management/signal,
  + relay/TURN) and **Authentik**.
- The central server (or the metering-proxy container) is a NetBird node so it can reach
  Contributor Backends over the mesh.
- NetBird relay/TURN deployed so Contributors behind residential NAT can connect.

### DNS & TLS
- `remoteinf.company.tld` → central public IP. Single Let's Encrypt cert via Traefik
  (HTTP-01 or DNS-01).

### Secrets
- NetBird management API token (control-plane only — ADR-0004), Authentik client secret,
  Postgres credentials, ACME account. Provided via env/secret files; documented and kept out
  of VCS.

### Agent distribution
- Build `agent` for `linux/{x86_64,arm64}` and `macos/{x86_64,arm64}`. Note the `netbird-embed`
  Go-toolchain build requirement (Go ≥ 1.25) and the ~50MB embedded `.so`. Provide install
  instructions and config template.

### Backups & ops
- Regular Postgres backups (the Ledger is authoritative and must survive). Document restore.
- Platform self-observability via the same Prometheus/Grafana.

## Acceptance criteria

- `docker compose up` brings up the full central stack with valid TLS on the public hostname.
- A Contributor behind residential NAT can enroll and serve traffic end-to-end.
- Secrets are injected at runtime, absent from the repo, and the NetBird management token is
  reachable only by the control-plane.
- Agent binaries build and run on all four target platforms.

## Open questions

- Self-host Authentik and NetBird in the same compose vs as external/managed dependencies.
- Central server sizing (CPU/RAM/bandwidth) for expected fleet size.
- Whether a staging environment exists for MVP or just production.
