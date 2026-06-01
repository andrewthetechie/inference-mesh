# PRD-008 — Ledger, Metrics & Attribution

- **Status:** **Deferred (post-MVP)** — ADR-0006. The MVP records no usage and ships no
  Prometheus/Grafana; the only table it needs (`routes`) is owned by PRD-001 (Foundations) for
  MVP. The full spec below (and its ADR-0005 write path) returns once the mesh + routing are
  proven. (Renumbered from PRD-0005 per ADR-0007.)
- **Date:** 2026-05-31
- **Depends on:** consumed by PRD-002, PRD-003, PRD-005 (they read/write this schema)
- **Glossary:** [[Ledger]], [[Contributor]], [[Consumer]], [[Host]], [[Backend]], [[Model]], [[Project]]
- **ADRs:** ADR-0003 (Postgres authoritative ledger; Prometheus operational only),
  ADR-0005 (metering proxy writes the Ledger directly; durable async write path),
  ADR-0006 (deferred from MVP)

## Context

Attribution is a critical requirement and is inherently per-request, high-cardinality, and
relational. PostgreSQL is the authoritative [[Ledger]]; Prometheus + Grafana cover
operational dashboards only (ADR-0003). The schema must retain enough metadata that future
contribution-weighting becomes a query/ETL change, not re-instrumentation.

## Goals

1. A durable, exact, queryable per-request Ledger with full attribution.
2. Operational visibility (rates, latency, health, active streams) via Prometheus/Grafana.
3. Answer the named attribution questions in SQL/Grafana with no bespoke UI.

## Non-goals

- No contribution *weighting* computation in MVP (reserve metadata only).
- No custom reporting API or attribution web UI (Grafana + SQL only).
- No Loki / log pipeline (deferred).

## Design decisions

These resolve the cross-cutting ambiguities decomposition depends on. They are stated up
front because they shape column types, nullability, and the write path.

### Write-path ownership (ADR-0005)
- The **metering proxy writes `requests` rows directly to Postgres** with its own connection
  pool. This is the *only* table the proxy writes, and it reads nothing from the DB
  (routes still come from the control-plane `GET /routes` API per ADR-0003).
- The **control plane owns the schema and runs all migrations**, and remains the sole
  writer of `principals`, `api_tokens`, and `routes`. ADR-0003's "no direct DB access for the
  proxy" is scoped to *route resolution*; ledger writes are the documented exception.

### Durable, non-blocking write path (ADR-0005)
- Ledger writes are **off the hot path**: the proxy hands each row to a bounded in-memory
  channel drained by a dedicated writer task. The request path **never blocks** on the
  ledger write.
- **Batch flush** on whichever comes first: **100 rows or 500 ms** linger (config-tunable).
- On Postgres unavailable: **retry with backoff**, buffering up to a bounded in-memory cap;
  **overflow spills to a local append-only file** the writer drains back on recovery.
- Delivery is **at-least-once with an idempotent upsert**: `id` is a **proxy-generated
  UUID**, inserts use `ON CONFLICT (id) DO NOTHING`, so a retry after a partial flush cannot
  double-count.

### What gets a row
- **Resolved-then-failed** requests (upstream 5xx, dial failure, timeout, client abort
  mid-stream) **are logged**: attribution is fully known, `success = false`, `status` = the
  HTTP status sent to the client, token columns null if unparsed.
- **Never-resolved** requests (no servable route → 503) are **not** logged — there is no
  Contributor/Host/Backend to attribute them to. They are visible in Prometheus (request
  rate by status) only. Consequently attribution columns are `NOT NULL`.
- Auth failures (401) are rejected by Traefik forward-auth before the proxy runs — no row by
  construction.
- `success` is defined as: **upstream responded 2xx *and* the stream completed without
  proxy-side error.** Everything else is `success = false`.

