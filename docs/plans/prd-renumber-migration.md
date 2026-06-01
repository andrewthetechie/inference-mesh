# PRD renumber migration checklist

One-time mechanical follow-up to ADR-0007. Disposable — delete once executed. The *decisions*
live in [ADR-0007](../adr/0007-mvp-prd-renumber-to-build-order.md) and the rewritten
[`path-to-mvp.md`](./path-to-mvp.md); this file is just the do-list.

## Number remap

| Old (4-digit) | New (3-digit) | Topic | Action |
|---|---|---|---|
| — | **001** | Foundations | **new file** — carve Phase 0 out of old `0002` |
| `0003` | **002** | Contributor tokens | `git mv` + rewrite MVP-first; demote auth → *Post-MVP* section |
| `0002` | **003** | Registry & routing | `git mv` + rewrite; drop "owns the `routes` table" → "consumes 001's schema" |
| `0001` | **004** | Worker agent | `git mv` + rewrite MVP-first |
| `0004` | **005** | Ingress & proxy | `git mv` + rewrite MVP-first; demote metering → *Post-MVP* section |
| `0006` | **006** | Deployment | `git mv` + reformat to 3-digit; refresh refs |
| `0005` | **008** | Ledger/metrics/attribution | `git mv`; re-status **Deferred (post-MVP)**; otherwise content stands |
| `007` | `007` | netbird-embed spike | unchanged (completed gate) |

Reference token remap (apply everywhere): `PRD-0001→PRD-004`, `PRD-0002→PRD-003`,
`PRD-0003→PRD-002`, `PRD-0004→PRD-005`, `PRD-0005→PRD-008`, `PRD-0006→PRD-006`. Note `0001`↔`0002`
and `0002`↔`0003` **swap**, so do the remap with a temp placeholder pass (e.g. map to
`PRD-T00N` first, then to final) to avoid clobbering.

## Cross-references to remap (outside the PRD bodies)

- [ ] `docs/adr/0004-control-plane-brokers-netbird-setup-keys.md` — `PRD-0001` → `PRD-004`
- [ ] `docs/adr/0005-metering-proxy-writes-ledger-directly.md` — `PRD-0002` → `PRD-003`,
      `PRD-0006` → `PRD-006`
- [ ] `docs/adr/0006-flat-file-tokens-for-mvp.md` — `PRD-0003`→`002`, `PRD-0004`→`005`,
      `PRD-0005`→`008`, `PRD-0002`→`003`, `PRD-0001`→`004`, `PRD-0006`→`006` (line 74 list)
- [ ] `docs/prd/007-netbird-embed-spike.md` — the **Gates** line: `PRD-0001, PRD-0002,
      PRD-0004, PRD-0006` → `PRD-004, PRD-003, PRD-005, PRD-006`
- [ ] `spikes/netbird-embed/README.md:116` — `PRD-0001` → `PRD-004`
- [x] `docs/plans/path-to-mvp.md` — already rewritten to the new scheme
- [x] `CONTEXT.md` — no PRD refs; leave untouched

Sweep to confirm zero stragglers: `grep -rn "PRD-000[1-6]\|prd-000[1-6]" .` should return only
intentional historical mentions (none expected).

## Per-PRD rewrite notes

- **001 Foundations (new).** Owns: Cargo workspace (`common`, `control-plane`,
  `metering-proxy`, `agent`), `common` registration/route-key types (rewritten to
  `{ host, backends:[{name,type,model,mesh_ip,mesh_port}] }`), the **`routes` migration**
  (full column list + reserved weighting columns), CI migration runner, Postgres-via-compose.
  Exit: `cargo build` green + migration applies. Depends on: nothing.
- **002 (was 0003).** Promote the flat-file resolver to the top as the MVP body. Move
  Authentik/OIDC, `ri_live_` lifecycle, `/authz`, `im` CLI into a **Post-MVP: consumer auth**
  section. Re-status MVP-active. Depends on: 001.
- **003 (was 0002).** Replace the "This PRD owns the `routes` table for MVP" line with a
  *consumes the schema from PRD-001* note. Keep enroll/register/heartbeat/routes, reaper,
  health gating. Depends on: 002 (resolver) + 001 (schema).
- **004 (was 0001).** Renumber + confirm MVP-first (flat-file token, netbird connect, reverse
  proxy, heartbeat, resilience, cross-compile). Independent of 005. Depends on: 003.
- **005 (was 0004).** Promote routing-only proxy to the MVP body. Move metering (tee, parsers,
  transport facts) into a **Post-MVP: metering** section. Independent of 004. Depends on: 003.
- **006 (was 0006).** Renumber format; refresh internal PRD refs. Depends on: 004 + 005.
- **008 (was 0005).** Re-status **Deferred (post-MVP)**; content (principals/api_tokens/
  requests, Ledger writes, Prometheus/Grafana) stands as the post-MVP roadmap.

## Issue-tracker hygiene

- [ ] Confirm no open GitHub issues/branches reference the old `prd-000N` labels for 001–006
      (only `prd-0007`/`spike-netbird` should exist). If any do, relabel to the new number.
- [ ] When decomposing, label issues `prd-001`…`prd-006` (and `prd-008` for deferred work),
      matching the spike's `prd-0007` convention.

## Suggested order of operations

1. `git mv` the six files to their new names (preserves history).
2. Temp-placeholder remap pass, then final remap pass, across all files in the table above.
3. Rewrite each PRD body per the notes (MVP-first + Post-MVP sections).
4. Author `001-foundations.md`.
5. Run the straggler grep; commit.
6. Delete this checklist.
