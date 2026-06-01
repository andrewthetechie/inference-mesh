# PRD-002 — Control Plane: Identity & Tokens

- **Status:** MVP scope reduced to flat-file Contributor tokens (ADR-0006). OIDC / consumer
  auth / `ri_live_` token lifecycle is the post-MVP target — see "Post-MVP" below.
- **Date:** 2026-05-31
- **Depends on:** PRD-001 (workspace + `common` crate). **Depended on by:** PRD-003 (the
  Registry consumes the resolved handle to scope registrations). The MVP resolver is otherwise
  **standalone**. Build order: resolver (this PRD) before the Registry endpoints (PRD-003).
- **Glossary:** [[Contributor]], [[Consumer]], [[API token]], [[Project]], [[Auth service]], [[Control plane]]
- **ADRs:** ADR-0006 (flat-file tokens for MVP), ADR-0003

## Context

The *target* is: humans authenticate via Authentik (OIDC); headless Consumers use long-lived
[[API token]]s (`ri_live_…`); an [[Auth service]] resolves identity at the edge via
forward-auth. For the **MVP**, ADR-0006 cuts all of that in favor of a **flat-file token
store** whose only job is to give the Worker agent a Contributor identity so the Registry can
scope registrations. Consumer-side request auth is deferred — inference requests route
**unauthenticated** in MVP.

## MVP goals

1. Map an opaque bearer token → a [[Contributor]] handle from a flat file, with minimal
   investment.
2. Authenticate the agent-facing control-plane endpoints (`/enroll`, `/registrations`,
   `/heartbeat`) with that token so the [[Registry]] can derive the handle **server-side**.

## MVP non-goals

- No OIDC / Authentik, no human login, no auto-provisioning.
- No consumer-side request auth, no `GET /authz`, no Traefik forward-auth, no `X-IM-*` headers.
- No token-lifecycle API, no Project binding, no `im` CLI, no hashing-at-rest required.

## MVP functional requirements

### Flat-file token store
- A **TOML** file (repo already uses `toml` + `config`), path from config: a `[tokens]` table
  of `"ri_xxxx" = "aherrington"`. Loaded at startup. We keep an `ri_`-style prefix so the
  format is forward-compatible with the target [[API token]].
- **Many tokens → one handle** is allowed (rotate by adding a line, removing the old);
  **one token → exactly one handle**.
- Plaintext to start; treat the file as a secret (mounted, `0600`, out of VCS). Hashing is a
  documented fast-follow.

### Resolver
- `resolve_contributor(bearer) → handle | 401`, used by the agent-facing endpoints in
  PRD-003. On an unknown/removed token → `401`.
- Implemented as a small in-memory `Vec` with a **linear scan using constant-time equality**
  (`constant_time_eq`/`subtle` — accepted new dep), **not a `HashMap`**: the table is tiny
  (tens of entries), so O(n) is free and it avoids leaking token existence via timing. This
  resolves PRD's "cheap lookup" vs "constant-time compare" tension ("cheap" = tiny table).
- **Reload: restart-only for MVP**; log the loaded token count at startup. `SIGHUP` reload is
  a documented fast-follow.

## MVP acceptance criteria

- A token present in the file resolves to its handle; `/registrations` made with it are scoped
  to that handle and reject any Host claimed under a different Contributor.
- A token absent from (or removed from) the file is rejected with `401`.

---

## Post-MVP — consumer auth & identity (returns first — ADR-0006)

The original PRD scope, restored after the mesh is proven:

### OIDC (Authentik)
- Device-code (agent, CLI) + auth-code (web). Config: issuer URL, client id/secret, username
  claim → Contributor handle.

### Auto-provisioning
- On first successful auth, create a `principal` keyed by OIDC subject, storing the handle.

### API tokens (`ri_live_…`)
- `create(name, project)` → plaintext once; persist hash + prefix + last4 + owning Consumer +
  Project + timestamps. `list` (metadata only), `rotate`, `revoke`. Exactly one immutable
  [[Project]] per token.

### Forward-auth endpoint (`GET /authz`, called by Traefik)
- Validates an OIDC bearer/session **or** an `ri_live_` token. `200` + `X-IM-Consumer`,
  `X-IM-Project`, `X-IM-Auth-Method`; `401` on failure. Low-latency hashed-token lookup with
  in-memory cache. Traefik strips client-supplied `X-IM-*` before this runs (PRD-005).

### CLI
- `im login` (device flow); `im token create|list|rotate|revoke`.

## Open questions

- ~~Flat-file token: format details, reload~~ — **resolved**: TOML `[tokens]`, linear
  constant-time scan, restart-only reload (SIGHUP fast-follow). **When to introduce hashing**
  remains the one open item (fast-follow, post-MVP-of-MVP).
- (Target) token hashing scheme (argon2id vs SHA-256-with-pepper) and cache invalidation on
  revoke; whether to support OIDC session cookies or bearer-only.
