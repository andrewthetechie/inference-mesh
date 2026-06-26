# Browser OIDC bootstrap with Agent Tokens

Operator login uses a browser-based Authentik OIDC flow initiated by `agent auth <username>`, not OAuth2 Device Authorization Flow, because the target Authentik deployment is not configured to offer device flow. After the operator authenticates in the browser, the Agent stores a local operator session that can be used for authenticated Controller operations such as creating or revoking Agent Tokens.

Headless deployments use long-lived Agent Tokens created by an authenticated operator, for example `agent auth token create <agent-name>`. Creating a token reserves that human-chosen Agent Name for the operator. If the Agent Name is already claimed by another operator, token creation fails and explains that Agent Names are globally unique. If the same operator already has a token for that Agent Name, token creation fails and suggests revoking the existing token before creating a replacement. These tokens are separate from Authentik tokens and are intended for storage as k8s Secrets or equivalent deployment credentials.

NetBird Setup Keys are not issued during operator login or Agent Token creation. They are minted during Agent enrollment: `agent start` authenticates to the Controller with its Agent Token, and the Controller returns a one-use Setup Key only when the Agent needs to join or rejoin the Mesh.

Agent Tokens use the `llmr_agent_` prefix, are shown once at creation, and are stored only as hashes in Controller SQLite. Revoking an Agent Token invalidates that credential and removes Model Availability for the Agent, but keeps the Agent Name, Provider records, and mesh port assignments so credentials can be rotated without losing stable assignments. Deleting an Agent Name is a separate destructive operation that revokes tokens, deletes Provider records, releases mesh ports, deletes LiteLLM models, and frees the Agent Name for reuse.

## Consequences

- The Controller owns the OIDC callback URL and client configuration; the Agent does not receive a localhost browser callback.
- `agent auth <username>` starts an auth session with the Controller, opens or prints the Controller-provided Authentik URL, and polls the Controller until the browser login completes; it does not create an Agent Token by itself.
- The username is a login hint and operator-facing label, not the source of authorization; the Controller trusts only the Authentik-authenticated subject returned through the callback.
- There is at most one active Agent Token per Agent Name; credential replacement is an explicit revoke-then-create operation.
- Agent Token validation uses hashed-token lookup and constant-time comparison; plaintext tokens are never logged or stored.
