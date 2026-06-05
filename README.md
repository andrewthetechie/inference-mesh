# inference-mesh

inference-mesh lets a small collective pool its inference hardware. Members run a single
agent on their own machines (consumer GPUs, workstations, Mac Studios); the mesh makes those
local backends reachable as stable, authenticated HTTPS endpoints — while the compute stays
on contributor-owned hardware and is never exposed to the public internet.

It is an internal production system for a trusted group, **not** a public SaaS.

## What it does

- **Stable endpoints** — every registered backend gets a durable URL,
  `https://<host>/{contributor}/{host}/{backend}/…`, with TLS at a central ingress.
- **Transparent pass-through** — requests proxy straight to the underlying backend
  (llama.cpp, vLLM). No OpenAI compatibility layer, no payload transformation; streaming,
  SSE, and WebSocket behavior are preserved. We read responses for metering but never rewrite
  them.
- **Auth** — humans via Authentik (OIDC); headless agents/CI via long-lived, revocable API
  tokens (`ri_live_…`).
- **Private overlay** — contributor machines join a self-hosted NetBird mesh (embedded in the
  agent); only the central ingress is public.
- **Usage & attribution** — every request is recorded in an authoritative PostgreSQL ledger
  (who consumed it, whose hardware served it, which model, how many tokens), so the
  collective can measure infrastructure contribution. Grafana provides operational and
  attribution dashboards.

## What it is not

Not a scheduler, model marketplace, load balancer, model-router, or multi-tenant public API.
Consumers explicitly choose the backend they call.

## Architecture (sketch)

```
client ─HTTPS─► Traefik (ingress, TLS, auth)
                  └─► metering-proxy (route + observe, Rust)
                        └─► NetBird mesh
                              └─► agent (per host, Rust)
                                    └─► local backend (llama.cpp / vLLM)
```

Three first-party Rust binaries — `agent`, `control-plane` (registry + identity + tokens),
and `metering-proxy` — plus self-hosted Traefik, Authentik, NetBird, PostgreSQL, Prometheus,
and Grafana.

## Documentation

- [`CONTEXT.md`](CONTEXT.md) — domain glossary (canonical terms).
- [`docs/adr/`](docs/adr/) — architecture decision records.
- [`docs/prd/`](docs/prd/) — MVP product requirements, one per workstream.
- [`docs/plans/path-to-mvp.md`](docs/plans/path-to-mvp.md) — implementation order.

## Local development

Start a local Postgres instance:

```bash
docker compose up -d postgres
```

Then run the control plane:

```bash
cargo run -p control-plane
```

The service uses `DATABASE_URL` from `.env.example`. Copy it to `.env` and adjust if needed.

> Status: pre-implementation. The architecture and MVP scope are defined; code has not been
> written yet.

### Run the Agent

Copy `agent.toml.example` to `agent.toml`, fill in your values, and run:

```bash
cargo run -p agent -- --config agent.toml.example
```

See [`agent.toml.example`](agent.toml.example) for the full configuration schema.
