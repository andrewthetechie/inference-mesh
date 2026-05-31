# PRD-0003 — Control Plane: Identity & API Tokens

- **Status:** Draft
- **Date:** 2026-05-31
- **Depends on:** PRD-0005 (Postgres schema), external: Authentik
- **Glossary:** [[Consumer]], [[Contributor]], [[API token]], [[Project]], [[Auth service]], [[Control plane]]
- **ADRs:** ADR-0003

## Context

Humans authenticate via Authentik (OIDC); headless Consumers use long-lived [[API token]]s
(`ri_live_…`). The [[Auth service]] inside the `control-plane` binary validates both and, at
the [[Ingress]] edge, returns the resolved identity as trusted headers via Traefik
forward-auth. Authentik handles human OIDC login only; **our** control plane owns the API
token lifecycle.

## Goals

1. One OIDC integration (Authentik) for humans and for the agent's device flow.
2. Auto-provision Contributors/Consumers on first login (no manual user admin).
3. Issue/rotate/revoke `ri_live_` tokens, each bound to one [[Project]] string.
4. A fast forward-auth endpoint that resolves identity for every request.

## Non-goals

- No project objects, project membership, or RBAC (Project is a free-form token-bound string).
- No web UI (CLI + API only for MVP).
- No quotas, billing, or tenant isolation.

## Functional requirements

### OIDC (Authentik)
- Support **device-code** flow (agent, CLI) and standard auth-code (future web). Config:
  issuer URL, client id/secret, username claim → Contributor handle (e.g. `aherrington`).

### Auto-provisioning
- On first successful auth, create a principal record keyed by OIDC subject, storing the
  username handle. The handle is the Contributor namespace and the default Consumer identity.

### API tokens
- `create(name, project)` → returns the plaintext `ri_live_<random>` **once**; persists only a
  hash + visible prefix + last4 + owning Consumer + Project + timestamps.
- `list` (metadata only, never the secret), `rotate` (new secret, same metadata + Project),
  `revoke` (disable immediately).
- Exactly one immutable [[Project]] per token, set at creation.

### Forward-auth endpoint (`GET /authz`, called by Traefik)
- Validates `Authorization`: either an OIDC bearer/session **or** an `ri_live_` token.
- On success: `200` + headers `X-IM-Consumer`, `X-IM-Project` (and `X-IM-Auth-Method`).
  On failure: `401`. Must be low-latency (hashed-token lookup with in-memory cache).
- Traefik must strip any client-supplied `X-IM-*` headers before this runs (anti-spoofing —
  see PRD-0004).

### CLI
- `im login` (device flow); `im token create|list|rotate|revoke`. Talks to the control-plane
  API authenticated via the OIDC session.

## Acceptance criteria

- First-time OIDC login creates a principal; subsequent logins reuse it.
- A created token authenticates inference requests; its `X-IM-Consumer`/`X-IM-Project` appear
  on the resulting Ledger row (PRD-0005). Revoking it causes immediate `401`.
- Rotating a token invalidates the old secret and preserves name + Project.
- Forward-auth rejects requests with no/invalid credentials with `401`.

## Open questions

- Token hashing scheme (argon2id vs SHA-256-with-pepper) and cache invalidation on revoke.
- Whether MVP supports OIDC **session cookies** for browser callers or bearer-only.
