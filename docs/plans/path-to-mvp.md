# Path to MVP

Build order for the inference-mesh MVP, expressed as a **3-digit PRD sequence**. Ascending
PRD number == build order (ADR-0007): work `001`, then `002`, and so on. Within a PRD, items
can be parallelized. `004` and `005` are mutually independent and may run concurrently.

For the *what* and *why*, see [`CONTEXT.md`](../../CONTEXT.md), the [ADRs](../adr/), and the
[PRDs](../prd/). This file is only about **sequencing**.

> **MVP scope (ADR-0006).** This MVP proves **routing + mesh** end-to-end first. It cuts
> Authentik/OIDC in favor of a **flat-file token** that scopes the agent's Contributor
> identity, **defers consumer-side request auth** (inference requests route unauthenticated),
> and **defers metering** (the proxy forwards bytes but writes no Ledger; no Prometheus/
> Grafana). Auth and metering ride as *Post-MVP* sections inside their PRDs; the Ledger
> returns as deferred PRD-008. See the deferred list at the bottom.

> **Numbering (ADR-0007).** PRDs were renumbered from the old 4-digit topic-stable scheme to a
> 3-digit build-order scheme. Old→new: `0003→002`, `0002→003`, `0001→004`, `0004→005`,
> `0006→006`, `0005→008` (deferred); `001` Foundations is new; the spike keeps `007`. The file
> rewrites + cross-ref remap are tracked in [`prd-renumber-migration.md`](./prd-renumber-migration.md).

## Dependency spine

```
PRD-001 Foundations (workspace + routes schema + common types — depends on neither)
   └─► PRD-002 Contributor tokens (flat-file resolver, standalone)
          └─► PRD-003 Registry & routing (uses the resolver to scope registrations;
              consumes 001's routes schema)
                 ├─► PRD-004 Worker agent          ┐ independent — may run in parallel
                 └─► PRD-005 Ingress + routing proxy ┘ (no metering)
                        └─► PRD-006 Deployment (trimmed)
```

Build bottom-up: the workspace and the `routes` table first (depend on nothing), then the
standalone token resolver, then the registry endpoints that use it to scope registrations,
then the two ends of the data path, then package the trimmed stack. The resolver precedes the
registry (PRD-002 → PRD-003), not the reverse.

---

## Gate — `netbird-embed` spike [PRD-007] — **GO** (2026-06-01)

Goal: prove the load-bearing dependency before committing to anything built on it.

`netbird-embed` (v0.3.1, single-maintainer, ~100 downloads, no docs) carries the entire mesh
thesis (ADR-0002). **Gate passed — PRD-001…006 may now be decomposed.**

- ✅ Self-hosted NetBird stack (management/signal + relay/TURN + Zitadel IdP) brought up
  headlessly with documented runbook.
- ✅ Byte-identical SSE round-trip through the mesh on **Linux-x86_64 and macOS-arm64**,
  **unprivileged** (userspace/netstack — no TUN/root).
- ✅ Identity persists across restart on both platforms (`~/.netbird/config.json`).
- ✅ Cross-compile matrix: 2/4 native builds pass; macOS→Linux cross fails (openssl-sys
  sysroot — host toolchain limitation, solvable with CI native runners).
- ⚠️ Go toolchain ceiling: **≤ 1.25** (Go 1.26 breaks vendored gvisor).

**Exit:** **GO** — recorded in ADR-0002. Replication guide: `docs/netbird-spike-guide.md`.

## PRD-001 — Foundations

Goal: a buildable workspace and the one table the MVP needs.

- Cargo workspace with crates: `common`, `control-plane`, `metering-proxy` (the routing
  proxy), `agent`.
- Shared types in `common`: registration payload, route key. (Ledger row / auth headers
  deferred with PRD-008 / consumer auth.)
- Postgres schema + migrations: **`routes` only** (`contributor, host, backend name,
  backend_type, model, mesh_ip, mesh_port, healthy, last_seen_at, created_at`; PK
  `(contributor, host, name)`), with reserved weighting columns. `principals`, `api_tokens`,
  and `requests` are deferred (PRD-008). **PRD-001 owns this migration**; PRD-003 consumes it.
- Local dev: Postgres via compose, migration runner wired into CI.

**Exit:** `cargo build` is green; the `routes` migration applies to a local Postgres.

## PRD-002 — Flat-file Contributor tokens

Goal: the control plane can turn a bearer token into a Contributor handle, cheaply.

- Flat-file token store (TOML/JSON): `token → Contributor handle`. Loaded at startup;
  path via config. Plaintext compare is fine to start (hashing is a fast-follow).
- A `resolve_contributor(token) → handle | 401` check used to authenticate the agent-facing
  control-plane endpoints (`/enroll`, `/registrations`, `/heartbeat`).
- **No OIDC, no token-lifecycle API, no `/authz`, no `im` CLI** — all deferred to this PRD's
  *Post-MVP: consumer auth* section (ADR-0006).

**Exit:** a token in the file resolves to its handle; an unknown/edited-out token returns 401.

## PRD-003 — Registry & routing

Goal: agents can enroll/register/heartbeat and the proxy can resolve routes.

- `POST /enroll` brokering one-time ephemeral NetBird setup keys (NetBird mgmt API). [ADR-0004]
- `PUT /registrations` (handle-scoped from the token, name-uniqueness) and `POST /heartbeat`.
  **Contributor is taken from the token's resolved handle, never the body.**
- TTL reaper + health gating; servable view. **Consumes the `routes` schema from PRD-001.**
- `GET /routes` resolution endpoint for the proxy (unauthenticated / mesh-trust for MVP — no
  consumer auth gate; see ADR-0006 and the resolved `/routes` trust note below).

