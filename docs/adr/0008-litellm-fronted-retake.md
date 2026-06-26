# LiteLLM-fronted retake

This project replaces the prior `inference-mesh` custom Traefik + Rust routing proxy architecture with a LiteLLM-fronted architecture. `inference-mesh` is prior art for embedded NetBird, registration, heartbeats, and deployment lessons, but its path Route Key, Metering proxy, Ledger, Contributor/Consumer accounting, and custom data plane are not canonical for this retake.

The MVP central stack is Controller, LiteLLM, LiteLLM Postgres, LiteLLM Redis, and self-hosted NetBird. Authentik is existing external infrastructure. The Controller uses SQLite and calls LiteLLM management endpoints over an internal network; it creates models with default/public LiteLLM access and does not manage LiteLLM teams, budgets, keys, RBAC, or user sessions.

Controller operator auth and LiteLLM end-user auth are separate Authentik OIDC clients. The Controller stores operator ownership for Agent management only; LiteLLM owns end-user login and access control. In MVP, available models are visible according to LiteLLM's normal default access rules, not filtered by Agent owner.
