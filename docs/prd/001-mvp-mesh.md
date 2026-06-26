# PRD-001 — MVP LiteLLM Mesh Router

## Problem Statement

Teams running local, on-premises, or cluster-hosted inference hardware need a shared, authenticated LiteLLM entry point without exposing those inference servers directly. Today operators must maintain static LiteLLM configuration, stale endpoints remain visible after machines go offline, and hosts behind NATs, laptops, or k8s clusters are hard to reach from a central proxy.

## Product Shape

This is a retake of the earlier `inference-mesh` idea, but LiteLLM is now the user-facing API and registry surface. The prior custom Traefik + Rust routing proxy, route-key URLs, metering proxy, ledger, and contribution-accounting model are not part of this MVP.

The MVP consists of:

- **Agent** — Rust single binary running on a remote host or k8s pod. It embeds `netbird-embed-rs`, joins a NetBird mesh, and exposes configured Providers through mesh reverse proxies.
- **Controller** — Rust service with SQLite state. It owns operator auth, Agent Tokens, Agent Name reservation, NetBird enrollment, mesh port assignment, Provider lifecycle, Provider Health, and LiteLLM model reconciliation.
- **LiteLLM** — unmodified upstream deployment. End users use LiteLLM UI/API. The Controller creates and deletes LiteLLM models with `/model/new` and `/model/delete`.
- **NetBird** — self-hosted mesh management. The Controller mints short-lived single-use Setup Keys. Agents create persistent peers.
- **Authentik** — existing external OIDC identity provider. It is used separately by the Controller for operator auth and by LiteLLM for end-user SSO.

## Goals

1. Operators can expose one or more local, LAN, or k8s-cluster inference Providers through LiteLLM without manually editing LiteLLM config.
2. Agent Names and Published Model Names are stable, human-readable, and collision-safe.
3. LiteLLM shows models only for currently active, healthy Providers according to Controller state.
4. Agents can run headlessly in k8s using an Agent Token and persistent NetBird state.
5. No fork, vendored copy, or embedded modification of `netbird-embed-rs` is allowed.

## Non-Goals

- No load balancing across Agents or Providers.
- No automatic model discovery.
- No custom request routing proxy, metering proxy, ledger, token accounting, Prometheus, or contribution attribution.
- No Agent-side HTTP inspection, header injection, TLS termination, or SNI rewriting.
- No dynamic TOML reload; config changes require Agent restart.
- No Windows support in MVP.
- No Controller-managed LiteLLM teams, budgets, keys, or RBAC.

## User Stories

### Operator

1. As an operator, I can authenticate with `agent auth <username>` using my Authentik account in a browser.
2. As an operator, I can create a long-lived Agent Token with `agent auth token create <agent-name>` for laptop or k8s use.
3. As an operator, I can choose my own globally unique Agent Name and get a clear error if it is already claimed.
4. As an operator, I can configure Providers in TOML using full base URLs, declared models, LiteLLM adapter, optional health URL, optional API key, and optional pinned mesh port.
5. As an operator, I do not normally manage mesh ports; the Controller assigns stable ports per Provider.
6. As an operator, I can pin a Provider mesh port, and the Controller rejects conflicts within the same Agent.
7. As an operator, I can run an Agent in k8s with Provider config, Agent Token secret, and persistent Agent state mounted separately.
8. As an operator, I can deregister or stop an Agent and have its LiteLLM models removed promptly.
9. As an operator, I can omit a Provider from config to deactivate it without releasing its stable mesh port.

### End User

10. As an end user, I log in to LiteLLM through Authentik SSO.
11. As an end user, I see Published Model Names for active, healthy Providers.
12. As an end user, I select a specific inference host and Provider by calling a Published Model Name such as `alice-workstation/ollama/llama3`.
13. As an end user, unavailable Agents or unhealthy Providers disappear from LiteLLM instead of remaining as stale model options.

### Admin

14. As an admin, I can deploy Controller, LiteLLM, LiteLLM Postgres, LiteLLM Redis, and self-hosted NetBird as the MVP central stack.
15. As an admin, I can configure Controller public HTTPS endpoints for operator auth, Agent Token management, and Agent enrollment.
16. As an admin, I can keep Provider Plan, Registration, Heartbeat, and deregistration traffic on the mesh-bound Controller interface after an Agent joins NetBird.
17. As an admin, I can back up Controller SQLite separately from LiteLLM Postgres.

## Domain Rules

### Naming

- `agent_name` is a globally unique, human-chosen lowercase slug reserved by the Controller.
- Provider `name` is a lowercase slug unique within an Agent.
- Model strings use provider-native names but must be non-empty and must not contain `/`.
- Published Model Name is exactly `<agent-name>/<provider-name>/<model>`.
- Duplicate model strings within one Provider are invalid.
- The same model string may appear under different Providers or Agents because the Published Model Name remains unique.

