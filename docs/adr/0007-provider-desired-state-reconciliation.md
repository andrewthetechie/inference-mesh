# Provider desired-state reconciliation

The Agent sends its full desired Provider configuration to the Controller on every startup and Provider Plan request. The TOML configuration is the operational desired state for Provider names, base URLs, LiteLLM Adapters, declared models, optional health URLs, and MVP Provider credentials; dynamic TOML reload is out of MVP, so changes take effect on Agent restart.

The Controller treats the desired configuration as an update to durable Provider state. Omitted Providers become inactive and lose Model Availability, but their mesh port assignments remain reserved until explicit Provider deletion. A Provider with the same name and a changed base URL keeps its mesh port assignment. Model changes are reconciled by Published Model Name: added models are created in LiteLLM when the Provider is healthy, removed models are deleted, and changed LiteLLM parameters are handled by delete/recreate for MVP.

## Consequences

- Explicit Provider deletion is a Controller operation requiring operator ownership of the Agent Name; it releases the Provider's mesh port and deletes related LiteLLM models.
- Agent Token revocation does not delete Provider records or release ports.
- Agent Name deletion is the destructive operation that revokes tokens, deletes Providers, releases ports, deletes LiteLLM models, and frees the Agent Name for reuse.
- One reverse proxy is exposed per Provider, not per model; multiple Published Model Names can point at the same Provider mesh endpoint.
- Provider Health is per Provider, not per model, and the Controller does not validate declared model existence against LiteLLM or the upstream Provider in MVP.
