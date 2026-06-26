# LLM Mesh Router — Glossary

## Terms

### Agent
A Rust single-binary process that runs on a remote host (bare metal, VM, or k8s pod). Embeds a NetBird WireGuard node via `netbird-embed-rs`, joins the Mesh, and makes local inference Providers accessible to LiteLLM over the Mesh. The Agent is a Mesh Gateway; it may reach Providers on localhost, over a LAN, or over a k8s cluster network.

### Agent Name
A globally unique, human-chosen identifier for one Agent instance in a deployment. Agent Names are lowercase slug labels reserved by the Controller for authenticated operators, and the Agent Name is used as the first segment of each Published Model Name.

### Agent Credential
A long-lived credential issued by the Controller for one Agent Name. Used by the Agent to authenticate Controller API calls and stored as a k8s Secret for automated deployments. Never used directly with LiteLLM or NetBird.
_Avoid_: Authentik token, OIDC token

### Bootstrap
The sequence by which an Agent becomes authorized and joins the Mesh. An operator authenticates through Authentik, creates an Agent Token for an Agent Name, and the Agent later uses that token to enroll with the Controller and receive a Setup Key.

### Agent Token
A long-lived Agent Credential created after an operator authenticates through Authentik and reserves an Agent Name. An Agent Token is bound to one Agent Name and is used for headless Agent deployments such as k8s, where the Agent cannot complete an interactive browser login.
_Avoid_: API token, Authentik token

### Central Stack
The deployment boundary containing the Controller, LiteLLM, LiteLLM Postgres, LiteLLM Redis, and the self-hosted NetBird management server. These components may be co-located for MVP simplicity. The Controller public HTTPS endpoint and LiteLLM UI/API are exposed to operators and end users; mesh control traffic uses the Controller's Mesh interface after Agent enrollment.
_Avoid_: head server

### Controller
A Rust service running in the Central Stack. Owns all provisioning and lifecycle logic for Agents. Exposes two interfaces: a public HTTPS endpoint for Bootstrap, and a Mesh address for ongoing Agent communication (heartbeats, model registration/deregistration). Calls LiteLLM's `/model/new` and `/model/delete` using its own admin credential. Calls the NetBird management API to create Setup Keys. Persists state in SQLite. Never in the hot path for inference traffic.

### Heartbeat
A periodic signal sent by an Agent to the Controller's Mesh address to indicate liveness. The Controller tracks the last heartbeat timestamp per Agent in SQLite. When an Agent misses heartbeats beyond a configurable timeout, the Controller calls LiteLLM `/model/delete` for all models registered by that Agent and marks the Agent offline.

### Mesh
The NetBird WireGuard overlay network. All Agents and the Controller's mesh interface participate as peers. Provides the secure transport for inference traffic (LiteLLM to Agent) and Controller control-plane traffic (heartbeats, registration). Self-hosted NetBird management runs in the Central Stack.

### Mesh Gateway
The role the Agent plays: a bridge between the Mesh and one or more Providers reachable over the local network. For each configured Provider, the Agent calls `start_reverse_proxy(mesh_port, provider_addr)` to expose that Provider at `<agent-mesh-ip>:<mesh_port>` on the Mesh.

### Provider
A named upstream inference service (Ollama, vLLM, llama.cpp server, or any OpenAI/Anthropic-compatible HTTP API) that an Agent makes accessible via the Mesh. A Provider has a lowercase slug label, a base URL, and is unique within its Agent; it may be reachable over localhost, a LAN, or a k8s cluster network.

### Provider Health
Whether a Provider is currently reachable from its Agent. Provider Health is independent from Agent liveness: one Agent may be heartbeating while only some of its Providers are available.

### LiteLLM Adapter
The LiteLLM provider prefix used to translate a Provider's declared model string into the `litellm_params.model` value registered with LiteLLM. The default LiteLLM Adapter is `openai` for OpenAI-compatible Providers.

### Published Model Name
The LiteLLM-facing name for one declared model served by one Provider on one Agent. It uses the pattern `<agent-name>/<provider-name>/<model>`, for example `alice-workstation/ollama/llama3`; model strings may use provider-native names but must not contain `/`.

### Model Availability
Whether a Published Model Name should be visible and callable through LiteLLM. The Controller is authoritative for Model Availability: it creates LiteLLM models when Agents register active, healthy Providers and deletes them when Agents deregister, stop heartbeating, or report Provider Health as unhealthy.

### Provider Plan
The Controller-approved set of mesh port assignments for an Agent's configured Providers. A Provider Plan exists before the Agent exposes Providers on the Mesh and before LiteLLM models are registered.

### Setup Key
A NetBird provisioning token created by the Controller via the NetBird management API during Agent enrollment. The Agent uses it to join the Mesh via `netbird-embed-rs`; Setup Keys are single-use and short-lived, while the resulting NetBird peer is persistent.

### Registration
The process by which an Agent reports the Providers it successfully exposed on the Mesh after receiving a Provider Plan. The Controller calls LiteLLM `/model/new` for each Published Model Name only after Registration confirms the corresponding Provider is active.

### Split Interface
The Controller's two-network design. The public HTTPS interface handles operator authentication, Agent Token management, and Agent enrollment before mesh join; the Mesh interface handles Provider Plans, Registration, Heartbeats, and deregistration after mesh join.
