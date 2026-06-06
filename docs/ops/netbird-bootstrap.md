# NetBird Bootstrap — One-Time Key Provisioning Runbook

This runbook covers the one-time, deploy-time provisioning of the two NetBird
credentials the central stack requires:

1. A **Personal Access Token (PAT)** for the NetBird management API, consumed by
   the **control-plane** to mint ephemeral setup keys for contributor agents.
2. A **long-lived, non-ephemeral, single-peer setup key** for the central
   **metering-proxy**, so it can join the mesh as a persistent peer.

> **Secrets custody:** All secret values below must be stored in your secrets
> manager or `.env` file. Never commit them to the repository. See
> [PRD-006 — Secrets](../prd/006-deployment-infrastructure.md#secrets) for the
> custody policy.

---

## Prerequisites

- `docker compose up` has started the NetBird stack
  (`compose.netbird.yml`): `zitadel`, `management`, `signal`, `dashboard`, `coturn`.
- The Zitadel instance is reachable at `https://${ZITADEL_EXTERNAL_DOMAIN}`.
- You have the Zitadel admin credentials (`admin` / `${ZITADEL_ADMIN_PASSWORD}`).

---

## Step 1 — Create a Zitadel Service User and Generate a PAT

The control-plane authenticates to the NetBird management API with a PAT issued
by Zitadel (the NB-IDP).

1. Open the Zitadel UI at `https://${ZITADEL_EXTERNAL_DOMAIN}/ui/login` and log in
   as `admin@first-instance.<ZITADEL_EXTERNAL_DOMAIN>` with the password from
   `${ZITADEL_ADMIN_PASSWORD}`.

2. Navigate to **Settings** → **Clients** → **Create Client**.

3. Fill in the client:
   - **Machine-to-Machine** (service user) — select the "Private Key" or "JWT"
     authentication method, or use Zitadel's **Personal Access Tokens** feature
     if available in your version.
   - **Client Name:** `inference-mesh-control-plane`
   - **Scopes:** grant the minimum scopes required for the NetBird management API
     (`openid`, `profile`, `email`, and any NetBird-specific scopes).
   - Save the client and note the **Client ID**.

4. Generate a **Personal Access Token (PAT)** for this service user:
   - If using Zitadel PATs: go to your user profile → **Personal Access Tokens** →
     **Generate Token**, scope it for the NetBird management API audience
     (`${NETBIRD_AUTH_CLIENT_ID}`), and copy the token value.
   - If using a client secret flow: note the **Client Secret**.

5. Copy the PAT value — you will set it as `IM_NETBIRD_TOKEN` below.

---

## Step 2 — Configure Control-Plane Env Vars

The control-plane reads these environment variables
(`crates/control-plane/src/main.rs`):

| Env var             | Value                                          |
|---------------------|-------------------------------------------------|
| `IM_NETBIRD_API_URL`  | Base URL of the NetBird management API. In the compose stack this resolves to `http://management:80` (the `management` service on the `im-internal` network). For external access use the public management endpoint. |
| `IM_NETBIRD_TOKEN`    | The PAT generated in Step 1.                    |
| `IM_NETBIRD_GROUP`    | *(Optional)* NetBird group name to auto-tag enrolled peers with. E.g. `inference-mesh-contributors`. |

Set these in your `.env` file or docker-compose environment for the
`control-plane` service. The compose file already wires them through:

```yaml
# docker-compose.yml — control-plane service
environment:
  IM_NETBIRD_API_URL: ${IM_NETBIRD_API_URL:-}
  IM_NETBIRD_TOKEN: ${IM_NETBIRD_TOKEN:-}
  IM_NETBIRD_GROUP: ${IM_NETBIRD_GROUP:-}
```

The broker calls `POST {IM_NETBIRD_API_URL}/api/setup-keys` with the header
`Authorization: Token {IM_NETBIRD_TOKEN}` (see `crates/control-plane/src/netbird/broker.rs`).

If any of `IM_NETBIRD_API_URL`, `IM_NETBIRD_TOKEN`, or `IM_NETBIRD_GROUP` is
missing at startup, the control-plane logs:

```
NetBird config incomplete — /enroll will return 503
```

and the `/enroll` endpoint will return HTTP 503 Service Unavailable.

---

## Step 3 — Generate the Metering-Proxy Setup Key

The metering-proxy joins the NetBird mesh as a **statically-provisioned,
long-lived (non-ephemeral) peer**. It is **not** enrolled via the control-plane's
`/enroll` broker (that path is for contributor agents only). Instead, the
operator generates a setup key once and injects it as a secret.

1. Open the NetBird Dashboard at `http://localhost:${NETBIRD_DASHBOARD_PORT:-5000}`
   (or the public dashboard URL) and log in with your Zitadel credentials.

2. Navigate to **Settings** → **Access Grants** (or **Setup Keys**).

3. Create a new setup key with these properties:
   - **Name:** `metering-proxy` (or similar identifier)
   - **Type:** `long-lived` (or equivalent — the key must NOT be `one-off`)
   - **Ephemeral:** **false** (the peer must persist across restarts)
   - **Usage limit:** `1` (single-peer — only the metering-proxy should use it)
   - **Auto groups:** *(optional)* assign to a group for policy routing

4. Copy the generated setup key value — you will inject it below.

### Inject the Setup Key

The metering-proxy reads the setup key from `metering-proxy.toml` or the
`IM_NETBIRD_SETUP_KEY` environment variable
(`crates/metering-proxy/src/config.rs`):

**Option A — TOML file** (`metering-proxy.toml`):
```toml
netbird_setup_key = "<YOUR_SETUP_KEY_HERE>"
```

**Option B — Environment variable** (recommended for secrets):
```bash
# .env
IM_NETBIRD_SETUP_KEY=<YOUR_SETUP_KEY_HERE>
```

The compose file already wires `IM_NETBIRD_SETUP_KEY` through:

```yaml
# docker-compose.yml — metering-proxy service
environment:
  IM_NETBIRD_SETUP_KEY: ${IM_NETBIRD_SETUP_KEY}
  IM_NETBIRD_MANAGEMENT_URL: ${IM_NETBIRD_MANAGEMENT_URL}
```

Set `IM_NETBIRD_MANAGEMENT_URL` to the management API endpoint
(e.g. `http://management:80` within compose, or the public URL).

---

## Step 4 — Verification

### 4a. Control-plane `/enroll` returns a key (not 503)

Restart the `control-plane` service with the env vars set, then call:

```bash
curl -s -o /dev/null -w "%{http_code}" \
  -X POST http://localhost:8080/enroll \
  -H "Authorization: Bearer <VALID_TOKEN>"
```

**Expected:** HTTP `200` with a JSON body containing `{"setup_key": "..."}`.

If you see HTTP `503`, the control-plane could not initialize the NetBird
broker. Check the logs for `NetBird config incomplete — /enroll will return 503`
and verify all three env vars (`IM_NETBIRD_API_URL`, `IM_NETBIRD_TOKEN`,
`IM_NETBIRD_GROUP`) are set.

### 4b. Metering-proxy logs mesh connection

Restart the `metering-proxy` service with the setup key injected, then check
its logs:

```bash
docker compose logs metering-proxy | grep "connected to NetBird mesh"
```

**Expected output** (JSON log line):
```json
{"level":"INFO","msg":"connected to NetBird mesh","mesh_ip":"100.x.x.x"}
```

The presence of a `mesh_ip` field confirms the proxy has joined the mesh and
received a NetBird-assigned IP address. If this log line is absent, check for
`failed to connect to NetBird mesh` in the logs and verify the setup key and
management URL.
