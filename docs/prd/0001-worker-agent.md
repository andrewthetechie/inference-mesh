# PRD-0001 — Worker Agent

- **Status:** Draft
- **Date:** 2026-05-31
- **Depends on:** PRD-0002 (Registry & Routing APIs), PRD-0003 (OIDC device flow)
- **Glossary:** [[Worker agent]], [[Contributor]], [[Host]], [[Backend]], [[Backend type]], [[Model]], [[Health]]
- **ADRs:** ADR-0002 (single-binary agent owns NetBird), ADR-0004 (brokered setup keys)

## Context

The Worker agent is the single binary a Contributor runs on a Host to make local inference
Backends available on the mesh. It does three jobs in one process: **auth**, **connect**,
**proxy** (ADR-0002), with NetBird embedded in-process via `netbird-embed`. It must tolerate
sleeping laptops, residential NAT/dynamic IPs, and network interruptions.

## Goals

1. One binary, one auth, no separately-installed VPN client.
2. Expose loopback-bound Backends on the mesh without those Backends binding anything public.
3. Keep the Registry's view of this Host accurate via heartbeats and per-Backend health.
4. Run on Linux and macOS, x86_64 and arm64.

## Non-goals

- No per-request metering or token counting (central Metering proxy only — ADR-0001).
- No model serving, model management, or backend lifecycle management (the Contributor runs
  their own llama.cpp/vLLM).
- No agent-side web UI.

## Functional requirements

### Configuration
- Config file (TOML) + `clap` flags. Fields: `control_plane_url`, `host` (Host name),
  `backends: [{ name, type, port, model }]`, `log_level`.
- `type` ∈ {`llamacpp`, `vllm`} for MVP. `name` unique within the Host (validated locally).
- Each Backend declares exactly one `model` (authoritative — see [[Model]]).

### Auth
- `agent login`: OIDC **device-code** flow against Authentik. Persist tokens with `0600`
  perms (or OS keychain); refresh on expiry. The authenticated identity *is* the Contributor
  namespace — never taken from config.

### Connect
- On start, request enrollment from the Control plane; receive a one-time ephemeral NetBird
  setup key (ADR-0004).
- `netbird_embed::Client::new(setup_key, management_url, device_name=host)` + `start()`.
- Read mesh IP from `status().ip`.

### Proxy (forwarder)
- For each Backend, `client.start_reverse_proxy(mesh_port, "127.0.0.1:{port}")`. Record the
  assigned `(mesh_ip, mesh_port)` per Backend. Pure byte forwarder — no inspection.

### Register & heartbeat
- After connect, register with the Control plane: `{ host, backends: [{ name, type, model,
  mesh_ip, mesh_port }] }`. Contributor is derived from the auth token, not the body.
- Heartbeat every **10s**, including per-Backend health from an active local probe (TCP
  connect or lightweight HTTP GET, e.g. `/v1/models`). A Backend reported unhealthy is
  unservable even while the agent is up (see [[Health]]).

### Resilience
- Reconnect with backoff on mesh or Control-plane unreachability.
- On sleep/wake or IP change, re-establish mesh + re-register automatically.
- Graceful shutdown: `client.stop()` and best-effort deregister.

## Acceptance criteria

- On both a macOS (arm64) and a Linux (x86_64) Host, the agent logs in, joins the mesh, and
  registers two Backends that become servable centrally.
- Killing one local Backend flips that Backend unservable within one TTL window (~30s) while
  the other stays up.
- Sleeping and waking the Host re-registers the Host without manual intervention.
- Stopping the agent removes its routes (via deregister or TTL expiry).

## Open questions

- Token cache location: OS keychain vs `0600` file — keychain is nicer on macOS, file is
  simpler cross-platform. (Lean: file for MVP.)
- Exact health-probe per Backend type (endpoint + timeout).
