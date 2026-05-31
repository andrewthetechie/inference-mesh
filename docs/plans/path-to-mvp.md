# Path to MVP

Implementation order for the inference-mesh MVP. Each phase builds on the last; within a
phase, items can be parallelized. PRD references in brackets.

For the *what* and *why*, see [`CONTEXT.md`](../../CONTEXT.md), the
[ADRs](../adr/), and the [PRDs](../prd/). This file is only about **sequencing**.

## Dependency spine

```
PRD-0005 (schema)
   └─► PRD-0003 (identity & tokens)
          └─► PRD-0002 (registry & routing)
                 ├─► PRD-0001 (worker agent)
                 └─► PRD-0004 (ingress & metering proxy)
                        └─► PRD-0005 (ledger writes + dashboards)
                               └─► PRD-0006 (deployment)
```

Build bottom-up: data model first, then identity, then the control plane, then the two ends
of the data path, then wire metrics through, then package it for deployment.

---

## Phase 0 — Foundations

Goal: a buildable workspace and the schema everything else depends on.

- Cargo workspace with crates: `common`, `control-plane`, `metering-proxy`, `agent`. [all]
- Shared types in `common`: registration payload, route key, ledger row, auth headers.
- Postgres schema + migrations: `principals`, `api_tokens`, `routes`, `requests` (Ledger),
  reserved weighting columns. [PRD-0005]
- Local dev: Postgres via compose, migration runner wired into CI.

**Exit:** `cargo build` is green; migrations apply to a local Postgres.

## Phase 1 — Identity & tokens [PRD-0003]

Goal: we can authenticate a human/agent and mint attributable tokens.

- Authentik OIDC device-code + auth-code integration; username claim → Contributor handle.
- Auto-provisioning of principals on first login.
- API token lifecycle: create/list/rotate/revoke, `ri_live_` format, hashed at rest,
  one immutable Project per token.
- `GET /authz` forward-auth endpoint returning `X-IM-Consumer` / `X-IM-Project`.
- `im` CLI: `login`, `token …`.

**Exit:** a minted token validates through `/authz`; revoke returns 401; CLI works.

## Phase 2 — Registry & routing [PRD-0002]

Goal: agents can enroll/register/heartbeat and the proxy can resolve routes.

- `POST /enroll` brokering one-time ephemeral NetBird setup keys (NetBird mgmt API). [ADR-0004]
- `PUT /registrations` (identity-scoped, name-uniqueness) and `POST /heartbeat`.
- TTL reaper + health gating; servable view.
- `GET /routes` resolution endpoint for the proxy.

**Exit:** a simulated agent registers + heartbeats; servable routes appear and expire on TTL;
cross-Contributor registration is rejected.

## Phase 3 — Data path ends (parallel)

Both depend on Phase 2 and can proceed together.

### 3a — Worker agent [PRD-0001]
- OIDC device-flow login + token cache.
- `netbird-embed` connect; mesh IP from `status()`.
- `start_reverse_proxy` per Backend; registration + 10s heartbeats with local health probes.
- Reconnect/sleep-wake resilience; graceful deregister.
- Cross-compile Linux/macOS × x86_64/arm64.

### 3b — Ingress & metering proxy [PRD-0004]
- Traefik: single domain, Let's Encrypt, forward-auth middleware, `X-IM-*` strip.
- Rust proxy: path → route key, prefix strip, polled in-memory route table, 503 on
  not-servable.
- Mesh dial via `netbird-embed`; bidirectional streaming preserving SSE/WebSocket, no body
  modification.
- Response observation + per-backend-type token parsers (`llamacpp`, `vllm`), null fallback.

**Exit:** end-to-end authenticated request from a client through Traefik → proxy → mesh →
agent → loopback Backend, byte-identical, with SSE preserved.

## Phase 4 — Metrics & attribution [PRD-0005]

Goal: every request is recorded and the attribution questions are answerable.

- Ledger writes from the proxy (async/batched) with full attribution.
- Prometheus exposition from proxy, control-plane, agent.
- Grafana: Operational dashboard (Prometheus) + Attribution dashboard (Postgres) + the named
  SQL queries.

**Exit:** one Ledger row per request with correct attribution; the two named attribution
queries return correct results; dashboards load.

## Phase 5 — Deployment [PRD-0006]

Goal: the collective can actually run it.

- `docker-compose` central stack: Traefik, control-plane, metering-proxy, Postgres,
  Prometheus, Grafana, self-hosted NetBird (+ relay/TURN), Authentik.
- DNS + TLS for the public hostname; secret injection (NetBird mgmt token scoped to
  control-plane).
- Agent build/distribution + install docs; Postgres backups.

**Exit:** `docker compose up` yields a working public endpoint; a Contributor behind
residential NAT enrolls and serves traffic; backups verified.

---

## Open questions to resolve before/while building

Carried from the PRDs — none are architectural blockers:

- Metering-proxy → control-plane `/routes` auth (service token vs mesh-only trust vs mTLS).
- API token hashing scheme + revoke cache invalidation.
- Proxy tee/backpressure bounds for large streams; WebSocket = transport-only accounting.
- Agent token-cache location (keychain vs `0600` file).
- Self-host Authentik/NetBird in-compose vs external; central server sizing.
