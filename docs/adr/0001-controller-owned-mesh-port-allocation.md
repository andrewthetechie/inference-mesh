# Controller-owned mesh port allocation

The Controller owns mesh port allocation for Agent Providers. Operators may pin a Provider's mesh port when needed, but the normal path is that the Controller assigns and persists a stable port for each `(agent_name, provider_name)` and the Agent starts its reverse proxy on that assigned port. Mesh ports are unique within an Agent Name, not globally, because LiteLLM targets `http://<agent-mesh-ip>:<mesh-port>`. This preserves the no-manual-port-management operator experience without forking or vendoring `netbird-embed-rs`, whose stable API cannot be assumed to return an auto-assigned reverse-proxy port.

## Consequences

- The Controller must persist mesh port assignments and reject collisions before Agents start reverse proxies.
- Agent registration becomes a two-step shape: obtain or refresh assigned ports, then start reverse proxies and register models.
- If an Agent cannot bind an assigned port, it reports that failure to the Controller instead of silently choosing another port.
- Failed Provider activation keeps the assigned mesh port reserved for diagnosis and retry, but the Controller does not create LiteLLM models for that Provider until activation succeeds.
- Auto-assignment uses a configurable range, defaulting to `20000-29999`.
- Pinned mesh ports must not conflict with another Provider on the same Agent.
- Removing a Provider from a normal Agent config deactivates it and removes its LiteLLM models, but keeps its assigned port reserved. Ports are released only by explicit Provider deletion.
