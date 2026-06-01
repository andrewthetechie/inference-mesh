# 6. Flat-file Contributor tokens for MVP; Authentik and metering deferred

Date: 2026-05-31

## Status

Accepted

## Context

The drafted MVP (PRD-002) puts Authentik (OIDC) on the critical path for *both* human
Consumers and the Worker agent's Contributor identity, and PRD-005/PRD-008 put a
response-observing **metering proxy** plus a Postgres **Ledger** in the data path. That is
the right *target* architecture, but it front-loads a lot of integration — self-hosting
Authentik, an OIDC device-code flow in the agent, a token-lifecycle API, forward-auth
wiring, response token parsers, and ledger writes — before we have ever proven the core
thesis: **that a request can route through the central edge, across the NetBird mesh, to a
Contributor's loopback Backend, and back.**

We want to de-risk the mesh + routing first with minimal investment, then layer real auth
and reporting back on.

## Decision

For the MVP only, make the following cuts. None reverse the target architecture in
[[CONTEXT.md]]; they defer it.

1. **Cut Authentik / OIDC.** Replace it with a **flat-file token store** (TOML/JSON) read by
   the control plane, mapping an opaque bearer token → a Contributor handle. Editing the file
   is the entire "token lifecycle" for MVP. Tokens may be compared in plaintext at first;
   hashing is a fast-follow.

2. **The agent authenticates with a flat-file token, not OIDC.** The agent carries the token
   in its config; the control plane resolves token → Contributor handle and scopes
   `/enroll`, `/registrations`, and `/heartbeat` to that handle. **The handle is still
   server-derived from the credential, never taken from the request body** — the trust model
   of PRD-003 is preserved; only the credential type changes. This supersedes steps 1–2 of
   ADR-0004 (OIDC device-code login) **for MVP**; the brokered-setup-key mechanism (steps 3–4)
   is unchanged.

3. **Defer consumer-side request auth.** Inference requests route through the edge **without
   authentication** in the MVP. No Traefik forward-auth, no `GET /authz`, no `X-IM-*` headers.
   We are proving routing, not access control. The mesh is a trusted collective and the
   endpoint can be kept private (or network-restricted) until real Consumer auth lands.

4. **Keep the routing proxy; defer the *metering*.** The Rust proxy stays in the data path as
   a plain route→mesh **byte-forwarder** (path parse, prefix strip, route resolution, mesh
   dial, bidirectional streaming, 503 on not-servable). It does **not** observe responses,
   run `llamacpp`/`vllm` token parsers, or write a Ledger. This defers the metering half of
   ADR-0001 for MVP while keeping its routing half intact. It also defers the durable ledger
   write path of **ADR-0005** entirely (there is no Ledger to write in MVP).

5. **Defer the Ledger, Prometheus, and Grafana** (PRD-008, ADR-0005). The only Postgres table
   the MVP needs is `routes` (owned by Foundations, PRD-001; consumed by the Registry, PRD-003).
   `principals`, `api_tokens`, and
   `requests` are post-MVP.

6. **Trim the deployment** (PRD-006). The MVP compose stack drops **Authentik**,
   **Prometheus**, and **Grafana**. It keeps Traefik (TLS + path routing only), control-plane,
   routing-proxy, Postgres, and self-hosted NetBird (management/signal + relay/TURN).

## Consequences

- The MVP proves the hard, novel part (embedded-NetBird mesh + edge routing across
  residential NAT) without the auth/metering integration tax. Phases collapse: identity
  shrinks to a flat file, the data path loses a layer, Phase 4 (metrics) drops out of MVP.
- The public endpoint is **unauthenticated** during MVP. This is acceptable only because the
  deployment is private/restricted; it must not ship to an exposed host. Restoring Consumer
  auth (Authentik OIDC + `ri_live_` tokens + forward-auth) is the first post-MVP workstream.
- No usage is recorded during MVP — there is no attribution data for requests served in this
  window. Attribution (the project's headline requirement) returns with PRD-008.
- The flat-file token is a genuinely different, weaker concept than the target [[API token]]
  (no per-Consumer attribution, no Project binding, no rotation API). It exists only to scope
  Contributor registrations. We keep the `ri_`-style prefix so the format is forward-compatible.
- PRD-002 and PRD-008 are re-statused; PRD-003/004/005/006 are revised to the MVP shape, and
  PRD-001 (Foundations) is added (ADR-0007 renumbered all of these to build order).
  The target definitions in CONTEXT.md stay; MVP deferrals are noted there by pointer to this
  ADR. When auth/metering return, this ADR is superseded, not the PRDs' target sections.
