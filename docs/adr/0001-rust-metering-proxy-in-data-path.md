# 1. Rust metering proxy in the data path

Date: 2026-05-30

## Status

Accepted

## Context

The project vision states two requirements that are in tension:

1. **Transparent pass-through.** The proxy must not transform, rewrite, normalize, or
   translate requests/responses. It must preserve streaming, SSE, WebSocket upgrades, and
   backend-specific formats. The vision explicitly says "avoid building a custom reverse
   proxy" and names Traefik or Envoy.
2. **Token accounting as a critical requirement.** Per request the system must record
   prompt/completion/total tokens and tokens/sec, "using backend-reported values where
   possible."

These fight each other. Token usage for inference backends lives *in the response body* —
for streaming chat completions, inside the SSE event stream (often only in a final `usage`
chunk, and only when the client opts in). A plain reverse proxy that does no body
inspection cannot produce token metrics; it can only report transport-level facts (bytes,
latency, status, streamed-or-not). Extracting tokens requires a component in the data path
that reads the response stream.

## Decision

Split the data plane into two layers:

- **Ingress (Traefik)** terminates TLS, routes by URL, and enforces authentication
  (OIDC / API token) at the edge. It does no body inspection.
- A dedicated **metering proxy**, written in Rust (Axum/hyper), sits between ingress and
  the overlay network. It:
  - resolves the `(contributor, host, backend)` route key to an overlay `host:port` via
    the registry,
  - forwards bytes **unmodified** in both directions,
  - *observes* the response stream (tees it) to extract backend-reported `usage` and to
    count bytes/timing,
  - emits one per-request metric record attributed to the authenticated Consumer and the
    target Backend.

"Transparent" is preserved in the sense that nothing is ever rewritten — we only read.
When a backend does not report usage, token fields are recorded as **null/unknown** for
MVP; tokenizer-based estimation is a deliberate fast-follow, not MVP scope.

## Consequences

- We build a custom Rust proxy, contradicting the vision's "avoid a custom reverse proxy."
  We accept this because Traefik cannot parse SSE token usage, and an Envoy WASM/ext_proc
  filter would be more effort than an Axum service the team already intends to write in
  Rust. Routing + metering + attribution naturally co-locate in one service.
- Token metrics are best-effort and may be absent (null) for backends/requests that don't
  emit usage. Transport metrics are always available.
- The metering proxy is on the hot path: streaming correctness, backpressure, and
  buffering behavior are now our responsibility, not Traefik's. This is the main risk and
  must be covered by streaming/SSE/WebSocket pass-through tests.
- The metering proxy becomes the single home for route resolution against the registry,
  simplifying ingress (no Traefik dynamic-config-per-route dance).
