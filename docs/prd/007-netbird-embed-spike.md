# PRD-007 — `netbird-embed` Spike (hard gate)

- **Status:** **GO** (2026-06-01) — all gate criteria passed; recorded in ADR-0002.
- **Date:** 2026-05-31
- **Depends on:** None (this is the gate that precedes Phases 1–4)
- **Gates:** PRD-001, PRD-002, PRD-003, PRD-004, PRD-005, PRD-006 (none are decomposed into committed work until this passes)
- **Glossary:** [[Worker agent]], [[Metering proxy]], [[Host]], [[Backend]]
- **ADRs:** ADR-0002 (single-binary agent owns NetBird), ADR-0004 (+2026-05-31 persistent-peer amendment)

## Context

`netbird-embed` (v0.3.1, single-maintainer, ~100 downloads, no docs) carries the entire mesh
thesis: ADR-0002 bets the Worker agent and the central data path on embedding a full NetBird
node in-process via Go C-shared FFI. If that crate cannot deliver an **unprivileged**,
byte-faithful overlay round-trip on our target platforms — and persist peer identity across a
restart — then ADR-0002 is wrong and the architecture changes.

This PRD scopes **Phase S** from [`docs/plans/path-to-mvp.md`](../plans/path-to-mvp.md): a
**throwaway** prototype that proves the load-bearing dependency before any Phase 1–4 work is
committed. It is the developer-loop reference for the spike issues; it is **not** part of the
shipped system and the spike code is deleted once results are recorded in ADR-0002.

> **Disposition.** All spike code lives in a standalone `spikes/netbird-embed/` project
> (its own `Cargo.toml`, **not** a workspace member). The terminal issue records the GO/NO-GO
> in ADR-0002 and **deletes** `spikes/netbird-embed/`. The ADR note is the surviving record.

## Goals

1. Prove `netbird-embed` v0.3.1 can be obtained and linked into a Rust binary at all.
2. Prove a **byte-identical** SSE round-trip through a self-hosted NetBird mesh:
   node A `start_reverse_proxy` over a loopback SSE server → node B `start_proxy`/`dial`.
3. Prove that round-trip works **unprivileged** (userspace/netstack model — no TUN/root) on
   **both** Linux-x86_64 and macOS-arm64.
4. Prove `netbird-embed` **persists peer identity across restart** (rejoin as the same
   persistent peer with stored credentials, no new setup key) — the ADR-0004-amendment
   sleep/wake story depends on it.
5. Confirm the ~50MB embedded `.so` **cross-compiles/links** for the four target platforms.
6. Produce a durable GO/NO-GO recorded in ADR-0002.

## Non-goals

- No production-quality code, tests beyond what proves the gate, or workspace integration.
- No control-plane brokering of setup keys (ADR-0004 flow) — keys are minted by hand.
- No metering, auth, routing logic, or Registry — those are Phases 1–4.
- No hardening of the self-hosted NetBird stack — it is the disposable version of what
  PRD-006 later hardens.

## Functional requirements

### Spike project
- Standalone `spikes/netbird-embed/` Cargo project, detached from the root workspace via an
  empty `[workspace]` table. `README.md` carries a **Results** table (`Check | Platform |
  Result | Notes`) that every validation issue fills in.

### Dependency & linking
- Resolve how `netbird-embed` v0.3.1 is consumed (crates.io vs git tag/rev) and link it on
  macOS-arm64. The crate embeds a Go C-shared library and is expected to require a Go
  toolchain to build (PRD-006 notes **Go ≥ 1.25**); document the exact prerequisites.

### Self-hosted NetBird
- Throwaway compose stack (management/signal, relay/TURN — coturn, dashboard, bundled IdP)
  under `spikes/netbird-embed/compose/`. A documented runbook brings it up and mints a
  **single-use, persistent** setup key. Embedded nodes target this self-hosted management
  URL, never `api.netbird.io`.

### Data path
- A deterministic loopback SSE server (exactly 100 `data: msg-<i>` events + `data: [DONE]`)
  so "byte-identical" is an exact comparison against a committed fixture.
- Node A exposes it on the mesh via `start_reverse_proxy(mesh_port, "127.0.0.1:N")`.
- Node B reaches node A via `start_proxy`/`dial`, captures the full stream, and diffs it
  against the fixture with a precise first-difference report.

### Cross-platform validation
- Runtime round-trip executed on macOS-arm64 (local dev box) and Linux-x86_64
  (remote host `ubuntu@10.10.0.218` / `ai-dev-2`; Docker present, Rust toolchain installed
  per run). The other two targets (`aarch64-unknown-linux-gnu`, `x86_64-apple-darwin`)
  need only a successful build/link, recorded in a 4-row matrix.

### Privilege model
- Every runtime step runs as a normal user with **no TUN device, no root, no
  `cap_net_admin`**; the round-trip orchestration script refuses to run as root.

### Identity persistence
- Stop a node, restart it **without** a fresh setup key, and confirm it rejoins as the
  **same** persistent peer with the **same** mesh IP. Document the on-disk persistence path
  (informs PRD-004's `0600` identity-file decision).

## Success criteria (gate)

The gate **passes** only when **all** hold and are recorded in ADR-0002:

- [x] `netbird-embed` v0.3.1 links into a Rust binary on macOS-arm64.
- [x] Byte-identical SSE round-trip through the self-hosted mesh on **macOS-arm64**, unprivileged.
- [x] Byte-identical SSE round-trip through the self-hosted mesh on **Linux-x86_64**, unprivileged.
- [x] A stopped node rejoins as the same persistent peer (same mesh IP, no new key) after restart.
- [x] The `.so` builds/links for all four targets (or any gap is documented with its reason).

**Exit:** ~~the round-trip works on both platforms unprivileged →~~ **GO** (Phases 1–4 may be
decomposed). ~~Otherwise → **NO-GO**, and ADR-0002 is revisited.~~

**Result (2026-06-01):** GO. All five criteria passed. Cross-compile matrix: 2/4 native builds pass; cross-compilation from macOS to Linux fails due to openssl-sys sysroot (host toolchain limitation, not target viability — documented in ADR-0002).

## Decomposition

Tracked as 14 `ready-for-agent` GitHub issues labelled `prd-007` + `spike-netbird`, in a
blocked-by chain: scaffold → link → (compose → runbook → smoke) + (SSE server) + (diff util)
→ node A / node B → macOS round-trip → {Linux round-trip, identity persistence} +
cross-compile matrix → record GO/NO-GO in ADR-0002 and tear down.
