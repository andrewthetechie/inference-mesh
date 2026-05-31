# 3. PostgreSQL is the authoritative per-request ledger; Prometheus is operational only

Date: 2026-05-30

## Status

Accepted

## Context

Attribution and contribution accounting are critical requirements. The questions the
system must answer are per-request, high-cardinality, and relational, e.g. "how many
tokens has Andrew's hardware generated for Project X this quarter?" and "which Contributors
provided the most capacity?" Each record carries `(consumer, project, contributor, host,
backend, model, tokens, latency, success, streamed, timestamp, …)`.

The vision names Prometheus + Grafana + Loki. Prometheus is a time-series database: it is
poor at high-cardinality label combinations (`consumer × project × model`), down-samples,
and expires data — so it cannot reliably answer exact, long-window accounting queries. The
future plan to weight contributions (by model size, GPU class, VRAM, throughput) also
requires preserving rich per-request metadata that Prometheus does not retain.

## Decision

Use two stores with distinct jobs:

- **PostgreSQL = the authoritative per-request ledger.** The Metering proxy writes one row
  per request with all attribution fields and enough metadata to support future
  compute-weighting (even though weights are not computed in MVP). All attribution and
  accounting queries run against Postgres in SQL.
- **Prometheus + Grafana = operational dashboards only.** Aggregate, low-cardinality
  time-series — request rates, latency histograms, active streams, per-host uptime and
  health — for operating the mesh, not for accounting.

Loki / a log pipeline is **deferred** out of MVP; structured logs to stdout suffice for v1.

## Consequences

- Accounting is exact and auditable, and survives arbitrarily long time windows.
- We own a Postgres write path on the request hot path (the Metering proxy must persist
  rows without adding latency — async/batched writes).
- Two systems to operate, but each is used where it is strong; no attempt to force
  accounting into Prometheus.
- Rich metadata is retained from day one, so future contribution-weighting is a query/ETL
  change, not a re-instrumentation.