Slug validation for `agent_name` and Provider `name`:

```text
^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$
```

### Agent Ownership

- Any successfully authenticated Authentik user may reserve Agent Names in MVP.
- Ownership is keyed by stable OIDC subject, not username text.
- One active Agent Token is allowed per Agent Name.
- Agent Token values use the `llmr_agent_` prefix, are shown once, and are stored only as HMAC-SHA256 hashes with a Controller secret pepper.
- Revoking a token removes Model Availability but keeps Agent Name, Provider records, and mesh port assignments.
- Deleting an Agent Name is explicit and destructive: revoke tokens, delete Providers, release ports, delete LiteLLM models, and free the name.

## Operator Authentication

The Controller uses browser-based Authentik OIDC, not OAuth2 Device Authorization Flow.

1. `agent auth <username>` starts an auth session with the Controller.
2. Controller returns an Authentik authorization URL and polling handle.
3. Agent opens or prints the URL.
4. Browser login redirects to the Controller-owned callback URL.
5. Agent polls until completion and stores a local operator session.
6. `agent auth token create <agent-name>` uses the operator session to reserve the Agent Name and create an Agent Token.

The username is only a login hint/operator label. Authorization uses the Authentik-authenticated subject.

## Agent Startup

1. Load TOML config, Agent Token, and persistent Agent state.
2. Validate config, including `agent_name` consistency with the Agent Token.
3. Reconnect to NetBird with stored persistent peer identity, or call public `/enroll` with the Agent Token to receive a Setup Key and join the mesh.
4. Read mesh IP from `client.status()`.
5. Send full desired Provider config to the Controller mesh interface and request a Provider Plan.
6. Controller assigns or reuses mesh ports for each Provider and returns the Provider Plan.
7. Agent starts one reverse proxy per Provider using the assigned mesh port and Provider base URL host/port.
8. Agent performs configured Provider Health checks.
9. Agent registers successfully activated Providers, mesh IP, assigned ports, declared models, LiteLLM Adapter, and Provider Health.
10. Controller creates LiteLLM models only for active, healthy Providers.
11. Agent heartbeats every 60 seconds with Provider Health.

## Provider Config

Example TOML:

```toml
agent_name = "alice-workstation"
agent_token_path = "/etc/llm-router/agent-token"
agent_state_dir = "/var/lib/llm-router-agent"

[controller]
public_url = "https://controller.example.com"
mesh_url = "http://100.64.0.1:7700"

[netbird]
management_url = "https://netbird.example.com"

[[provider]]
name = "ollama"
base_url = "http://10.10.0.29:11434"
litellm_adapter = "openai"
models = ["llama3", "mistral"]
health_url = "http://10.10.0.29:11434/api/tags"

[[provider]]
name = "vllm-a"
base_url = "http://10.10.0.29:8000/v1"
litellm_adapter = "openai"
models = ["llama3-70b"]
api_key = "provider-secret-for-mvp"
# mesh_port = 20042
```

Rules:

- `base_url` is a full URL and may include a path prefix.
- HTTP is recommended for local/cluster Providers.
- HTTPS Providers are allowed, but TLS certificate/SNI compatibility is an operator responsibility in MVP.
- `health_url` is absolute and optional.
- Provider credentials may live in TOML for MVP and are sent to the Controller for LiteLLM registration.

## Provider Plan And Mesh Ports

- Controller owns mesh port allocation.
- Auto-assignment uses a configurable range, default `20000-29999`.
- Mesh ports are unique within an Agent Name, not globally.
- Assignments are persisted by `(agent_name, provider_name)`.
- Pinned `mesh_port` conflicts within the same Agent are rejected.
- If a reverse proxy bind fails, Agent reports activation failure; the port stays reserved and no LiteLLM models are created for that Provider.
- Removing a Provider from config deactivates it and deletes its LiteLLM models, but keeps its port reserved.
- Explicit Provider deletion releases the port.

## Provider Health And Model Availability

- Provider Health is per Provider, not per model.
- If `health_url` is configured, HTTP success within timeout marks the Provider healthy.
- If `health_url` is omitted, the Provider is considered healthy after reverse proxy bind; request failures and LiteLLM health checks are downstream signals only.
- If health fails at startup, the Provider may still activate its mesh proxy, but Controller does not create LiteLLM models until health passes.
- Provider Health runs on the same cadence as Heartbeat by default.
- Controller deletes LiteLLM models when a Provider becomes unhealthy and recreates them when it becomes healthy.

## LiteLLM Integration

The Controller requires:

- LiteLLM admin credential.
- LiteLLM Postgres/Prisma connected.
- `store_model_in_db=true`.
- LiteLLM `/model/new` and `/model/delete` available.

