# Persistent NetBird peers

Agents create persistent NetBird peers. Setup Keys are single-use and short-lived, but the peer identity created from a Setup Key is stored by the Agent and reused across restarts, sleep/wake cycles, and k8s pod restarts when state is mounted.

Ephemeral peers were rejected because they can be reaped while a laptop sleeps or a workload is offline, after the single-use Setup Key has already been consumed. Serving correctness is handled by Controller heartbeats and Provider Health, so stale peer cleanup is an operational maintenance concern rather than the mechanism for model availability.

## Consequences

- k8s Agent deployments need three separate mounts: Provider configuration as config, Agent Token as secret, and persistent writable Agent state for NetBird identity.
- If Agent state is missing or rejected, the Agent enrolls with its Agent Token and receives a fresh Setup Key. If state exists, the Agent reconnects without requesting a Setup Key.
