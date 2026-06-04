# PRD-003 — Control Plane: Registry & Routing

- **Status:** Draft
- **Date:** 2026-05-31
- **Depends on:** PRD-002 (flat-file token → Contributor handle, used to scope registrations);
  PRD-001 (workspace + the `routes` migration this PRD consumes)
- **Glossary:** [[Registry]], [[Route key]], [[Health]], [[Control plane]], [[Worker agent]], [[Metering proxy]]
- **ADRs:** ADR-0002, ADR-0003, ADR-0004, ADR-0006, ADR-0007

> **MVP note (ADR-0006):** agent-facing endpoints are authenticated with a **flat-file token**
> (PRD-002), not OIDC. The Contributor handle is still derived **server-side** from the
> credential, never the body — only the credential type changes. This PRD is the only **writer**
> of route state, but it **consumes** the `routes` schema created by PRD-001 (Foundations) — it
> does not own the migration (ADR-0007). The schema moved out of the deferred old PRD-0005
> (now PRD-008).

## Context

The Registry is the control-plane source of record for which [[Route key]]s exist, their
mesh addresses, declared [[Model]], [[Health]], and last heartbeat. It also brokers NetBird
setup keys at enrollment (ADR-0004). It lives inside the single `control-plane` binary
(see [[Control plane]]) and is the only writer of route state to Postgres.

## Goals

1. Let an authenticated Contributor's agent enroll, register Backends, and heartbeat.
2. Maintain an accurate, health-gated, TTL-expiring view of servable routes.
3. Serve route resolution to the Metering proxy without giving it direct DB access (ADR-0003).

## Non-goals

- No scheduling, load balancing, or model selection across routes.
- No request proxying (that is the Metering proxy).

## Functional requirements

### Schema (`routes` table — created by PRD-001, consumed here)
The `routes` migration is **owned by PRD-001 (Foundations)**; this PRD reads and writes the
table but does not define it. For reference, the shape it relies on:
- `routes` — contributor, host, backend name, **backend_type**, **model**, mesh_ip, mesh_port,
  healthy, last_seen_at, created_at. PK `(contributor, host, name)`.
- **Reserved future-weighting columns** (nullable, unused in MVP): `model_size_b`,
  `gpu_class`, `vram_gb`. (`principals`, `api_tokens`, `requests` are deferred — PRD-008.)

### Enrollment (`POST /enroll`)
- Auth: a valid flat-file token resolving to a Contributor (PRD-002).
- Mints a one-time, short-expiry NetBird setup key via the NetBird management API
  (`POST /api/setup-keys`, `usage_limit: 1`, `ephemeral: false`), optionally tagging the peer
  to the Contributor via `auto_groups`. Returns the key. The NetBird management token is held
  only by the Control plane (ADR-0004). Peers are persistent (not ephemeral) per the ADR-0004
  amendment (2026-05-31) to support PRD-004's sleeping-laptops requirement: ephemeral peers
  would be reaped after a short offline window, forcing re-enroll on every wake.

### Registration (`PUT /registrations`)
- Auth: flat-file token → Contributor handle. **Contributor is taken from the resolved token,
  never the body.**
- Body: `{ host, backends: [{ name, type, model, mesh_ip, mesh_port }] }`.
- **Full-state-per-Host upsert** (PUT semantics): the body is the *complete* set of that
  Host's Backends. The Registry upserts each `(contributor, host, name)` ([[Route key]]) and
  **removes any route for that `(contributor, host)` whose `name` is absent from the body**.
  This makes backend-removal and sleep/wake re-registration self-healing with no separate
  delete endpoint. `mesh_ip`/`mesh_port` are the agent's mesh-reachable address (from
  `status().ip` + the assigned reverse-proxy port); the Backend's loopback port is
  agent-internal and never sent.
- Enforces Backend `name` uniqueness within the Host. Rejects registration for a Contributor
  other than the authenticated one.
- Note: the `common` registration types in the repo today are scaffolding for CI/Cargo and
  will be rewritten to this shape (per-Backend stub → `{ host, backends: [...] }`).

### Heartbeat (`POST /heartbeat`)
- Body: `{ host, backends: [{ name, healthy: bool }] }`. Updates `last_seen` and per-Backend
  health.

### TTL & health gating (lifecycle state machine)
- **Servable** iff heartbeat within **~30s** (3 missed 10s beats) **and** the Backend's last
  probe healthy (see [[Health]]). Only servable routes are returned by `GET /routes`.
- **Soft-unservable**: missed >30s **or** probe unhealthy → the row is **kept** with
  `healthy=false` and **excluded** from `GET /routes`. Keeps the row for debugging and avoids
  churn on brief blips.
- **Hard-delete** triggers: (a) no heartbeat for a longer **grace window (~5 min)** →
  reaper deletes; (b) **explicit deregister** (a Backend absent from a full-state `PUT`, or an
  empty `PUT` for the Host) → deleted **immediately**.
- The reaper runs every **~10s** (aligned to the heartbeat interval). Hard-delete (not
  soft-delete) for MVP: there is **no Ledger** to preserve history (ADR-0006), and the
  `routes` table is pure current-state.

### Route resolution (`GET /routes`)
- Consumed by the Metering proxy. Returns currently **servable** routes with
  `(contributor, host, backend) → { mesh_ip, mesh_port, type, model }`.
- Supports a bulk fetch for the proxy's in-memory table (polled every 2–5s) plus single-key
  lookup for cache misses. Unservable/absent keys are simply not returned (proxy → 503).

## Interfaces

- REST/JSON. Agent endpoints authenticated via a flat-file bearer token (PRD-002). The
  `GET /routes` endpoint is an internal/service call from the routing proxy — reached over the
  **internal compose network**, unauthenticated, for MVP (ADR-0006). The control-plane's API
  port is **never published to the host** (only the proxy and Traefik are public-facing); that
  is the trust boundary. The target auth (service token vs mTLS) returns post-MVP — see Open
  questions.

## Acceptance criteria

- A registered, heartbeating, healthy Backend appears in `GET /routes`; stopping heartbeats
  removes it within the TTL window.
- An agent authenticated as `aherrington` cannot register a Host under `jriley` (rejected).
- Two Backends with the same `name` on one Host are rejected; the same `name` on two Hosts is
  fine.
- `POST /enroll` returns a usable single-use setup key and the resulting peer is tagged to the
  Contributor.

## Open questions

- Metering-proxy → `GET /routes` auth: service token vs mesh-only network trust vs mTLS.
- ~~Soft-delete vs hard-delete expired routes~~ — **resolved**: soft-unservable → hard-delete
  after ~5 min grace; explicit deregister deletes immediately; reaper ~10s. (No Ledger in MVP.)
