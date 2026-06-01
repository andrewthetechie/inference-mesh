# PRD-005 — Ingress & Routing Proxy

- **Status:** MVP scope reduced to a routing-only proxy (ADR-0006). The *metering* half —
  response observation, token parsers, Ledger writes, Prometheus — is the post-MVP target;
  see "Post-MVP" below.
- **Date:** 2026-05-31
- **Depends on:** PRD-003 (route resolution); PRD-001 (workspace + `common` crate)
- **Glossary:** [[Ingress]], [[Metering proxy]], [[Route key]], [[Backend type]], [[Model]], [[Ledger]], [[Consumer]], [[Project]]
- **ADRs:** ADR-0001 (proxy in data path), ADR-0003, ADR-0006

## Context

The data plane is Traefik ([[Ingress]]) in front of a Rust proxy. For MVP (ADR-0006), Traefik
does TLS + path routing only — **no edge auth** — and the Rust proxy resolves routes and
forwards bytes unmodified across the mesh. The response-observing **metering** behavior that
gives this component its name (token extraction, Ledger writes) is deferred; the crate stays
`metering-proxy` so the name survives the metering's return. "Transparent" applies to
request/response **bodies**; path prefix-stripping is routing, not transformation (ADR-0001).

## MVP goals

1. Stable single-domain HTTPS endpoints with valid TLS.
2. **Unauthenticated** pass-through that preserves streaming/SSE/WebSocket exactly.
3. Resolve `(contributor, host, backend)` to a mesh address and forward; 503 when not servable.

## MVP non-goals

- No edge auth, forward-auth, or `X-IM-*` headers (deferred — ADR-0006).
- No response observation, token parsing, or Ledger writes (deferred — ADR-0006).
- No request-body parsing, payload transformation, response rewriting, or normalization.
- No OpenAI compatibility layer. No redirect/`Location` rewriting in MVP (documented limit).
- No load balancing or model selection.

## MVP functional requirements

### Traefik (Ingress)
- One public hostname (e.g. `remoteinf.company.tld`), single Let's Encrypt cert, path-based
  routing. One router → metering-proxy (no forward-auth middleware for MVP).
- No response buffering — preserve streaming, SSE, and WebSocket upgrades.
- **Keep the endpoint private/network-restricted** — it is unauthenticated for MVP.

### Routing proxy (Rust, axum/hyper; a NetBird node via `netbird-embed`)
- Parse path → `(contributor, host, backend)` ([[Route key]]) + remainder.
- Resolve via in-memory route table (polled from `GET /routes` every 2–5s; cache-miss →
  on-demand single-key lookup). Not servable / absent → **503**.
- **Strip** the `/{contributor}/{host}/{backend}` prefix so the Backend receives its API at
  root (`/v1/chat/completions`).
- Dial the Backend's mesh address (`start_proxy`/`dial`) and forward bidirectionally,
  preserving chunked/SSE/WebSocket. **Never modify bodies.**

## MVP acceptance criteria

- A streaming chat completion through the proxy is byte-identical to hitting the Backend
  directly, with SSE chunks delivered incrementally (no buffering).
- A WebSocket upgrade succeeds end-to-end.
- A request to a non-servable route returns 503 promptly.
- A request to a servable route reaches the Contributor's loopback Backend over the mesh and
  returns its response unchanged.

---

## Post-MVP — metering & edge auth (ADR-0006)

Restored after the mesh is proven, in two waves:

### Edge auth (returns with PRD-002 *Post-MVP*)
- Traefik forward-auth (`GET /authz`) → metering-proxy. **Strip client-supplied `X-IM-*`**
  before forward-auth; pass trusted `X-IM-Consumer` / `X-IM-Project` downstream. The proxy
  reads those trusted headers.

### Metering (returns with PRD-008)
- **Observe** the response (tee): per-[[Backend type]] read-only parser (`llamacpp`, `vllm`)
  extracts `usage` (prompt/completion/total) and computes tokens/sec from timing. Tokens are
  **null** when absent or unrecognized.
- Always record transport facts: bytes in/out, status, latency, streamed flag, start/end ts.
- Write one [[Ledger]] row (async/batched, off the hot path) with full attribution:
  `consumer, project, contributor, host, backend, backend_type, model (from route), tokens,
  latency, success, streamed, timestamp`.
- Expose Prometheus metrics (PRD-008).

## Open questions

- Tee/buffer bounds and backpressure strategy to avoid unbounded memory on large streams
  (returns with metering).
- WebSocket accounting: transport-only (tokens N/A) — confirm during build.
- Proxy → control-plane `/routes` auth (shared with PRD-003 open question) — for MVP, reached
  over the **internal compose network**, unauthenticated, with the control-plane API port
  unpublished. Service-token/mTLS is the post-MVP target.
