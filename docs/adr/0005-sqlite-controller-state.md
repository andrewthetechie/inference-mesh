# SQLite Controller state for MVP

The Controller uses SQLite for MVP state, but it owns more than Agent liveness. It persists operator identities, reserved Agent Names, Agent Token hashes, Controller-assigned mesh ports, Provider Health, declared models, Published Model Names, and LiteLLM model IDs.

This keeps deployment simple while giving the Controller enough durable state to enforce Agent Name uniqueness, scope Agent Tokens, avoid mesh port collisions, reconcile LiteLLM after restart, and clean up stale model registrations.

## Consequences

- The Controller runs startup and periodic LiteLLM reconciliation from SQLite state.
- New Provider registrations are rejected while LiteLLM reconciliation is degraded or LiteLLM is unreachable.
- Offline or stale Agents are reconciled by deleting their LiteLLM models, not only by marking rows offline.
