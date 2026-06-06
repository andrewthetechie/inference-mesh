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

## Run the Agent

Copy `agent.toml.example` to `agent.toml`, fill in your values, and run:

```bash
cargo run -p agent -- --config agent.toml.example
```

See [`agent.toml.example`](agent.toml.example) for the full configuration schema.

## Deployment

- [`docs/ops/netbird-bootstrap.md`](docs/ops/netbird-bootstrap.md) — one-time runbook: mint the NetBird management PAT for the control-plane and the long-lived setup key for the metering-proxy.

### Full stack with docker-compose

```bash
# 1. Copy and configure environment variables
cp .env.example .env
# Edit .env with your values (ACME_EMAIL, NetBird keys, etc.)

# 2. Copy and configure metering-proxy
cp metering-proxy.toml.example metering-proxy.toml
# Edit metering-proxy.toml (or override via IM_* env vars in .env)

# 3. Create tokens.toml for control-plane (flat-file auth)
# See crates/control-plane/docs/ for the tokens.toml format

# 4. Update the Traefik hostname in docker-compose.yml
#    Replace remoteinf.company.tld with your domain

# 5. Start the stack
docker compose up --build
```

The stack includes:
- **Traefik** — TLS termination (Let's Encrypt) + HTTP→HTTPS redirect
- **metering-proxy** — routing proxy behind Traefik on port 8081
- **control-plane** — registry + identity on internal network only
- **Postgres** — route storage on internal network only

> **WARNING:** The public endpoint is **unauthenticated** for MVP. Restrict access
> via firewall rules, cloud security groups, or IP allowlists. Authentication
> (Authentik/OIDC) is planned for post-MVP.

### Local development (control-plane only)

Start a local Postgres instance:

```bash
docker compose up -d postgres
```

Then run the control plane:

```bash
cargo run -p control-plane
```

The service uses `DATABASE_URL` from `.env.example`. Copy it to `.env` and adjust if needed.
