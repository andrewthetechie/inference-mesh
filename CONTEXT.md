# Context: inference-mesh

A glossary of the domain language for inference-mesh. This file is a glossary, not a
spec — it defines what words mean, not how things are built.

> **MVP deferrals (ADR-0006).** These definitions describe the *target* system. The MVP
> defers several of them: **Authentik/OIDC** and the `ri_live_` **API token** lifecycle are
> replaced by a flat-file token that only scopes [[#Contributor]] identity; the **Auth
> service** / forward-auth and consumer-side request auth are deferred (requests route
> unauthenticated); the **Metering proxy** runs routing-only with **no metering**; and the
> **Ledger** is not written. The words still mean what's below — see ADR-0006 for what MVP
> actually ships.

## Glossary

### Contributor

A member of the collective who owns and registers inference hardware with the mesh.
Identified by a globally unique username issued by the auth provider (e.g. `aherrington`,
`jriley`). The Contributor is the first segment of an endpoint URL
(`…/{contributor}/{host}/{backend}/`).

A Contributor is a *provider* of compute. The same person may also be a [[#Consumer]].

### Consumer

The authenticated identity making an inference request through the mesh. May be a human
(via OIDC) or a headless agent/CI system (via API token). A Consumer is distinct from a
[[#Contributor]]: in attribution, one member's hardware (Contributor) serves requests on
behalf of another member or automation (Consumer).

### API token

A long-lived credential (`ri_live_…`) used by headless [[#Consumer]]s — agents, CI,
scripts. Issued and stored (hashed) by the control plane, not by the identity provider.
Rotatable and revocable. Each token is attributed to a Consumer and carries exactly one
[[#Project]] string, set at creation time.

### Project

A free-form, arbitrary string bound to an [[#API token]] at creation time (e.g.
`agent-loop`). One Project per token; immutable per request. Recorded verbatim on every
metric record for the Consumer's own bookkeeping. It is **self-declared and unverified** —
useful for grouping a Consumer's own usage, not authoritative for cross-member disputes.
Contributor-side attribution stays trustworthy because it derives from the
[[#Route key]], not the client.

### Auth service

A small control-plane service that the [[#Ingress]] calls via forward-auth on every
request. It validates either an OIDC session/bearer (from the identity provider) or an
[[#API token]], and returns the resolved [[#Consumer]] identity and [[#Project]] as
trusted headers (e.g. `X-IM-Consumer`, `X-IM-Project`) consumed downstream by the
[[#Metering proxy]]. The identity provider (Authentik) handles human OIDC login only.

### Host

A single machine a Contributor registers (`strix`, `4090box`, `mbp`). A Host name is
unique *within* a Contributor, not globally. One Contributor may register multiple Hosts.

### Backend

A named inference-server *instance* running on a [[#Host]]. The third segment of an
endpoint URL is the Backend's **name**, chosen by the Contributor at registration and
unique within the Host (e.g. `llamacpp-7b`, `llamacpp-70b`, or simply `llamacpp` when
there's only one). A single Host may run several Backends, including several of the same
type. Each Backend serves **a single model at a time**, declared by the Contributor at
registration (see [[#Model]]). The canonical word for this concept — "engine" and
"service" from early drafts are retired in favor of **Backend**.

### Backend type

Which inference software a [[#Backend]] runs. MVP set: **`llamacpp` and `vllm` only**
(Ollama and LM Studio are out of MVP scope). Recorded as metadata on the Backend, separate
from its routing name, and preserved for future contribution-weighting. Not part of the
[[#Route key]]. Determines which read-only response parser the [[#Metering proxy]] uses to
extract token usage.

### Model

The single model a [[#Backend]] instance currently serves, **declared by the Contributor
at registration** and stored on the Backend in the [[#Registry]]. Authoritative (not
scraped from responses) and recorded on every [[#Ledger]] row for that Backend. Contrast
with token counts, which are inherently per-request and *are* extracted from the response
stream.

### Route key

The triple `(contributor, host, backend)` that uniquely identifies one inference endpoint
across the entire mesh. Maps to a stable URL `…/{contributor}/{host}/{backend}/` on the
[[#Ingress]] and, behind it, to a `host:port` on the Contributor's machine reachable over
the overlay network.

### Ingress

The public, dual-homed edge: a public HTTPS endpoint that is also a participant in the
overlay network. Terminates TLS, routes by URL, and enforces authentication. Implemented
with Traefik. Does **not** inspect request/response bodies. (See ADR-0001.)

### Metering proxy

A Rust service sitting between the [[#Ingress]] and the overlay network. It parses the
request path into a [[#Route key]], **strips the `/{contributor}/{host}/{backend}` prefix**
so the Backend receives its API at root (e.g. `/v1/chat/completions`), resolves the route
to a mesh address, forwards bytes **unmodified**, *observes* the response stream to extract
backend-reported token usage and timing, and writes one [[#Ledger]] row attributed to the
[[#Consumer]] and target [[#Backend]]. "Transparent" applies to request/response **bodies**
— path rewriting is routing, not transformation. The proxy never rewrites bodies, and for
MVP does not rewrite response `Location`/redirect headers (a documented limitation).
(See ADR-0001.)

### Worker agent

A single Rust binary a [[#Contributor]] runs on a [[#Host]]. It does three jobs in one:

1. **auth** — the Contributor authenticates through the agent (OIDC device-code flow
   against the identity provider) to prove their identity; registrations are made under it.
2. **connect** — the agent owns the NetBird lifecycle and joins the overlay mesh.
3. **proxy** — the agent listens on the overlay interface and forwards requests to local
   [[#Backend]]s on loopback, so backends never bind anything but `localhost`. This is a
   dumb byte-forwarder: it does **not** meter requests.

It also registers the Host's Backends with the [[#Registry]], sends heartbeats, and
reports health/infrastructure metrics. Per-request token accounting is **never** done
agent-side — the central [[#Metering proxy]] is the sole meter (see ADR-0001). Agent-side
request monitoring is a possible later addition, explicitly out of MVP scope.

### Ledger

The authoritative record of usage: one PostgreSQL row per request, written by the
[[#Metering proxy]], carrying full attribution (`consumer, project, contributor, host,
backend, model, tokens, latency, success, streamed, timestamp`) plus metadata reserved for
future contribution-weighting. All attribution/accounting queries run against the Ledger in
SQL. Prometheus/Grafana cover operational dashboards only; they are not the Ledger.
(See ADR-0003.)

### Registry

The control-plane service of record for which [[#Route key]]s currently exist, each one's
overlay address, [[#Health]], declared [[#Model]], and last heartbeat. It only accepts
registrations for the Contributor the [[#Worker agent]] authenticated as. Entries expire by
TTL when heartbeats stop. The [[#Metering proxy]] reads the Registry to resolve routes.

### Control plane

The single Rust binary that bundles the [[#Registry]], the [[#Auth service]], and
[[#API token]] issuance/rotation/revocation, backed by Postgres. It owns the database
schema; the [[#Metering proxy]] reads routes by querying the Control plane's API, not the
database directly. The system's own binaries are three: `agent` ([[#Worker agent]]),
`control-plane`, and `metering-proxy`, in one Cargo workspace with a shared `common` crate.
External deployed components (Traefik, Authentik, NetBird management, Postgres, Prometheus,
Grafana) are configured, not built.

### Health

Whether a [[#Backend]] is currently **servable**. A Backend is servable only when *both*
its [[#Worker agent]] is heartbeating *and* the agent's active probe of that local Backend
passes. The two failure modes are independent — "agent up, backend crashed" marks that one
Backend unservable while other Backends on the [[#Host]] stay up. The [[#Metering proxy]]
returns 503 for a Route that is not currently servable.