### Snapshot, not foreign key
- `requests` is an **append-only fact table of denormalized snapshots** with **no foreign
  keys** into mutable state. `contributor`, `host`, `backend`, `backend_type`, `model`,
  `consumer`, `project` are plain values copied at write time. Re-registration (which can
  change a Backend's [[Model]]) and route deletion therefore never rewrite history; the
  Ledger outlives the entities it references. The proxy already holds all snapshot values in
  its in-memory route table at request time.

## Functional requirements

### Schema (Postgres, migrated by the control plane)
- `principals` — OIDC subject, username handle, created_at. (Single table serving both
  Contributor and Consumer roles.)
- `api_tokens` — id, owner principal, name, hash, prefix, last4, **project**, created_at,
  last_used_at, revoked_at.
- `routes` — contributor, host, backend name, **backend_type**, **model**, mesh_ip,
  mesh_port, healthy, last_seen_at, created_at. PK `(contributor, host, name)`. **(For MVP
  this table is specified and owned by PRD-001 (Foundations) — it is the one table the MVP
  ships; the Registry, PRD-003, consumes it.)**
- `requests` (**the Ledger**) — append-only, no FKs:
  - `id` `uuid` PK (proxy-generated)
  - `ts` `timestamptz NOT NULL` — request **start** time (UTC)
  - `consumer` `text NOT NULL`, `project` `text NOT NULL` — snapshot (username handle / token project)
  - `contributor` `text NOT NULL`, `host` `text NOT NULL`, `backend` `text NOT NULL`,
    `backend_type` `text NOT NULL`, `model` `text NOT NULL` — snapshot
  - `prompt_tokens` `integer NULL`, `completion_tokens` `integer NULL`,
    `total_tokens` `integer NULL` — null when the Backend didn't report usage
  - `latency_ms` `integer NOT NULL`, `ttft_ms` `integer NULL` — total latency, and time to
    first token (streaming only). Tokens/sec is **derived in SQL**
    (`completion_tokens / ((latency_ms - ttft_ms)/1000.0)`), not stored.
  - `status` `smallint NOT NULL`, `success` `boolean NOT NULL`, `streamed` `boolean NOT NULL`
  - `bytes_in` `bigint NOT NULL`, `bytes_out` `bigint NOT NULL`
- **Reserved future-weighting columns** (nullable, unused in MVP): `model_size_b`,
  `gpu_class`, `vram_gb`, `est_compute_cost`. (Placement — `requests` vs `routes`/host — is
  an open question; if on `requests` they are snapshots like the rest.)

### Prometheus exposition
- Metering proxy: request rate, latency histogram, active streams gauge, tokens counter
  (labelled low-cardinality only — e.g. backend_type, status — **not** consumer×project).
- Control plane: registered/servable route counts.
- Agent: uptime, per-Backend health gauge.

### Grafana (provisioned)
- **Operational dashboard** (Prometheus datasource): request rate, p50/p95 latency, active
  streams, per-Host health/uptime.
- **Attribution dashboard** (Postgres datasource): tokens & request counts by
  contributor/host/backend, by project, by consumer, time-windowed.
- Ship SQL for the named queries: "tokens generated by Andrew's hardware for Project X this
  quarter" and "top Contributors by capacity this quarter."

### Retention
- Ledger retained indefinitely (authoritative). Prometheus short retention (operational).

## Acceptance criteria

- Each proxied, **route-resolved** request yields exactly one `requests` row once the write
  path has drained (at-least-once with idempotent upsert on the proxy-generated `id`); a
  never-resolved 503 yields no row.
- Token columns are null only when the Backend didn't report usage; attribution columns are
  always present.
- A resolved request that fails upstream is logged with `success = false` and the
  client-facing `status`.
- Re-registering a Backend with a different model does not alter historical rows.
- The two named attribution queries return correct results over a seeded dataset.
- High-cardinality attribution (consumer×project×model over a quarter) is answered from
  Postgres, not Prometheus.
- Operational and Attribution Grafana dashboards load from their respective datasources.

## Open questions

- **Migration tool:** `sqlx` migrations vs `refinery` (pick one; control-plane runs it).
- **Reserved-column placement:** keep `model_size_b/gpu_class/vram_gb/est_compute_cost` on
  `requests` as snapshots, or hang the static ones off `routes`/host and join? And where
  their values would eventually be sourced (agent-reported hardware vs model registration).
- **Indexes:** which composite indexes back the named queries
  (e.g. `(contributor, project, ts)`, `(contributor, ts)`) and whether `requests` is
  range-partitioned by `ts` for indefinite retention.
- **Named-query semantics:** "Andrew's hardware for Project X" mixes a Contributor filter
  with the Consumer's self-declared Project — confirm that is the intended meaning.
- Ledger write-path tuning (batch size / linger / spill cap) once measured under load.
