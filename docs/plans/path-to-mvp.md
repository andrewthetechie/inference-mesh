# Path to MVP

Implementation order for the inference-mesh MVP. Each phase builds on the last; within a
phase, items can be parallelized. PRD references in brackets.

For the *what* and *why*, see [`CONTEXT.md`](../../CONTEXT.md), the
[ADRs](../adr/), and the [PRDs](../prd/). This file is only about **sequencing**.

> **MVP scope (ADR-0006).** This MVP proves **routing + mesh** end-to-end first. It cuts
> Authentik/OIDC in favor of a **flat-file token** that scopes the agent's Contributor
> identity, **defers consumer-side request auth** (inference requests route unauthenticated),
> and **defers metering** (the proxy forwards bytes but writes no Ledger; no Prometheus/
> Grafana). Auth and reporting are layered back on post-MVP. See the deferred list at the
> bottom.

## Dependency spine

```
PRD-0002 routes schema (Phase 0, standalone)
PRD-0003 (flat-file Contributor token resolver, standalone)
   └─► PRD-0002 (registry & routing endpoints — use the resolver to scope registrations)
          ├─► PRD-0001 (worker agent)
          └─► PRD-0004 (ingress + routing proxy, no metering)
                 └─► PRD-0006 (deployment, trimmed)
```

Build bottom-up: the `routes` table first (depends on neither), then the standalone token
resolver, then the registry endpoints that use it to scope registrations, then the two ends
of the data path, then package the trimmed stack. (The resolver precedes the registry —
PRD-0003 → PRD-0002 — not the reverse.)

---

## Phase S — `netbird-embed` spike (hard gate)

Goal: prove the load-bearing dependency before committing to anything built on it.

`netbird-embed` (v0.3.1, single-maintainer, ~100 downloads, no docs) is untested and
carries the entire mesh thesis (ADR-0002). **No Phase 1–4 work is decomposed into committed
issues until this gate passes.**

- Stand up self-hosted NetBird (management/signal + relay/TURN) — the throwaway version of
  what Phase 4 hardens.
- Throwaway prototype: two nodes against it; node A `start_reverse_proxy(mesh_port,
  127.0.0.1:N)` exposing a loopback SSE server, node B `start_proxy`/`dial` to it.
- **Gate criteria:** byte-identical SSE round-trip through the mesh, on **Linux-x86_64 and
  macOS-arm64**, **without elevated privileges** (confirm the userspace/netstack proxy model —
  no TUN/root). Confirm the ~50MB `.so` cross-compiles for the four target platforms.
- **Also confirm:** `netbird-embed` **persists peer identity across restart** (a stopped node
  rejoins as the same persistent peer with stored credentials, no new setup key) — the
  ADR-0004-amendment sleep/wake story depends on it.

**Exit:** the round-trip works on both platforms unprivileged, or ADR-0002 is revisited.

## Phase 0 — Foundations

Goal: a buildable workspace and the one table the MVP needs.

- Cargo workspace with crates: `common`, `control-plane`, `metering-proxy` (the routing
  proxy), `agent`. [all]
- Shared types in `common`: registration payload, route key. (Ledger row / auth headers
  deferred with PRD-0005 / consumer auth.)
- Postgres schema + migrations: **`routes` only** (`contributor, host, backend name,
  backend_type, model, mesh_ip, mesh_port, healthy, last_seen_at, created_at`; PK
  `(contributor, host, name)`), with reserved weighting columns. `principals`, `api_tokens`,
  and `requests` are deferred (PRD-0005). [PRD-0002]
- Local dev: Postgres via compose, migration runner wired into CI.

**Exit:** `cargo build` is green; the `routes` migration applies to a local Postgres.

## Phase 1 — Flat-file Contributor tokens [PRD-0003]

Goal: the control plane can turn a bearer token into a Contributor handle, cheaply.

- Flat-file token store (TOML/JSON): `token → Contributor handle`. Loaded at startup;
  path via config. Plaintext compare is fine to start (hashing is a fast-follow).
- A `resolve_contributor(token) → handle | 401` check used to authenticate the agent-facing
  control-plane endpoints (`/enroll`, `/registrations`, `/heartbeat`).
- **No OIDC, no token-lifecycle API, no `/authz`, no `im` CLI** — all deferred (ADR-0006).

**Exit:** a token in the file resolves to its handle; an unknown/edited-out token returns 401.

## Phase 2 — Registry & routing [PRD-0002]

Goal: agents can enroll/register/heartbeat and the proxy can resolve routes.

- `POST /enroll` brokering one-time ephemeral NetBird setup keys (NetBird mgmt API). [ADR-0004]
- `PUT /registrations` (handle-scoped from the token, name-uniqueness) and `POST /heartbeat`.
  **Contributor is taken from the token's resolved handle, never the body.**
