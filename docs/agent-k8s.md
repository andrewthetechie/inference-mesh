# Kubernetes Agent deployment

This document describes the k8s manifests under `deploy/agent/` for running one headless Agent per manifest set.

## One Agent per manifest set

Each manifest set (`deployment.yaml`, `configmap.yaml`, `secret.example.yaml`, `pvc.yaml`) represents exactly one Agent Name. The Deployment runs a single pod (`replicas: 1`) with a `Recreate` rollout strategy so old and new pods never share the same Agent Token and persistent state PVC concurrently.

Scaling above one replica for the same Agent Name, token, and state PVC is unsupported. To run additional Agents, create a separate manifest set with a distinct Agent Name, token Secret, and PVC.

## Prerequisites

- A built Agent container image (replace the placeholder image in `deployment.yaml`).
- Network access from the cluster to your Controller, NetBird management server, and Provider endpoints.
- `kubectl` access to the target cluster.

Fill external deployment values in the ConfigMap TOML before applying:

- `agent_name` — must match the Agent Name used when creating the token.
- `[controller].public_url` and `[controller].mesh_url` — your Controller endpoints.
- `[netbird].management_url` — your self-hosted NetBird management URL.
- `[[provider]]` entries — Provider base URLs, models, and optional credentials reachable from the pod network.

Controller and NetBird settings belong in TOML config, not as separate manifest environment variables.

## Create an Agent Token

On a workstation with operator credentials:

```bash
agent auth token create <agent-name>
```

Copy the printed token value. The token is shown once; the CLI does not store plaintext tokens for later reuse.

## Prepare the Secret

1. Copy `deploy/agent/secret.example.yaml` to a local file such as `secret.yaml` (do not commit real tokens).
2. Replace the `agent-token` placeholder with the token from `agent auth token create`.
3. Ensure `agent_name` in the ConfigMap matches the `<agent-name>` used above.

## Mount paths

| Purpose | Kubernetes object | Container path | Access |
| --- | --- | --- | --- |
| Provider and runtime config | ConfigMap `llm-router-agent` | `/etc/llm-router/agent.toml` | read-only |
| Agent Token | Secret `llm-router-agent-token` | `/etc/llm-router/agent-token` | read-only |
| NetBird peer and Agent state | PVC `llm-router-agent-state` | `/var/lib/llm-router-agent` | read-write |

The ConfigMap TOML must set:

```toml
agent_token_path = "/etc/llm-router/agent-token"
agent_state_dir = "/var/lib/llm-router-agent"
```

These paths must match the Deployment volume mounts and the `agent start --config /etc/llm-router/agent.toml` startup arguments.

The token is mounted as a file from a Secret, not injected through environment variables.

## Apply manifests

```bash
kubectl apply -f deploy/agent/pvc.yaml
kubectl apply -f deploy/agent/configmap.yaml
kubectl apply -f deploy/agent/secret.yaml
kubectl apply -f deploy/agent/deployment.yaml
```

Adjust names, namespaces, storage class, and image reference for your environment before applying.

## Restart behavior

The PVC-backed `agent_state_dir` survives pod restarts and pod replacement. NetBird peer identity under that directory is reused, so routine k8s restarts do not require a fresh `/enroll` or new Setup Key.

If the PVC is deleted or replaced, the Agent may need to enroll again with a new Setup Key.

Updating ConfigMap or Secret content does not reload running Agents automatically. Restart the pod (for example `kubectl rollout restart deployment/llm-router-agent`) after changing config or token values. Dynamic TOML reload is out of scope for MVP.

The Deployment sets `terminationGracePeriodSeconds` to at least 5 seconds so the Agent can complete graceful deregistration on shutdown before the pod is terminated.

## Logs

The Agent writes structured logs to stdout. Use `kubectl logs` to inspect runtime output.

## Out of scope

Backup, restore, and long-term secret-handling procedures are documented separately (issue 046). This document covers manifest wiring and operator setup only.
