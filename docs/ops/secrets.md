# Secrets Custody & Injection

This document enumerates every high-privilege secret required by the MVP stack, its sole
authorized consumer, and how it is injected at deploy time.

## Injection mechanism

All secrets are injected via a `.env` file or secret files placed alongside
`docker-compose.yml`. These files are **gitignored** (`.env`, `tokens.toml`,
`metering-proxy.toml`, `netbird/management.json`, `netbird/zitadel/masterkey`) and must
never be committed to VCS.

```bash
# Typical deploy-time setup
cp .env.example .env
# Edit .env with actual values
cp metering-proxy.toml.example metering-proxy.toml
# Edit metering-proxy.toml
# Create tokens.toml (see docs/ops/tokens.md)
# Generate Zitadel masterkey: head -c 32 /dev/urandom | sha256sum | cut -d' ' -f1 > netbird/zitadel/masterkey
docker compose up --build
```

Docker Compose reads `.env` automatically and substitutes `${VAR}` references in service
`environment:` blocks.

## Secret inventory

| Secret | Env var / file | Authorized consumer | Injected via |
|--------|----------------|---------------------|--------------|
| NetBird management PAT | `IM_NETBIRD_TOKEN` | **control-plane** only | `.env` |
| Central proxy NetBird setup key | `IM_NETBIRD_SETUP_KEY` | **metering-proxy** only | `.env` → `metering-proxy.toml` |
| Flat-file token store | `tokens.toml` | **control-plane** only | Volume mount `:ro`, mode `0600` |
| Postgres credentials | `POSTGRES_USER`, `POSTGRES_PASSWORD` | **postgres** only | `.env` / compose `environment:` |
| ACME email | `ACME_EMAIL` | **traefik** only | `.env` |
| ACME account keys | `acme.json` (volume `im_traefik_acme`) | **traefik** only | Named volume |
| Zitadel masterkey | `ZITADEL_MASTERKEY` | **zitadel** only | `.env` (file `netbird/zitadel/masterkey`) |
| Zitadel admin password | `ZITADEL_ADMIN_PASSWORD` | **zitadel** (init only) | `.env` |
| TURN shared secret | `TURN_SHARED_SECRET` | **mgmt_init**, **turn_init** (rendered to config) | `.env` |
| NetBird OIDC client IDs/secrets | `NETBIRD_AUTH_CLIENT_ID`, `NETBIRD_IDP_MGMT_CLIENT_ID`, `NETBIRD_IDP_MGMT_CLIENT_SECRET`, `NETBIRD_AUTH_CLIENT_ID_CLI` | **mgmt_init** (rendered to `management.json`) | `.env` |

### NetBird management PAT (`IM_NETBIRD_TOKEN`)

This is the highest-privilege secret: it allows creating setup keys, managing peers, and
modifying routes on the NetBird management server.

- **Consumer:** `control-plane` service (`docker-compose.yml`, `environment:` block).
- **Must NOT reach:** `metering-proxy`, `traefik`, or any other service.

The compose file passes `IM_NETBIRD_TOKEN` exclusively to the `control-plane` service. The
`metering-proxy` service does not receive this variable.

#### Verification

After the stack is running, confirm the token is absent from the metering-proxy environment:

```bash
docker compose exec metering-proxy env | grep -c IM_NETBIRD_TOKEN
```

Expected output: `0`. Any non-zero result indicates a misconfiguration that must be fixed
before deploying.

### Central proxy setup key (`IM_NETBIRD_SETUP_KEY`)

A long-lived setup key that provisions the metering-proxy as a static, non-ephemeral NetBird
peer. Generated once by the operator via the NetBird management API or dashboard, then
injected at deploy time.

- **Consumer:** `metering-proxy` only.
- **Not passed to:** `control-plane` or any other service.

### Flat-file token store (`tokens.toml`)

Maps bearer tokens to Contributor handles. See [`docs/ops/tokens.md`](tokens.md) for schema
and lifecycle.

- **Consumer:** `control-plane` only.
- **Mount:** `./tokens.toml:/app/tokens.toml:ro`
- **Permissions:** `chmod 0600 tokens.toml`

### Postgres credentials

`POSTGRES_USER` and `POSTGRES_PASSWORD` are set in the `postgres` service `environment:`
block. The default values (`postgres`/`postgres`) are suitable for local development only.

> **WARNING:** For any non-local deployment, set `POSTGRES_USER`,
> `POSTGRES_PASSWORD`, and `DATABASE_URL` to strong, unique values in your
> `.env` file. All three variables use `${VAR:-default}` substitution in
> `docker-compose.yml`, so `.env` values override the defaults.

### ACME account (`acme.json`)

Traefik stores Let's Encrypt account keys and certificates in the named volume
`im_traefik_acme` at `/etc/traefik/acme/acme.json` inside the container. This volume is
mounted only on the `traefik` service.

### Zitadel masterkey

A 256-bit key used by Zitadel to encrypt sensitive data at rest. Generated once and stored
in `netbird/zitadel/masterkey` (gitignored).

```bash
head -c 32 /dev/urandom | sha256sum | cut -d' ' -f1 > netbird/zitadel/masterkey
```

### TURN shared secret (`TURN_SHARED_SECRET`)

Shared between the NetBird management server and coturn for TURN authentication. Rendered
into `turnserver.conf` by the `turn_init` one-shot service and into `management.json` by
`mgmt_init`.

## DNS / TLS

To obtain a valid Let's Encrypt certificate, point a DNS A record at the central server's
public IP and configure the Traefik hostname:

1. Create an A record: `remoteinf.company.tld` → `<central-server-public-IP>`
2. Replace the placeholder hostname `remoteinf.company.tld` in `docker-compose.yml`'s
   Traefik labels (`traefik.http.routers.metering-proxy.rule`) with your actual domain.
3. Set `ACME_EMAIL` in `.env` to a valid contact email for Let's Encrypt notifications.

Traefik is configured for HTTP-01 challenge validation. Ports 80 and 443 must be reachable
from the internet for the initial certificate issuance.
