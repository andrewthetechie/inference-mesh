# 7. Renumber PRDs to a 3-digit, build-order MVP series

Date: 2026-06-01

## Status

Accepted

## Context

With the `netbird-embed` spike passed (ADR-0002, PRD-0007), Phases 1–4 of
[`path-to-mvp.md`](../plans/path-to-mvp.md) can be decomposed into committed work. Two
problems block a clean hand-off to the decomposition system:

1. **Numbering format drift.** The original PRDs are 4-digit (`0001`–`0006`); the spike PRD
   adopted the working system's required **3-digit** form (`007`, branch `prd-007`, issues
   labelled `prd-0007`). The two conventions coexist.

2. **Number ≠ build order.** The 4-digit numbers encode *topic identity* (`0001` has always
   meant "worker agent"), not the order work is done. The dependency spine builds
   Foundations → tokens → registry → agent/proxy → deployment, so the lowest existing number
   (`0001` worker agent) is built *fourth*, and the thing built *first* (workspace + `routes`
   schema) has **no PRD at all**. "Work the PRDs in sequence" was therefore not expressible by
   number.

A further mismatch: the original PRDs describe the *target* system (OIDC, metering, Ledger)
with MVP cuts layered on via ADR-0006 callouts. The MVP needs PRDs that read MVP-first.

## Decision

Collapse to a single **3-digit** series and **renumber so ascending number == build order**.
Each MVP PRD is rewritten MVP-first, with deferred target content demoted to a *Post-MVP*
section in the same file. The number↔topic remap:

| New | Was | PRD | Status |
|-----|-----|-----|--------|
| **001** | — (new) | Foundations — Cargo workspace, `common` types, `routes` migration, CI migration runner, Postgres-via-compose | MVP |
| **002** | 0003 | Contributor tokens (flat-file resolver) **+ Post-MVP: consumer auth/OIDC** | MVP |
| **003** | 0002 | Registry & routing (enroll/register/heartbeat/routes; *consumes* 001's schema) | MVP |
| **004** | 0001 | Worker agent | MVP |
| **005** | 0004 | Ingress & routing proxy **+ Post-MVP: metering** | MVP |
| **006** | 0006 | Deployment | MVP |
| **007** | 007 | `netbird-embed` spike | Done (gate) |
| **008** | 0005 | Ledger / metrics / attribution | Deferred (post-MVP) |

Supporting decisions:

- **Foundations (001) is a new PRD** carving Phase 0 out of the old PRD-0002. It **owns the
  `routes` migration**, the workspace, `common` types, and the CI migration runner. Registry
  (003) is rewritten to *consume* that schema rather than own it — superseding PRD-0002's
  "This PRD owns the `routes` table" line. Post-MVP schema (`principals`, `api_tokens`,
  `requests`) lands with its own PRD, not retro-fitted into 001.

- **Post-MVP auth and metering are not separately numbered.** They ride as *Post-MVP* sections
  inside 002 and 005 respectively. Only the Ledger workstream — which has **no** MVP slice to
  sit above — becomes a standalone deferred PRD (008).

- **The spike keeps 007**, out of build-order. It is a completed gate, not part of the forward
  sequence, so the number anomaly is harmless and not worth re-cutting its merged issues.

## Considered alternatives

- **Keep topic↔number, track sequence only in the plan.** Rejected: re-introduces the exact
  number/order mismatch the renumber exists to remove, and leaves Foundations without a slot.
- **Reuse 0001–0006 as-is, decompose in place.** Rejected: phase→PRD stays many-to-many,
  Phase 0 has no owner, and PRDs still read target-first.
- **Pull all three deferred epics (auth, metering, Ledger) into their own 008–010 PRDs now.**
  Rejected for MVP: premature; auth/metering have a natural MVP host to hang a Post-MVP
  section on, so only the host-less Ledger gets a standalone number.

## Consequences

- "Work the backlog in ascending PRD order" is now literally the build order (001→006).
- ~91 `PRD-000N` cross-references (in ADR-0004/0005/0006, `path-to-mvp.md`, the spike README,
  and the PRDs' own bodies) must be remapped per the table above. All mechanical markdown
  edits — tracked in [`prd-renumber-migration.md`](../plans/prd-renumber-migration.md).
- The 6 PRD file rewrites and the cross-ref remap are a **follow-up** to this decision; this
  ADR + the rewritten plan + the migration checklist are the artifacts of record now.
- `CONTEXT.md` is untouched — it carries no PRD numbers and defines domain language, not
  process. The target glossary definitions stand; ADR-0006 still governs the MVP cuts.
- When auth/metering/Ledger return, they graduate from sections/008 into committed work;
  this ADR is not superseded by that — it only governs the numbering.
