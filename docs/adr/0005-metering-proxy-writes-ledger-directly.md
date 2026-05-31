# 5. The metering proxy writes the Ledger directly, via a durable async write path

Date: 2026-05-31

## Status

Accepted

## Context

ADR-0003 makes Postgres the authoritative per-request [[Ledger]] and states the Metering
proxy must persist rows "without adding latency (async/batched writes)." It also says route
resolution must be served to the proxy "without giving it direct DB access," and PRD-0002
declares the control plane "the only writer of route state to Postgres." Read together,
these left the *ledger write path* genuinely undefined: does the proxy write `requests`
directly, or hand rows to the control plane over an API? And what happens to a row when
Postgres is slow or down while the request itself has already succeeded?

This matters because the ledger write is per-request and on the hot path, and because
accounting is a stated critical requirement — losing rows during a DB blip would undercut
the "authoritative" premise of ADR-0003.

## Decision

**The metering proxy writes `requests` rows directly to Postgres.** This is the only table
the proxy writes; it reads nothing from the DB (routes still come from the control plane's
`GET /routes`). The control plane retains ownership of the schema, runs all migrations, and
remains the sole writer of `principals`, `api_tokens`, and `routes`. ADR-0003's "no direct
DB access" rule is hereby scoped to *route resolution*; the ledger write is the documented
exception.

The write path is **durable and non-blocking**:

- Rows go to a bounded in-memory channel drained by a dedicated writer task. The request
  path never blocks on the write.
- Batches flush on whichever comes first: 100 rows or 500 ms (config-tunable).
- On Postgres unavailable, the writer retries with backoff and buffers up to a bounded cap;
  overflow spills to a local append-only file that is drained back on recovery.
- Delivery is at-least-once with an idempotent upsert: `id` is a proxy-generated UUID and
  inserts use `ON CONFLICT (id) DO NOTHING`, so retries cannot double-count.

## Consequences

- The proxy needs Postgres credentials in deployment (PRD-0006), scoped to `INSERT` on
  `requests` only.
- The control plane is not a throughput bottleneck or a single point of failure for
  accounting; the data path owns its own write throughput.
- "Exactly one row per request" holds as *at-least-once with idempotent upsert, once the
  write path drains* — exact across DB outages as long as the proxy host's spill file
  survives, rather than only while the DB is up.
- Two binaries now touch Postgres (control plane for control state, proxy for the ledger),
  a deliberate narrowing of ADR-0003's wording rather than a contradiction of it.
- The alternative — proxy → control-plane `POST /ledger` ingest — was rejected: it adds a
  hot-path network hop and couples accounting availability to the control plane, for the
  sole benefit of a single DB-touching binary.