- TTL reaper + health gating; servable view.
- `GET /routes` resolution endpoint for the proxy (unauthenticated / mesh-trust for MVP — no
  consumer auth gate; see ADR-0006 and the open question on `/routes` trust).

**Exit:** a simulated agent registers + heartbeats; servable routes appear and expire on TTL;
a token mapped to `aherrington` cannot register a Host under `jriley`.

## Phase 3 — Data path ends (parallel)

Both depend on Phase 2 and can proceed together.

### 3a — Worker agent [PRD-0001]
- **Flat-file token in config** (not OIDC); sent as the bearer on control-plane calls.
- `netbird-embed` connect; mesh IP from `status()`.
- `start_reverse_proxy` per Backend; registration + 10s heartbeats with local health probes.
- Reconnect/sleep-wake resilience; graceful deregister.
- Cross-compile Linux/macOS × x86_64/arm64.

### 3b — Ingress & routing proxy [PRD-0004]
- Traefik: single domain, Let's Encrypt, **path routing only** (no forward-auth, no `X-IM-*`
  handling for MVP).
- Rust proxy: path → route key, prefix strip, polled in-memory route table, 503 on
  not-servable.
- Mesh dial via `netbird-embed`; bidirectional streaming preserving SSE/WebSocket, no body
  modification.
- **No response observation, no token parsers, no Ledger write** — deferred (ADR-0006).

**Exit:** end-to-end **unauthenticated** request from a client through Traefik → proxy → mesh
→ agent → loopback Backend, byte-identical, with SSE preserved.

## Phase 4 — Deployment [PRD-0006]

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

In rough order of how they come back, per ADR-0006:

1. **Consumer auth & identity** [PRD-0003 target]: Authentik OIDC (device + auth-code),
   auto-provisioned `principals`, `ri_live_` token lifecycle (create/list/rotate/revoke,
   hashed at rest, one Project per token), `GET /authz` forward-auth, Traefik forward-auth +
   `X-IM-*` stripping, the `im` CLI.
2. **Metering** [PRD-0004 target]: response tee, per-backend-type token parsers
   (`llamacpp`, `vllm`) with null fallback, transport-fact capture.
3. **Ledger, metrics & attribution** [PRD-0005]: `principals` / `api_tokens` / `requests`
   tables, async/batched Ledger writes, Prometheus exposition, Grafana Operational +
   Attribution dashboards and the named SQL queries.

## Open questions — resolved (2026-05-31 grilling)

Resolved and written into the PRDs/ADRs; kept here as a decomposition checklist:

- **`/routes` trust** → internal **compose network**, unauthenticated, control-plane API port
  unpublished (PRD-0002/0004). Service-token/mTLS is post-MVP.
- **Flat-file token store** → TOML `[tokens]`, linear **constant-time** scan, **restart-only**
  reload, many-tokens→one-handle (PRD-0003). Hashing stays a fast-follow.
- **Agent token location** → `0600` file, not keychain (PRD-0001).
- **Registration contract** → `{ host, backends:[{name,type,model,mesh_ip,mesh_port}] }`,
  **full-state-per-Host upsert**; `mesh_port` OS-assigned & reported; deregister = empty `PUT`
  (PRD-0001/0002). Repo `common` types are scaffolding, to be rewritten to this shape.
- **Route lifecycle** → soft-unservable → **hard-delete after ~5 min grace**; reaper ~10s
  (PRD-0002).
- **Health probe** → uniform `GET /health`, 2s, 200=healthy (PRD-0001).
- **Central proxy mesh join** → statically-provisioned **persistent** peer at deploy, not via
  `/enroll` (PRD-0006, ADR-0004 amendment).
- **Contributor peers** → **persistent, not ephemeral**; identity persisted for sleep/wake
  (ADR-0004 amendment, PRD-0001).
- **Deployment** → self-host NetBird in-compose (split-able); ~4 vCPU/8 GB, measure-not-
  pre-optimize; **prod-only** (local compose = pre-prod) (PRD-0006).
- **Build order** → `routes` schema (P0) → token resolver (P1) → registry endpoints (P2);
  PRD-0003 → PRD-0002, not the reverse.

### Still genuinely deferred (not MVP blockers)

- Proxy tee/backpressure bounds; WebSocket token accounting — return **with metering** (PRD-0004).
- When to introduce token **hashing** — fast-follow after the flat-file store ships (PRD-0003).

### The one true risk gate

- **Phase S** — `netbird-embed` is unproven (v0.3.1, single maintainer, ~100 downloads). Prove
  unprivileged SSE round-trip + identity persistence on Linux-x86_64 & macOS-arm64 **before**
  decomposing Phases 1–4. If it fails, ADR-0002 is revisited.
