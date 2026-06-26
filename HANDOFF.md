# Handoff — LLM Mesh Router

**Date**: 2026-06-23  
**Workspace**: `/Users/aherrington/Documents/code/proof-of-concept/llm-router`  
**Status**: Design complete, no code written yet. Ready to begin implementation.

---

## What Was Done This Session

A full architecture design and PRD were produced through a structured interview. No code exists yet — the workspace contains only design documents.

**Artifacts produced (all in workspace):**

| Path | Contents |
|---|---|
| `CONTEXT.md` | Domain glossary. Source of truth for all term definitions. |
| `ARCH.md` | Full architecture summary: components, traffic paths, auth flows, startup sequence, TOML shape, SQLite schema outline, infrastructure layout. |
| `docs/prd/001-mvp-mesh.md` | Full PRD: problem statement, 26 user stories, implementation decisions, 6 test seams, out-of-scope list, operational notes. |

**Read these three files before doing anything else.**

---

## System in One Paragraph

A WireGuard mesh (NetBird, self-hosted) connects remote inference hosts to a central server. A Rust Agent binary runs on each remote host (or k8s pod) and acts as a Mesh Gateway: it joins the mesh and reverse-proxies traffic from LiteLLM to local inference providers (Ollama, vLLM, llama.cpp, etc.) reachable over the LAN. A Rust Controller service on the central server handles Agent lifecycle: it validates Authentik JWTs during bootstrap, provisions NetBird Setup Keys, registers models with LiteLLM via `/model/new`, tracks heartbeats, and calls `/model/delete` when Agents go offline. End users interact only with LiteLLM, authenticated via Authentik SSO.

---

## Key Design Decisions (quick reference)

- **No load balancing** — each Agent has a unique Provider Name; users target a specific host by name.
- **No auto model discovery** — operators declare models in a TOML config file.
- **Controller is not in the inference hot path** — LiteLLM connects directly to the Agent's mesh IP via `api_base`.
- **Split interface** — Controller has a public HTTPS `/provision` endpoint (Bootstrap only) and a mesh-bound HTTP server for all ongoing Agent communication.
- **Agent Credential** is an opaque token issued by the Controller, stored in a separate credential file (not in TOML). Compatible with k8s Secrets.
- **SQLite** for Controller persistence (agent identity → LiteLLM model IDs mapping).
- **`netbird-embed-rs`** constraint: only one Go runtime per process. Agent embeds it; Controller does not.
- **macOS + Linux** only.

---

## Context folder

`/Users/aherrington/Documents/code/proof-of-concept/llm-router/context/` contains:
- `litellm/` — full LiteLLM source. Key files already explored: `litellm/proxy/management_endpoints/model_management_endpoints.py` (`/model/new`, `/model/delete`), `litellm/proxy/auth/handle_jwt.py` (OIDC/JWKS validation), `litellm/proxy/health_check_utils/shared_health_check_manager.py`.
- `netbird-embed-rs/` — Rust bindings for NetBird's embed API. Key: `start_reverse_proxy(port, addr)` for TCP port-forwarding over the mesh, `start()` / `status()` / `peers()` for mesh lifecycle.

---

## Suggested Next Steps

The most logical next session is to begin implementation. Suggested order:

1. **Scaffold the Rust workspace** — two crates: `agent` and `controller`, plus shared `common` crate for types (registration payload, heartbeat, Agent Credential format, TOML config structs).
2. **TOML config parsing** — implement and test the Agent config structs first (easiest, no external deps).
3. **Controller `/provision` endpoint** — Authentik JWT validation + NetBird Setup Key creation + Agent Credential issuance. This is the critical path for everything else.
4. **Agent Bootstrap flow** — Device Flow against Authentik, call `/provision`, persist credential.
5. **Agent mesh join + reverse proxy setup** — `netbird-embed-rs` integration, `start_reverse_proxy` per provider.
6. **Controller `/register`, `/heartbeat`, `/deregister`** — SQLite schema, LiteLLM API calls.
7. **Controller heartbeat monitor** — background task, configurable timeout, `/model/delete` on expiry.

---

## Suggested Skills

For the next session, the following skills are relevant:

- **`prototype`** (`/Users/aherrington/.claude/skills/prototype/SKILL.md`) — useful if the next agent wants to spike on the `netbird-embed-rs` integration or the Authentik Device Flow before committing to the full implementation.
- **`tdd`** (`/Users/aherrington/.claude/skills/tdd/SKILL.md`) — the PRD defines 6 concrete test seams; TDD is the right approach here.
- **`issue-decomposer`** (`/Users/aherrington/.claude/skills/issue-decomposer/SKILL.md`) — the PRD could be decomposed into individual implementation tickets if the team wants to track work in an issue tracker.
- **`grill-with-docs`** (`/Users/aherrington/.agents/skills/grill-with-docs/SKILL.md`) — if any design questions resurface during implementation, this skill can be re-invoked against specific open questions.

---

## Open Questions (not blocking, but noted)

- **Model name separator** — `alice-workstation/ollama/llama3` uses `/`. Confirm this is handled cleanly by LiteLLM's router as a model name string. May need URL encoding or an alternative separator.
- **Heartbeat defaults** — interval 30s, timeout 5 minutes are proposed in ARCH.md. Not yet validated against real NetBird reconnect times.
- **Agent Credential format** — opaque token (random bytes, stored hashed in SQLite) vs signed JWT. Opaque is simpler; JWT would allow stateless validation in future. Not yet decided.
- **LiteLLM `store_model_in_db`** — must be `true` in LiteLLM config for `/model/new` to persist. The Controller should check this is enabled and return a clear error if not.
