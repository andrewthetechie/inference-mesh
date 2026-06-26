# Operations

Operator-facing guidance for the llm-router MVP central stack: what state lives where, how to back up and restore Controller SQLite, and operational caveats for Agents, LiteLLM, and mesh infrastructure.

This document does not define compose or Kubernetes manifests, automated backup tooling, or credential rotation flows. It describes deployment-state boundaries and procedures for humans operating the MVP.

## Central MVP stack inventory

The central deployment runs these components:

| Component | Role |
| --- | --- |
| **Controller** | Agent lifecycle, Provider reconciliation, LiteLLM model registration, NetBird Setup Key minting. Persists durable state in **SQLite**. |
| **LiteLLM** | Inference proxy and model registry front door for end users. |
| **LiteLLM Postgres** | Durable LiteLLM application database (`STORE_MODEL_IN_DB=true`). |
| **LiteLLM Redis** | LiteLLM rate limiting and cache backing store. |
| **Self-hosted NetBird** | Mesh management plane (management API, dashboard helpers, TURN/STUN). |
| **External Authentik** | Operator OIDC identity provider. Not deployed by the central stack. |

Agents run separately on remote hosts or Kubernetes and connect to the Controller and mesh; they are not part of the central stack backup scope described below.

## State ownership matrix

| Store | Owner | What it holds | Backup scope |
| --- | --- | --- | --- |
| **Controller SQLite** | Controller | Operator identities, reserved Agent Names, Agent Token hashes and lifecycle metadata, Provider desired/runtime state, Provider credentials, mesh port assignments, Published Model Name mappings, LiteLLM model IDs, reconciliation state | **Controller backup** — see [Controller SQLite backup and restore](#controller-sqlite-backup-and-restore) |
| **LiteLLM Postgres** | LiteLLM | LiteLLM application state (models, keys, usage metadata managed by LiteLLM) | **LiteLLM deployment operations** — separate from Controller SQLite |
| **LiteLLM Redis** | LiteLLM | Rate-limit counters and cache entries | **Not backed up for MVP** — intentionally ephemeral; data is lost on container restart |
| **NetBird** | NetBird management stack | Peer registry and mesh configuration for the self-hosted NetBird deployment | **Infrastructure operations** — not part of Controller SQLite backup |
| **Authentik** | External operator IdP | Operator accounts, OIDC clients, sessions | **External infrastructure** — outside llm-router backup scope |

### Controller SQLite contents

Controller SQLite is the source of truth for:

- Operator identities linked to Authentik subjects
- Reserved Agent Names and ownership
- Agent Token **hashes** and lifecycle (not plaintext tokens)
- Provider desired and runtime state
- Provider credentials (for LiteLLM reconciliation)
- Controller-assigned mesh ports
- Published Model Name mappings and associated LiteLLM model IDs
- Reconciliation state used after Controller restart

Backing up Controller SQLite does **not** back up LiteLLM Postgres, Redis cache contents, NetBird peer data, or Authentik configuration.

### LiteLLM Postgres

LiteLLM Postgres stores LiteLLM's own application state. Backup and restore follow **LiteLLM deployment operations** (for example, Postgres volume snapshots or `pg_dump`), not Controller SQLite procedures.

After restoring LiteLLM Postgres without a matching Controller SQLite restore, model registrations may disagree with Controller reconciliation state. Treat Controller SQLite and LiteLLM Postgres as independent stores and plan restores accordingly.

### LiteLLM Redis

For MVP, LiteLLM Redis is **intentionally ephemeral**. The central compose stack does not attach a persistent volume to Redis. Rate-limit and cache data is acceptable to lose on container restart.

Operators should not rely on Redis contents surviving restarts. If persistent Redis becomes a requirement, that is a post-MVP deployment change.

### Authentik and NetBird

- **Authentik** is external infrastructure. Operator login, OIDC client configuration, and session lifecycle are managed outside llm-router.
- **NetBird** is self-hosted mesh infrastructure. Peer enrollment, Setup Key minting, and management API tokens are operational concerns of the NetBird deployment, not Controller SQLite.

## Controller SQLite backup and restore

### Prerequisites

Before taking a backup:

1. **Identify the database path.** Default in compose deployments: `/var/lib/controller/controller.db` inside the Controller container, backed by the `controller_sqlite` volume.
2. **Quiesce writes if possible.** For a consistent snapshot, stop the Controller or ensure no concurrent writes. For MVP, copying the file while the Controller is stopped is the safest approach.
3. **Record the Agent Token pepper.** Restored databases still require the same `CONTROLLER_AGENT_TOKEN_PEPPER` value used when tokens were created. Changing the pepper invalidates all existing Agent Token hashes.
4. **Do not confuse stores.** This procedure covers Controller SQLite only. LiteLLM Postgres and Redis require separate handling.

### Backup

1. Stop the Controller service to avoid partial writes:

   ```bash
   docker compose --env-file .env -f deploy/central/docker-compose.yml stop controller
   ```

2. Copy the SQLite file from the Controller data volume or mount. Example using a temporary helper container:

   ```bash
   docker compose --env-file .env -f deploy/central/docker-compose.yml \
     run --rm -v controller_sqlite:/data -v "$(pwd)":/backup alpine \
     cp /data/controller.db /backup/controller-$(date +%Y%m%d-%H%M%S).db
   ```

3. Store the backup file in your organization's normal backup location with appropriate access controls (the file contains Provider credentials and token hashes).

4. Restart the Controller:

   ```bash
   docker compose --env-file .env -f deploy/central/docker-compose.yml start controller
   ```

### Restore

1. Stop the Controller.
2. Replace the SQLite file in the Controller data volume with the backup copy, preserving file ownership and permissions expected by the Controller process.
3. Ensure environment variables match the deployment that produced the backup, especially:
   - `CONTROLLER_AGENT_TOKEN_PEPPER`
   - `CONTROLLER_LITELLM_ADMIN_KEY` / LiteLLM admin credentials
   - `CONTROLLER_NETBIRD_MANAGEMENT_TOKEN`
   - OIDC client configuration for Authentik
4. Start the Controller and LiteLLM (LiteLLM should already be running or restarted as needed).
5. Allow startup reconciliation to run. The Controller reconciles LiteLLM model registrations from SQLite state on startup and on a periodic schedule.

### Post-restore validation

After restore, verify:

1. **Controller health** — public listener responds; operator OIDC login succeeds against the external Authentik deployment.
2. **Agent Token validity** — existing Agents with unchanged tokens can authenticate (`/register`, `/heartbeat`). Tokens created after the backup but before restore will not exist in the restored database.
3. **Agent and Provider state** — reserved Agent Names, mesh ports, and Provider records match expectations via Controller status APIs.
4. **LiteLLM reconciliation** — Published Model Names for healthy, registered Agents appear in LiteLLM. The Controller deletes stale LiteLLM models that are not backed by current SQLite state.
5. **NetBird enrollment** — restoring Controller SQLite does not restore NetBird peer state. Agents with persisted NetBird state should reconnect; Agents that lost state may need re-enrollment and a fresh Setup Key (see below).

If LiteLLM Postgres was restored independently, confirm that LiteLLM and Controller agree on model registrations. Mismatches are corrected by Controller reconciliation over time, but simultaneous restore of related backups reduces drift.

## LiteLLM Postgres backup

LiteLLM Postgres backup and restore are **LiteLLM deployment operations**, not Controller SQLite operations.

Use standard Postgres backup practices for the `litellm_postgres_data` volume (or your equivalent persistent store). Consult LiteLLM documentation for application-specific restore considerations.

Do not assume that restoring Controller SQLite alone is sufficient to recover LiteLLM state, or vice versa.

## Kubernetes Agent operational notes

Headless Agent deployments mount three separate concerns:

| Mount | Purpose | Persistence |
| --- | --- | --- |
| Provider config (ConfigMap or equivalent) | Agent TOML: Controller URL, Providers, paths | Replaceable; pod restart required after changes |
| Agent Token (Secret) | Long-lived credential for Controller API calls | Replaceable; rotating the token requires updating the Secret and restarting the pod |
| Agent state directory (PVC) | NetBird peer identity and local operator session files | **Must persist** across pod restarts for stable mesh identity |

**State loss implications:**

- Losing or replacing the Agent state PVC forces the Agent to enroll again with its Agent Token.
- Re-enrollment mints a **new NetBird Setup Key** (single-use bootstrap credential). The Controller does not store Setup Keys as durable configuration.
- Losing only the config or token Secret does not destroy NetBird peer identity if the state PVC remains, but the Agent cannot start until valid config and token mounts are restored.

Scaling more than one pod against the same Agent Name, token, and state PVC is unsupported.

See [agent-k8s.md](agent-k8s.md) for manifest-specific mount paths when that document is present.

## Logging and observability

### Structured logs to stdout

Controller and Agent processes emit **structured logs to stdout**. Collect logs with your platform's normal container or process log pipeline (for example, `docker compose logs`, Kubernetes cluster logging, or journald).

Do not expect log files on disk inside containers for MVP.

### Out of MVP scope

The following are **not** part of the MVP:

- Prometheus metrics endpoints and scraping
- Distributed tracing (OpenTelemetry, Jaeger, and similar)
- Broader observability dashboards beyond log aggregation

Operational visibility for MVP is log-based. Plan metrics and tracing as post-MVP enhancements.

## Related documentation

- [security.md](security.md) — credential custody, masking, and one-time secret handling
- [prd/001-mvp-mesh.md](prd/001-mvp-mesh.md) — MVP requirements and acceptance criteria
- [adr/0005-sqlite-controller-state.md](adr/0005-sqlite-controller-state.md) — why Controller SQLite owns reconciliation state
- [adr/0004-persistent-netbird-peers.md](adr/0004-persistent-netbird-peers.md) — NetBird peer persistence and Setup Key behavior
