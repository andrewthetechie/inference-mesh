# LLM Mesh Router — Architecture

## Overview

A system that allows remote inference hosts to join a WireGuard mesh network and expose their models through a central LiteLLM proxy. Users interact with LiteLLM and select specific inference hosts by name. A Rust Agent acts as a Mesh Gateway, bridging the mesh to local inference providers reachable over the LAN or cluster network.

---

## Central Server

Single host co-locating three services:

| Service | Role |
|---|---|
| NetBird management server (self-hosted) | Mesh identity and peer coordination |
| LiteLLM proxy (Python) | User-facing LLM API and UI |
| Controller (Rust + SQLite) | Agent lifecycle, provisioning, model registration |

All three communicate over localhost.

---

## Components

### Agent

- Rust single binary, macOS and Linux
- Embeds a NetBird WireGuard node via `netbird-embed-rs`
- Runs on a remote host (bare metal, VM, or k8s pod)
- Does **not** need to run on the same host as inference providers — reaches them over LAN or cluster network
- Configured via a TOML file listing providers and models
- Credential stored in a separate file (path set in TOML or env var); compatible with k8s Secrets

### Controller

- Rust service, SQLite persistence
- Two network interfaces:
  - **Public HTTPS** — Bootstrap only (`/provision` endpoint)
  - **Mesh address HTTP** — Registration, Heartbeats, Deregistration
- Calls LiteLLM management API (`/model/new`, `/model/delete`) using its own admin credential
- Calls NetBird management API to create Setup Keys
- Never in the inference traffic path

### LiteLLM

- Standard deployment with Postgres and Redis
- Models registered dynamically by the Controller via `/model/new`
- Background health checks probe each registered `api_base`; failed deployments enter cooldown
- User auth via Authentik SSO (OAuth2, `GENERIC_CLIENT_*` env config)
- Users select a specific inference host by its Provider Name prefix (e.g. `alice-workstation/llama3`)

---

## Agent Startup Sequence

```
1. Load TOML config + credential file
2. If no credential → Bootstrap:
     a. OAuth2 Device Flow against Authentik (user approves in browser)
     b. POST /provision (public HTTPS) with Authentik token
     c. Controller validates token, creates NetBird Setup Key, issues Agent Credential
     d. Agent stores Agent Credential and Setup Key
3. Start netbird-embed-rs client, join mesh using Setup Key
4. Wait for mesh connection, query client.status() for own mesh IP
5. For each Provider in TOML:
     start_reverse_proxy(auto_port, "provider_addr:port") → get assigned mesh port
     (operator may pin a port in TOML to override auto-assignment)
6. POST /register to Controller mesh address:
     { mesh_ip, providers: [{ name, mesh_port, models: [...] }] }
7. Controller calls LiteLLM /model/new per model, stores model IDs in SQLite
8. Agent begins Heartbeat loop (periodic POST /heartbeat to Controller mesh address)
```

---

## Inference Traffic Path

```
User → LiteLLM UI/API
         ↓
     LiteLLM proxy
         ↓  (api_base = http://<agent-mesh-ip>:<mesh-port>)
     WireGuard mesh
         ↓
     Agent (start_reverse_proxy port forward)
         ↓  (LAN or cluster network)
     Inference provider (Ollama, vLLM, llama.cpp, etc.)
```

The Controller is **not** in this path. LiteLLM connects directly to the Agent's mesh address.

---

## Model Naming

Each Agent has a unique **Provider Name** configured in TOML (e.g. `alice-workstation`, `gpu-cluster-a`). Models are registered in LiteLLM as `<provider-name>/<model>` (e.g. `alice-workstation/llama3`).

There is no load balancing. Users route to a specific host by selecting its Provider Name. No two Agents share a Provider Name.

---

## Deregistration

| Scenario | Mechanism |
|---|---|
| Graceful shutdown | Agent calls `/deregister` on Controller mesh address → Controller calls LiteLLM `/model/delete` |
| Crash / network partition | Controller heartbeat monitor detects timeout → Controller calls LiteLLM `/model/delete` for all model IDs stored against that Agent in SQLite |
| Defense-in-depth | LiteLLM background health checks put unreachable `api_base` entries into cooldown independently |

---

## Authentication

### End users
LiteLLM UI + Authentik SSO. Standard OAuth2 flow via `GENERIC_CLIENT_ID` / `GENERIC_CLIENT_SECRET` / authorization endpoint env vars pointing at Authentik.

### Agents (human-owned)
OAuth2 Device Flow against Authentik on first run. Agent Credential issued by Controller and stored in a local credential file.

### Agents (k8s / automated)
```bash
agent auth                           # device flow, approves once in browser
agent credential export > cred.json  # exports Agent Credential
kubectl create secret generic llm-agent-cred --from-file=credential=./cred.json
```
Pod mounts the Secret at the credential path. Agent uses it headlessly on every start.

### Controller → LiteLLM
Controller holds LiteLLM admin credential (env var). Calls management API over localhost.

### Controller → NetBird
Controller holds a NetBird service account PAT (env var). Calls NetBird management API over localhost to create Setup Keys on demand.

---

## TOML Config Shape

```toml
provider_name = "alice-workstation"
credential_path = "/etc/agent/cred"   # or set via AGENT_CREDENTIAL_PATH env var

[controller]
provision_url = "https://controller.example.com"   # public HTTPS, Bootstrap only
mesh_address  = "http://100.64.0.1:7700"            # mesh address, post-Bootstrap

[[provider]]
name    = "ollama"
address = "10.10.0.29:11434"
# mesh_port = 11434   # optional pin; auto-assigned if omitted
models  = ["llama3", "mistral", "codellama"]

[[provider]]
name    = "vllm-a"
address = "10.10.0.29:8000"
models  = ["llama3-70b"]

[[provider]]
name    = "vllm-b"
address = "10.10.0.30:8000"
models  = ["mixtral-8x7b"]
```

Models are registered in LiteLLM as `alice-workstation/ollama/llama3`, or with a flatter scheme `alice-workstation-llama3` — exact separator TBD during implementation.

---

## Controller SQLite Schema (outline)

| Table | Key columns |
|---|---|
| `agents` | `id`, `provider_name`, `credential_hash`, `mesh_ip`, `last_heartbeat`, `status` |
| `registrations` | `id`, `agent_id`, `provider_name`, `model_name`, `litellm_model_id`, `mesh_port` |

On deregistration (graceful or timeout), Controller looks up all `registrations` rows for the agent and calls LiteLLM `/model/delete` for each `litellm_model_id`.

---

## Infrastructure Layout

```
Central Server
├── netbird-management  (self-hosted, :443 or :33073)
├── litellm             (Python, :4000)
│     └── postgres + redis (dependencies)
└── controller          (Rust, :8443 public HTTPS + mesh HTTP)
      └── controller.db  (SQLite)

Remote hosts (any number)
└── agent               (Rust binary, mesh peer)
      ├── netbird-embed-rs node (WireGuard)
      └── start_reverse_proxy → local inference providers
```