**Exit:** a simulated agent registers + heartbeats; servable routes appear and expire on TTL;
a token mapped to `aherrington` cannot register a Host under `jriley`.

## PRD-004 — Worker agent

Independent of PRD-005; both depend on PRD-003 and can proceed together.

- **Flat-file token in config** (not OIDC); sent as the bearer on control-plane calls.
- `netbird-embed` connect; mesh IP from `status()`.
- `start_reverse_proxy` per Backend; registration + 10s heartbeats with local health probes.
- Reconnect/sleep-wake resilience; graceful deregister.
- Cross-compile Linux/macOS × x86_64/arm64.

## PRD-005 — Ingress & routing proxy

Independent of PRD-004; both depend on PRD-003.

- Traefik: single domain, Let's Encrypt, **path routing only** (no forward-auth, no `X-IM-*`
  handling for MVP).
- Rust proxy: path → route key, prefix strip, polled in-memory route table, 503 on
  not-servable.
- Mesh dial via `netbird-embed`; bidirectional streaming preserving SSE/WebSocket, no body
  modification.
- **No response observation, no token parsers, no Ledger write** — deferred to this PRD's
  *Post-MVP: metering* section (ADR-0006).

**Exit (PRD-004 + PRD-005):** end-to-end **unauthenticated** request from a client through
Traefik → proxy → mesh → agent → loopback Backend, byte-identical, with SSE preserved.

## PRD-006 — Deployment

Goal: the collective can actually run the proof-of-concept.

- `docker-compose` central stack: Traefik, control-plane, metering-proxy (routing only),
  Postgres, self-hosted NetBird (+ relay/TURN). **No Authentik, Prometheus, or Grafana.**
- DNS + TLS for the public hostname; secret injection (NetBird mgmt token scoped to
  control-plane; flat-file token store mounted to control-plane).
- Agent build/distribution + install docs; Postgres backups.
- **Keep the endpoint private/network-restricted** — it is unauthenticated for MVP (ADR-0006).

**Exit:** `docker compose up` yields a working public endpoint; a Contributor behind
residential NAT enrolls (with a flat-file token) and serves traffic; backups verified.

---

## Deferred to post-MVP (return after the mesh is proven)

In rough order of how they come back, per ADR-0006. The first two ride as *Post-MVP* sections
inside their PRDs; the third is a standalone deferred PRD.

1. **Consumer auth & identity** [PRD-002 *Post-MVP* section]: Authentik OIDC (device +
   auth-code), auto-provisioned `principals`, `ri_live_` token lifecycle (create/list/rotate/
   revoke, hashed at rest, one Project per token), `GET /authz` forward-auth, Traefik
   forward-auth + `X-IM-*` stripping, the `im` CLI.
2. **Metering** [PRD-005 *Post-MVP* section]: response tee, per-backend-type token parsers
   (`llamacpp`, `vllm`) with null fallback, transport-fact capture.
3. **Ledger, metrics & attribution** [PRD-008, deferred]: `principals` / `api_tokens` /
   `requests` tables, async/batched Ledger writes, Prometheus exposition, Grafana Operational +
   Attribution dashboards and the named SQL queries.

## Resolved decisions (decomposition checklist)

Resolved and written into the PRDs/ADRs; kept here as a decomposition checklist:

- **`/routes` trust** → internal **compose network**, unauthenticated, control-plane API port
  unpublished (PRD-003/005). Service-token/mTLS is post-MVP.
- **Flat-file token store** → TOML `[tokens]`, linear **constant-time** scan, **restart-only**
  reload, many-tokens→one-handle (PRD-002). Hashing stays a fast-follow.
- **Agent token location** → `0600` file, not keychain (PRD-004).
- **Registration contract** → `{ host, backends:[{name,type,model,mesh_ip,mesh_port}] }`,
  **full-state-per-Host upsert**; `mesh_port` OS-assigned & reported; deregister = empty `PUT`
  (PRD-003/004). Repo `common` types are scaffolding, to be rewritten to this shape (PRD-001).
- **Route lifecycle** → soft-unservable → **hard-delete after ~5 min grace**; reaper ~10s
  (PRD-003).
- **Health probe** → uniform `GET /health`, 2s, 200=healthy (PRD-004).
- **Central proxy mesh join** → statically-provisioned **persistent** peer at deploy, not via
  `/enroll` (PRD-006, ADR-0004 amendment).
- **Contributor peers** → **persistent, not ephemeral**; identity persisted for sleep/wake
  (ADR-0004 amendment, PRD-004).
- **Deployment** → self-host NetBird in-compose (split-able); ~4 vCPU/8 GB, measure-not-
  pre-optimize; **prod-only** (local compose = pre-prod) (PRD-006).
- **Schema ownership** → `routes` migration owned by **PRD-001** (Foundations), consumed by
  PRD-003; future `principals`/`api_tokens`/`requests` land with PRD-008 (ADR-0007).
- **Build order = number** → `001` Foundations → `002` tokens → `003` registry → `004` agent /
  `005` proxy → `006` deployment; `008` Ledger deferred (ADR-0007).

### Still genuinely deferred (not MVP blockers)

- Proxy tee/backpressure bounds; WebSocket token accounting — return **with metering**
  (PRD-005 *Post-MVP*).
- When to introduce token **hashing** — fast-follow after the flat-file store ships (PRD-002).

### The one true risk gate — **PASSED** (2026-06-01)

- **PRD-007 spike** — `netbird-embed` v0.3.1 proven: unprivileged SSE round-trip + identity
  persistence on Linux-x86_64 & macOS-arm64. ADR-0002 confirmed as GO. PRD-001…006 may be
  decomposed. See ADR-0002 for the full results table and `docs/netbird-spike-guide.md` for
  replication steps.
