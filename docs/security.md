# Security

Credential custody, one-time secret handling, redaction rules, and storage rules for the llm-router MVP.

This document does not define compose or Kubernetes manifests, automated secret rotation, or backup automation. It states how secrets are handled so operators and integrators apply consistent practices.

## Secret categories

| Category | Examples | Custody | Recoverable from Controller? |
| --- | --- | --- | --- |
| Agent Tokens | `llmr_agent_…` | Controller SQLite (hash only); Agent Secret mount | No — shown once at creation |
| Provider credentials | API keys, bearer tokens | Agent TOML and Controller SQLite (MVP) | Yes in SQLite for reconciliation; never returned in plaintext via API |
| NetBird management token | `CONTROLLER_NETBIRD_MANAGEMENT_TOKEN` | Deployment secret (env / secret store) | N/A — external to SQLite |
| NetBird Setup Keys | Minted at enrollment | Ephemeral bootstrap credential | No — not durable config |
| OIDC client secret | `CONTROLLER_OIDC_CLIENT_SECRET` | Deployment secret | N/A — Authentik is external |
| LiteLLM admin key | `CONTROLLER_LITELLM_ADMIN_KEY`, `LITELLM_MASTER_KEY` | Deployment secret | N/A — LiteLLM deployment config |
| Agent Token pepper | `CONTROLLER_AGENT_TOKEN_PEPPER` | Deployment secret | Required to verify token hashes; changing it invalidates all tokens |

## Agent Tokens

Agent Tokens authenticate Agents to the Controller for headless deployments (for example, Kubernetes).

### Format and lifecycle

- Tokens use the **`llmr_agent_` prefix** followed by an opaque random suffix.
- Tokens are **shown once** at creation (for example, `agent auth token create <agent-name>`). The Controller response is the only time the plaintext value is available.
- There is at most **one active token per Agent Name**. Replacement requires explicit revoke-then-create.

### Storage

- The Controller stores **only HMAC-SHA256 hashes** of Agent Tokens, keyed with the Controller pepper (`CONTROLLER_AGENT_TOKEN_PEPPER`).
- Plaintext Agent Tokens are **never stored** in Controller SQLite, logs, or API responses.
- Agents read the token from a file mount (for example, a Kubernetes Secret at `/etc/llm-router/agent-token`), not from environment variables in recommended deployments.

### Logging and documentation

- The Controller and Agent must **never log** plaintext Agent Tokens.
- Documentation and examples must use placeholders such as `llmr_agent_<replace-with-token-from-create-command>`.
- Treat issued tokens as **copy-once material**. Do not paste real tokens into tickets, runbooks, or chat after the initial creation step.

## Provider credentials

Provider credentials (API keys, bearer tokens, and similar) authenticate LiteLLM to upstream inference Providers through the mesh.

### Custody for MVP

- Credentials may exist in **Agent TOML** configuration for operational simplicity.
- The Controller stores credentials **durably in SQLite** so it can reconcile LiteLLM model registrations after restart and recreate models when Provider Health recovers.

Separating Provider configuration from Provider secrets is a post-MVP hardening step.

### Handling rules

- Provider credential values must **never be logged** by the Controller or Agent.
- Status and API responses must **mask** credential values (for example, `"<redacted>"` or omission). Raw secrets are not returned to operators or Agents after initial registration.
- Debug output from Controller components redacts authorization headers and API keys.

### Agent transport boundary

The Agent is a mesh reverse proxy and does not inject or inspect Provider authentication headers. Credentials are registered with LiteLLM by the Controller as part of model configuration.

## NetBird secrets

### Management token

- `CONTROLLER_NETBIRD_MANAGEMENT_TOKEN` is a **deployment secret** used by the Controller to call the NetBird management API.
- It must be supplied via environment or secret store at deploy time.
- It must **never be logged** and must not appear in status or API responses.

### Setup Keys

- Setup Keys are **bootstrap credentials** minted by the Controller during Agent enrollment when the Agent needs to join or rejoin the mesh.
- Setup Keys are **single-use** and short-lived. They are not durable deployment configuration.
- Minted Setup Keys must **never be logged**. Controller debug output redacts Setup Key values.
- Do not store Setup Keys in ConfigMaps, version control, or backup archives. Agents persist the resulting NetBird **peer identity** in `agent_state_dir`, not the Setup Key itself.

If Agent state is lost, re-enrollment produces a new Setup Key. See [operations.md](operations.md#kubernetes-agent-operational-notes).

## Controller and LiteLLM admin secrets

### OIDC client secret

- `CONTROLLER_OIDC_CLIENT_SECRET` is a **deployment secret** for the Authentik OIDC application.
- Configure it only in environment or secret stores accessible to the Controller.
- Examples and documentation must use placeholders such as `replace-with-authentik-client-secret`.

### LiteLLM admin key

- `CONTROLLER_LITELLM_ADMIN_KEY` and `LITELLM_MASTER_KEY` must match and are **deployment secrets** for LiteLLM admin API access.
- Examples must use placeholders such as `replace-with-litellm-master-key`.
- Never commit real admin keys to version control.

### Agent Token pepper

- `CONTROLLER_AGENT_TOKEN_PEPPER` is a **deployment secret** used for HMAC hashing.
- Generate with a cryptographically secure random source (for example, `openssl rand -hex 32`).
- Loss or change of the pepper does not expose existing hashes, but changing it **invalidates** all stored Agent Token hashes.

## Authentik

Authentik is **external infrastructure**. The central stack does not deploy or back up Authentik.

- Operator identities and OIDC client configuration live in Authentik.
- The Controller trusts only the Authentik-authenticated subject returned through the OIDC callback.
- Authentik outages block operator browser login but do not by themselves invalidate existing Agent Tokens.

## One-time and copy-once secrets

The following values are shown or used once and cannot be recovered later from llm-router state:

| Secret | When issued | Operator action |
| --- | --- | --- |
| Agent Token plaintext | `agent auth token create` | Copy immediately into a Secret store; revoke and recreate if lost |
| NetBird Setup Key | Agent enrollment / re-enrollment | Let the Agent consume it; do not archive |
| OIDC client secret | Authentik application setup | Store in deployment secret manager only |

**Rules:**

- Treat plaintext one-time secrets as **copy-once material**.
- Do not echo them later in documentation, logs, or support channels as recoverable values.
- If a one-time secret is lost, **rotate or reissue** through the appropriate creation or enrollment flow rather than attempting recovery from backups (backups contain hashes or do not contain the secret at all).

## Logging and redaction

### Structured stdout logs

Controller and Agent processes emit structured logs to **stdout**. Log aggregation is the operator's responsibility.

### Redaction requirements

The following must never appear in logs:

- Plaintext Agent Tokens
- Provider credentials
- NetBird management tokens
- NetBird Setup Keys
- OIDC client secrets
- LiteLLM admin keys

Implementations use redaction helpers (for example, `"<redacted>"`) in debug formatting for sensitive fields.

### Out of MVP scope

- Prometheus metrics and alerting on secret access
- Distributed tracing of credential-bearing requests
- Automated secret rotation

MVP security posture relies on hashing, masking, redaction, and deployment-secret hygiene.

## Related documentation

- [operations.md](operations.md) — backup scope, state ownership, and Agent state-loss implications
- [adr/0003-browser-oidc-bootstrap-with-agent-tokens.md](adr/0003-browser-oidc-bootstrap-with-agent-tokens.md) — Agent Token and Setup Key lifecycle
- [adr/0006-provider-credentials-owned-by-litellm-registration.md](adr/0006-provider-credentials-owned-by-litellm-registration.md) — Provider credential custody model
