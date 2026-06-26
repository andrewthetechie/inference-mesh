# Provider credentials owned by LiteLLM registration

The Agent remains a pure mesh reverse proxy and does not inject, inspect, or rewrite authentication headers for upstream Providers. When a Provider requires credentials, the Controller registers those credentials with LiteLLM as part of the Provider's LiteLLM model configuration, so LiteLLM sends them when calling the Provider through the mesh endpoint.

This keeps the Agent transport-only, but it means Provider credentials are part of Controller/LiteLLM secret custody rather than remaining only on the Agent host. Operators may also choose unauthenticated Providers that trust only the mesh path.

For MVP, Provider credentials may live in the Agent TOML configuration for operational simplicity. Separating Provider configuration from Provider secrets is a later hardening step.

The Controller stores Provider credentials durably in SQLite for MVP so it can reconcile LiteLLM after restart and recreate model registrations when Provider Health recovers. Credential values must never be logged, must be masked in status/API responses, and may be hardened with encryption-at-rest later.

Providers are configured with a full base URL, not a bare host:port. The base URL may include a path prefix and may use HTTP or HTTPS; the Controller preserves that scheme and path when constructing LiteLLM `api_base` for the mesh endpoint. HTTPS/SNI compatibility is an operator responsibility in MVP: the Agent does not terminate TLS or rewrite SNI, and HTTP Providers are the default recommendation for local or cluster networks.
