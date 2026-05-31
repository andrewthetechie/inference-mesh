# 2. Single-binary Worker agent owns NetBird, auth, and forwarding

Date: 2026-05-30

## Status

Accepted

## Context

The Worker agent runs on Contributor-owned hardware (consumer GPUs, workstations, Mac
Studios). Onboarding friction directly limits how many Contributors join the mesh. Two
models were considered:

- **Out-of-band NetBird** — an operator provisions the NetBird client on the host
  separately; the agent only reads its overlay IP and reports it. Simpler agent, but the
  Contributor must install and authenticate two things and keep them in sync.
- **Agent owns everything** — one binary the Contributor runs that authenticates them,
  joins the overlay, and bridges traffic to local backends.

A second question is how the central data path reaches a Backend at all: inference servers
typically bind `localhost` only, while the overlay can only reach the host's overlay IP.

NetBird's client is written in Go, so a Rust agent cannot call it in-process directly —
*except* via the `netbird-embed` crate (v0.3), which embeds a full NetBird node into a
Rust binary through Go C-shared FFI. It exposes `start()/status()/peers()`,
`start_reverse_proxy(mesh_port, "127.0.0.1:8080")` (expose a loopback service on the mesh),
and `start_proxy(target)` / `dial()` (reach a mesh peer). This makes a true single binary
feasible without re-implementing WireGuard or NetBird's control protocol.

## Decision

The Worker agent is a **single Rust binary** that performs three jobs in one run, with
NetBird embedded in-process via the `netbird-embed` crate (no sidecar):

1. **auth** — the Contributor authenticates through the agent via OIDC device-code flow
   against the identity provider, establishing the identity registrations are made under.
2. **connect** — the agent joins the overlay mesh in-process (`Client::new` with a setup
   key + `start()`); the host's mesh IP comes from `status()`.
3. **proxy** — for each local Backend the agent calls `start_reverse_proxy(mesh_port,
   "127.0.0.1:<backend_port>")`, exposing the loopback Backend on the mesh. Backends never
   bind anything but `localhost`. This forwarder does **not** meter requests.

The agent registers each Backend's `(mesh_ip, mesh_port)` with the Registry. The central
data path (Ingress host / Metering proxy) is **also a NetBird node** and reaches a Backend
by `start_proxy`/`dial` to that mesh address.

## Consequences

- Onboarding is genuinely one binary and one auth flow — no separately installed VPN
  client. This is the primary motivation, now cheaply achievable.
- The binary carries the embedded Go runtime + NetBird + WireGuard (~50MB `.so`). Only one
  Go library may be loaded per process (FFI constraint) — the agent must be the sole Go
  consumer in its process. Acceptable for a dedicated agent.
- Because the agent terminates the mesh connection and reverse-proxies to loopback,
  backends stay loopback-only with no public exposure — consistent with the security model.
- Per-request token accounting stays central in the Metering proxy (ADR-0001); the agent
  forwards bytes and reports only infrastructure/health metrics. Agent-side request
  monitoring is explicitly deferred.
- The central side depends on the same crate/mesh primitives, coupling both ends to
  `netbird-embed`'s API and its userspace proxy model.
