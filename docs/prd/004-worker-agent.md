# PRD-004 — Worker Agent

- **Status:** Draft
- **Date:** 2026-05-31
- **Depends on:** PRD-003 (Registry & Routing APIs), PRD-002 (flat-file token → handle); workspace + `common` types from PRD-001
- **Glossary:** [[Worker agent]], [[Contributor]], [[Host]], [[Backend]], [[Backend type]], [[Model]], [[Health]]
- **ADRs:** ADR-0002 (single-binary agent owns NetBird), ADR-0004 (brokered setup keys),
  ADR-0006 (flat-file token in place of OIDC for MVP)

> **MVP note (ADR-0006):** the agent's "auth" job is a **flat-file token** carried in config,
> not an OIDC device-code flow. The control plane resolves token → Contributor handle; the
> handle is still never taken from config/body. OIDC device-flow login returns post-MVP.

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
- Config file (TOML) + `clap` flags. Fields: `control_plane_url`, `control_plane_token`
  (the flat-file token), `host` (Host name), `backends: [{ name, type, port, model }]`,
  `log_level`.
- `type` ∈ {`llamacpp`, `vllm`} for MVP. `name` unique within the Host (validated locally).
- Each Backend declares exactly one `model` (authoritative — see [[Model]]).

### Auth (MVP — flat-file token; ADR-0006)
- The agent sends `control_plane_token` as the bearer on every control-plane call
  (`/enroll`, `/registrations`, `/heartbeat`). The control plane maps it to the Contributor
  handle; the handle is **server-derived, never taken from config**. Store the token file
  `0600`; treat it as a secret.
- **Deferred target:** `agent login` OIDC **device-code** flow against Authentik, token cache
  (`0600` file or OS keychain) with refresh-on-expiry. Returns with the PRD-002 *Post-MVP* section.

### Connect
- On start, request enrollment from the Control plane; receive a one-time ephemeral NetBird
  setup key (ADR-0004).
- `netbird_embed::Client::new(setup_key, management_url, device_name=host)` + `start()`.
- Read mesh IP from `status().ip`.

### Proxy (forwarder)
- For each Backend, `client.start_reverse_proxy(mesh_port, "127.0.0.1:{port}")` where
  `mesh_port` is an **OS-assigned ephemeral free port** (the agent never configures it; the
  contributor only specifies the loopback `port` of the backend they run). Capture the
  **actual bound** `(mesh_ip, mesh_port)` and report it in registration. A port that changes
  across restarts is reconciled by the next full-state `PUT /registrations`.
- Pure byte forwarder — no inspection.

### Register & heartbeat
- After connect, register with the Control plane: `{ host, backends: [{ name, type, model,
  mesh_ip, mesh_port }] }`. Contributor is derived from the auth token, not the body.
- Heartbeat every **10s**, including per-Backend health from an active local probe:
  **uniform `GET /health` (2s timeout), `200` = healthy**, anything else (incl. llama.cpp's
  `503` while the model loads, connection refused, timeout) = unhealthy. No per-type
  branching in MVP — both `llamacpp` and `vllm` serve `/health`; `BackendType` stays recorded
  metadata only (the deferred metering parser is what branches on it). A Backend reported
  unhealthy is unservable even while the agent is up (see [[Health]]).

### Resilience
- Reconnect with backoff on mesh or Control-plane unreachability.
- **Persist NetBird identity** in the agent state dir; the agent enrolls (brokered setup key)
  **once** on first run. On sleep/wake or IP change, **reconnect with stored credentials**
  (persistent peer — ADR-0004 amendment) and re-register; **no re-enroll** on normal wake.
  Re-enroll only if the peer identity is lost/rejected (fresh `/enroll`).
- Graceful shutdown: `client.stop()` and best-effort deregister via a final
  `PUT /registrations` with an **empty `backends` array** for this Host (full-state upsert
  removes its routes). If that call fails, the Registry's ~30s TTL reaper is the backstop.
  No dedicated delete endpoint.

## Acceptance criteria

- On both a macOS (arm64) and a Linux (x86_64) Host, the agent authenticates with its
  flat-file token, joins the mesh, and registers two Backends that become servable centrally.
- Killing one local Backend flips that Backend unservable within one TTL window (~30s) while
  the other stays up.
- Sleeping and waking the Host re-registers the Host without manual intervention.
- Stopping the agent removes its routes (via deregister or TTL expiry).

## Open questions

- ~~Token cache location: OS keychain vs `0600` file~~ — **resolved**: `0600` file for MVP
  (cross-platform simplicity); keychain deferred with the OIDC token-cache work.
- ~~Exact health-probe per Backend type~~ — **resolved**: uniform `GET /health`, 2s timeout,
  200 = healthy, on each 10s heartbeat.
