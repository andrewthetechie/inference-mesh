# PRD-006 — Deployment & Infrastructure

- **Status:** Draft — MVP stack trimmed per ADR-0006 (no Authentik, Prometheus, or Grafana).
- **Date:** 2026-05-31
- **Depends on:** PRD-002, PRD-003, PRD-004, PRD-005 (PRD-008 deferred from MVP)
- **Glossary:** [[Ingress]], [[Control plane]], [[Metering proxy]], [[Registry]]
- **ADRs:** ADR-0001, ADR-0002, ADR-0003, ADR-0004, ADR-0006

## Context

The system is internal, run in production by a trusted collective. This PRD defines how the
central stack is deployed and operated, including self-hosted NetBird. The central server is
**dual-homed**: a public HTTPS endpoint and a NetBird mesh participant.

> **MVP note (ADR-0006):** the MVP stack drops **Authentik**, **Prometheus**, and **Grafana**;
> the public endpoint is **unauthenticated** and must be kept private/network-restricted.
> Those components (and OIDC secrets) return with the PRD-002 *Post-MVP* / PRD-008 targets.

## Goals

1. A reproducible central deployment of all components.
2. Secure custody of high-privilege secrets (NetBird management token, OIDC secret, DB creds).
3. Connectivity that survives residential NAT for Contributors.
4. Distributable agent builds for the supported platforms.

## Non-goals

- No Kubernetes/orchestration platform (explicit project non-goal). Compose for MVP.
- No multi-region/HA; single central deployment for MVP.

## Functional requirements

### Topology (central server, MVP — ADR-0006)
- `docker-compose` running: **Traefik** (TLS + path routing only), **metering-proxy**
  (routing only), **control-plane**, **Postgres**, plus self-hosted **NetBird**
  (management/signal, + relay/TURN). **No Authentik, Prometheus, or Grafana for MVP.**
- The central server (or the metering-proxy container) is a NetBird node so it can reach
  Contributor Backends over the mesh. It joins as a **statically-provisioned, long-lived
  (non-ephemeral) peer**, set up **once at deploy time** with a setup key the operator
  generates out-of-band and injects as a secret (see Secrets). It is **not** an enrollee:
  the ephemeral single-use `/enroll` broker (ADR-0004) is contributor-agents-only and does
  not apply to central components.
- NetBird relay/TURN deployed so Contributors behind residential NAT can connect.

### DNS & TLS
- `remoteinf.company.tld` → central public IP. Single Let's Encrypt cert via Traefik
  (HTTP-01 or DNS-01).

### Secrets
- **MVP (ADR-0006):** NetBird management API token (control-plane only — ADR-0004), the
  central proxy's **long-lived NetBird setup key / peer credential** (metering-proxy only;
  provisioned once at deploy), the **flat-file token store** (mounted to control-plane,
  `0600`), Postgres credentials, ACME account. Provided via env/secret files; documented and
  kept out of VCS.
- **Deferred:** Authentik client secret (returns with OIDC).

### Agent distribution
- Build `agent` for `linux/{x86_64,arm64}` and `macos/{x86_64,arm64}`. Note the `netbird-embed`
  Go-toolchain build requirement (Go ≥ 1.25) and the ~50MB embedded `.so`. Provide install
  instructions and config template.

### Backups & ops
- Regular Postgres backups (covers the `routes` table for MVP; becomes the authoritative
  Ledger backup when PRD-008 returns). Document restore.
- Platform self-observability via Prometheus/Grafana is **deferred** with PRD-008 (ADR-0006);
  MVP relies on container/structured logs.

## Acceptance criteria

- `docker compose up` brings up the trimmed central stack (Traefik, control-plane,
  metering-proxy, Postgres, NetBird) with valid TLS on the public hostname.
- A Contributor behind residential NAT can enroll (with a flat-file token) and serve traffic
  end-to-end.
- Secrets are injected at runtime, absent from the repo, and the NetBird management token is
  reachable only by the control-plane.
- Agent binaries build and run on all four target platforms.

## Open questions

- ~~Self-host NetBird in the same compose vs external/managed~~ — **resolved**: self-host
  **in the same compose** for MVP, isolated as its own compose file via `include`/profile (it
  is itself a multi-container stack with its own datastore) so it can be split out later.
- ~~Central server sizing~~ — **resolved (as measure-don't-pre-optimize)**: the central proxy
  is **in the data path** (it `dial`s every backend, so **all inference bandwidth transits
  it** — not just relay/TURN). Start with **one modest VM (~4 vCPU / 8 GB, generous
  bandwidth)** and measure during MVP.
- ~~Staging vs production~~ — **resolved**: **production only** for MVP; local docker-compose
  is the pre-prod environment. A real staging env is post-MVP.
