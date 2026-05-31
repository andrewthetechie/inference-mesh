# PRD-0004 — Ingress & Metering Proxy

- **Status:** Draft
- **Date:** 2026-05-31
- **Depends on:** PRD-0002 (route resolution), PRD-0003 (forward-auth), PRD-0005 (Ledger schema)
- **Glossary:** [[Ingress]], [[Metering proxy]], [[Route key]], [[Backend type]], [[Model]], [[Ledger]], [[Consumer]], [[Project]]
- **ADRs:** ADR-0001 (metering proxy in data path), ADR-0003

## Context

The data plane is Traefik ([[Ingress]]) in front of a Rust [[Metering proxy]]. Traefik does
TLS, edge auth, and routing; the proxy resolves routes, forwards bytes unmodified, observes
responses to extract token usage, and writes the [[Ledger]]. "Transparent" applies to
request/response **bodies**; path prefix-stripping is routing, not transformation (ADR-0001).

## Goals

1. Stable single-domain HTTPS endpoints with valid TLS.
2. Authenticated, attributed pass-through that preserves streaming/SSE/WebSocket exactly.
3. Per-request token accounting where the Backend reports it; graceful transport-only
   degradation otherwise.

## Non-goals

- No request-body parsing, payload transformation, response rewriting, or normalization.
- No OpenAI compatibility layer. No redirect/`Location` rewriting in MVP (documented limit).
- No load balancing or model selection.

## Functional requirements

### Traefik (Ingress)
- One public hostname (e.g. `remoteinf.company.tld`), single Let's Encrypt cert, path-based
  routing. One router → forward-auth middleware (`GET /authz`, PRD-0003) → metering-proxy.
- **Strip any client-supplied `X-IM-*` headers** before forward-auth; pass the trusted
  `X-IM-Consumer`/`X-IM-Project` from forward-auth downstream.
- No response buffering — preserve streaming, SSE, and WebSocket upgrades.

### Metering proxy (Rust, axum/hyper; a NetBird node via `netbird-embed`)
- Read trusted `X-IM-Consumer` / `X-IM-Project` from headers.
- Parse path → `(contributor, host, backend)` ([[Route key]]) + remainder.
- Resolve via in-memory route table (polled from `GET /routes` every 2–5s; cache-miss →
  on-demand single-key lookup). Not servable / absent → **503**.
- **Strip** the `/{contributor}/{host}/{backend}` prefix so the Backend receives its API at
  root (`/v1/chat/completions`).
- Dial the Backend's mesh address (`start_proxy`/`dial`) and forward bidirectionally,
  preserving chunked/SSE/WebSocket. **Never modify bodies.**
- **Observe** the response (tee): per-[[Backend type]] read-only parser (`llamacpp`, `vllm`)
  extracts `usage` (prompt/completion/total) and computes tokens/sec from timing. Tokens are
  **null** when absent or unrecognized.
- Always record transport facts: bytes in/out, status, latency, streamed flag, start/end ts.
- Write one [[Ledger]] row (async/batched, off the hot path) with full attribution:
  `consumer, project, contributor, host, backend, backend_type, model (from route), tokens,
  latency, success, streamed, timestamp`.
- Expose Prometheus metrics (PRD-0005).

## Acceptance criteria

- A streaming chat completion through the proxy is byte-identical to hitting the Backend
  directly, with SSE chunks delivered incrementally (no buffering).
- A WebSocket upgrade succeeds end-to-end.
- For a llama.cpp/vLLM response carrying `usage`, the Ledger row has non-null token counts;
  for an unrecognized response, token fields are null but transport metrics and `model` are
  present.
- A request to a non-servable route returns 503 promptly.
- Spoofed `X-IM-Consumer` from a client is stripped and replaced by the forward-auth value.

## Open questions

- Tee/buffer bounds and backpressure strategy to avoid unbounded memory on large streams.
- WebSocket accounting: transport-only (tokens N/A) — confirm during build.
- Proxy → control-plane `/routes` auth (shared with PRD-0002 open question).