If LiteLLM is unavailable or reconciliation is degraded, the Controller may start but rejects new Provider registrations until reconciliation succeeds.

For each declared model under a healthy Provider:

```json
{
  "model_name": "<agent-name>/<provider-name>/<model>",
  "litellm_params": {
    "model": "<litellm-adapter>/<model>",
    "api_base": "<provider scheme>://<agent-mesh-ip>:<mesh-port><provider path prefix>",
    "api_key": "<optional provider credential>"
  }
}
```

MVP behavior:

- Use `/model/new` and `/model/delete`; do not rely on `/model/update`.
- Changed LiteLLM params are handled by delete/recreate.
- Provider Registration is all-or-nothing per Provider. If any LiteLLM model creation fails, the Controller rolls back models created for that Provider during the attempt and marks the Provider unavailable.
- Controller startup and periodic reconciliation compare SQLite desired state with LiteLLM and repair missing/stale models.
- LiteLLM background health checks may be enabled as a secondary safety net, but Controller lifecycle is authoritative for model visibility.

## Controller APIs

### Public HTTPS

- Start OIDC auth session.
- OIDC callback.
- Poll auth session.
- Create/revoke Agent Token.
- Delete Agent Name.
- Delete Provider.
- Agent `/enroll` using Agent Token.

### Mesh Interface

- Request Provider Plan.
- Register activated Providers.
- Heartbeat with Provider Health.
- Deregister Agent.

`/enroll` returns freshly minted enrollment material such as Setup Key. Deployment configuration such as Controller URLs and NetBird management URL stays in Agent config.

## Lifecycle Defaults

- Heartbeat interval: 60 seconds.
- Offline timeout: 180 seconds.
- Controller monitor interval: 60 seconds.
- Graceful deregistration timeout on Agent shutdown: 5 seconds.
- On graceful deregister, Controller deletes LiteLLM models and marks Providers inactive, but keeps Agent Name, Agent Tokens, Provider records, and mesh port assignments.
- If graceful deregister fails, heartbeat timeout is the backstop.

## Persistence

Controller SQLite stores:

- Operators by OIDC subject and display metadata.
- Reserved Agent Names and owner.
- Agent Token hashes and lifecycle timestamps.
- Provider desired state, credentials, health/status, assigned mesh ports, activation errors.
- Declared models, Published Model Names, LiteLLM model IDs.
- Reconciliation status.

Provider credentials are stored durably in SQLite for MVP so the Controller can reconcile LiteLLM after restart and recreate models when Provider Health recovers. Values must never be logged and must be masked in status/API responses.

## Deployment

Central MVP stack:

- Controller with SQLite.
- LiteLLM.
- LiteLLM Postgres.
- LiteLLM Redis.
- Self-hosted NetBird.
- Existing external Authentik.

k8s Agent deployment uses separate mounts:

- Provider config as ConfigMap or equivalent.
- Agent Token as Secret.
- Persistent writable Agent state for NetBird identity.

Backups:

- Controller SQLite backup/restore must be documented.
- LiteLLM Postgres backup is handled as part of LiteLLM deployment operations.

Observability:

- Structured logs to stdout are required.
- Prometheus and tracing are out of MVP.

## Testing Decisions

Controller tests:

- OIDC session polling and callback behavior with test doubles.
- Agent Name reservation and ownership conflicts.
- Agent Token creation, hashing, revocation, and one-active-token rule.
- Mesh port allocation, pinned-port conflicts, and reservation lifecycle.
- Provider Plan and Registration lifecycle.
- Provider Health transitions create/delete LiteLLM models.
- LiteLLM degraded startup and periodic reconciliation.
- All-or-nothing per-Provider LiteLLM rollback.

Agent tests:

- TOML validation and duplicate model rejection.
- Token/config Agent Name mismatch rejection.
- Startup sequence ordering.
- Reverse proxy activation success/failure reporting.
- Provider Health checks.
- 5 second graceful deregistration timeout.

Integration tests:

- Healthy Provider appears in LiteLLM after Registration.
- Provider disappears on deregister.
- Provider disappears after heartbeat timeout.
- Provider disappears when health fails and reappears when health recovers.
- k8s-like restart reuses persistent NetBird state without requesting a Setup Key.

## Acceptance Criteria

- An authenticated operator can create an Agent Token for a chosen unique Agent Name.
- An Agent using that token can enroll, join the mesh, receive a Provider Plan, expose Providers, and register models.
- LiteLLM shows Published Model Names only for active, healthy Providers.
- A request through LiteLLM reaches the Provider through the mesh.
- Provider health failure, Agent deregistration, and Agent heartbeat timeout remove the affected LiteLLM models.
- Controller restart reconciles LiteLLM to SQLite state.
- k8s deployment can restart without manual re-authentication when Agent state is mounted.
