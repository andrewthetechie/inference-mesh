# PRD-001 — Foundations

- **Status:** Draft
- **Date:** 2026-06-01
- **Depends on:** None (this is the first PRD in the build sequence — ADR-0007)
- **Depended on by:** PRD-002, PRD-003, PRD-004, PRD-005 (all consume the workspace, `common`
  types, and/or the `routes` schema this PRD establishes)
- **Glossary:** [[Control plane]], [[Metering proxy]], [[Worker agent]], [[Registry]], [[Route key]]
- **ADRs:** ADR-0006 (MVP cuts), ADR-0007 (build-order PRD numbering; this PRD owns the
  `routes` migration)

## Context

Before any feature work, the MVP needs a buildable Cargo workspace, the shared types every
component speaks, and the single Postgres table the MVP ships (`routes`). This PRD carves that
"Phase 0" out as a standalone, dependency-free unit so the rest of the sequence (PRD-002 →
PRD-006) has a green build and an applied schema to stand on. It owns the `routes` migration
(ADR-0007); the Registry (PRD-003) consumes that schema rather than defining it.

## Goals

1. A green `cargo build` across the three-binary workspace + shared crate.
2. The `common` types the components exchange, in the **agreed registration shape**.
3. The `routes` table and a migration runner that applies it to a local Postgres, wired into CI.

## Non-goals

- No endpoints, no business logic, no NetBird, no proxying — those are PRD-002…006.
- No `principals` / `api_tokens` / `requests` tables — deferred with PRD-008 (ADR-0006).
- No production deployment concerns — that is PRD-006.

## Functional requirements

### Cargo workspace
- A workspace with four crates: `common`, `control-plane`, `metering-proxy` (the routing
  proxy — name retained for when metering returns, ADR-0006), and `agent`.
- The three binaries compile to empty/stub `main`s; `common` is a library. CI runs
  `cargo build` (and `cargo fmt`/`clippy` if already configured) on the workspace.

### Shared types (`common`)
- The registration payload and [[Route key]], in the **full-state-per-Host** shape decided in
  grilling (PRD-003/004): `{ host, backends: [{ name, type, model, mesh_ip, mesh_port }] }`,
  plus the heartbeat shape `{ host, backends: [{ name, healthy }] }`.
- `type` ∈ {`llamacpp`, `vllm`} for MVP. These supersede the scaffolding `common` types
  currently in the repo (per-Backend stub), which are rewritten to this shape here.
- Ledger-row and auth-header types are **not** added — they return with PRD-008 / consumer auth.

### `routes` schema + migration (owned here)
- A Postgres migration creating **`routes` only**: `contributor, host, name (backend name),
  backend_type, model, mesh_ip, mesh_port, healthy, last_seen_at, created_at`. PK
  `(contributor, host, name)`.
- **Reserved future-weighting columns** (nullable, unused in MVP): `model_size_b`, `gpu_class`,
  `vram_gb`.
- Pick one migration tool (`sqlx` migrations vs `refinery`) and wire the runner so the
  control-plane applies migrations at startup and CI applies them to a throwaway Postgres.

### Local dev
- Postgres via `docker-compose` for local development; the migration runner wired into CI
  against it.

## Acceptance criteria

- `cargo build` is green across all four crates.
- The `routes` migration applies cleanly to a fresh local Postgres and is idempotent on
  re-run; CI exercises it.
- `common` exposes the registration/heartbeat/route-key types in the agreed shape, and the old
  scaffolding types are gone.

## Open questions

- **Migration tool:** `sqlx` migrations vs `refinery` (carried over from old PRD-0005; pick one
  here since this PRD owns the first migration). PRD-008 inherits the choice.
