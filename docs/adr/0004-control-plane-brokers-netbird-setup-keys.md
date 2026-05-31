# 4. Control plane brokers NetBird setup keys

Date: 2026-05-30

## Status

Accepted

## Context

The Worker agent embeds NetBird via `netbird-embed` (ADR-0002) and needs a **setup key** to
join the (self-hosted) mesh. How the agent obtains that key determines whether onboarding
is genuinely "run the binary and log in" or "run the binary after someone hands you a key."

NetBird's management API supports programmatic setup-key lifecycle:
`POST /api/setup-keys` (with `type`, `expires_in`, `auto_groups`, `usage_limit`,
`ephemeral`), plus GET/PUT/DELETE. The same API shape applies to our self-hosted
deployment. The API is authenticated with a NetBird management token (PAT / service user).

## Decision

The **Control plane brokers setup keys**. Enrollment flow:

1. Contributor runs the `agent`; it performs OIDC device-code login against Authentik.
2. The Control plane verifies the authenticated Contributor identity.
3. The Control plane calls the NetBird management API (`POST /api/setup-keys`) to mint a
   **one-time, ephemeral, short-expiry** setup key (`usage_limit: 1`, `ephemeral: true`,
   small `expires_in`), optionally tagging the peer to the Contributor via `auto_groups`.
4. The Control plane returns the key to the agent, which joins the mesh in-process.

The Control plane holds the NetBird management token; agents never see it. NetBird is
self-hosted, so the management API base URL is our own deployment, not `api.netbird.io`.

## Consequences

- Onboarding is purely *auth → connect → proxy* with no manual key handling — the payoff
  that justified embedding NetBird (ADR-0002).
- The mesh peer is tied to the authenticated Contributor at enrollment time (via group
  tagging), aligning overlay identity with mesh identity.
- The Control plane now integrates with the NetBird management API and custodies a
  high-privilege management token — a sensitive secret that must be protected and is a
  meaningful blast-radius if leaked.
- Ephemeral, single-use, short-expiry keys limit the damage if a minted key leaks in
  transit, and keep stale peers from accumulating.
- The Control plane gains a hard runtime dependency on NetBird management API
  availability during enrollment (not during steady-state serving).
