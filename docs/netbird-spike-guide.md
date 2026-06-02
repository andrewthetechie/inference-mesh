# PRD-0007 Spike Replication Guide

How to replicate the `netbird-embed` v0.3.1 spike validation from scratch.

## Prerequisites

### Host machine (macOS-arm64 or Linux-x86_64)

- **Rust:** edition 2021, toolchain 1.85+
- **Go:** 1.25.x (1.26 breaks the crate's vendored gvisor build)
- **Docker:** 24+ with Compose v2
- **Python 3:** for config rendering
- **jq:** for JSON parsing in bootstrap scripts

### Remote Linux host (for cross-platform validation)

- Ubuntu 22.04+ x86_64
- Docker + Compose v2
- SSH access from the host machine

## 1. Clone and checkout

```bash
git clone https://github.com/andrewthetechie/inference-mesh.git
cd inference-mesh
git checkout prd-007
cd spikes/netbird-embed
```

## 2. Build the spike binaries

```bash
export GOROOT="$HOME/sdk/go-spike"  # or wherever Go 1.25 is installed
export PATH="$GOROOT/bin:$HOME/.cargo/bin:$PATH"
export GOTOOLCHAIN=local
export CGO_ENABLED=1

cargo build --bins
cargo test  # 12/12 should pass
```

On macOS, ensure the build produces arm64 binaries:

```bash
file target/debug/node_a
# Expected: Mach-O 64-bit executable arm64
```

## 3. Bring up the self-hosted NetBird stack

### 3a. Configure environment

```bash
cd compose
cp .env.example .env
```

Edit `.env` and set:

- `NETBIRD_DOMAIN` — hostname resolving to this host (e.g., `10-10-0-218.nip.io` for a remote host at 10.10.0.218)
- `NETBIRD_HTTP_PROTOCOL=http` (HTTP-only for the spike)
- `NETBIRD_HTTP_PORT=80`
- `NETBIRD_HTTPS_PORT=443`
- Generate secrets for `ZITADEL_MASTERKEY`, `POSTGRES_ROOT_PASSWORD`, `POSTGRES_ZITADEL_PASSWORD`, `NETBIRD_RELAY_AUTH_SECRET`, `NETBIRD_TURN_PASSWORD`

### 3b. Configure Zitadel

Edit `compose/zitadel.env` and ensure these variables are set:

```
ZITADEL_FIRSTINSTANCE_MACHINEKEYPATH=/machinekey/zitadel-admin-sa.json
ZITADEL_FIRSTINSTANCE_ORG_MACHINE_MACHINEKEY_TYPE=1
ZITADEL_FIRSTINSTANCE_ORG_MACHINE_MACHINE_USERNAME=zitadel-admin-sa
ZITADEL_FIRSTINSTANCE_ORG_MACHINE_MACHINE_NAME=admin-sa
```

The key difference from earlier attempts: use `MACHINEKEYPATH` (not `PATPATH`) and set `MACHINEKEY_TYPE=1`.

### 3c. Configure TURN

Edit `compose/turnserver.conf` and ensure the password line matches `NETBIRD_TURN_PASSWORD` from `.env`:

```
user=self:YOUR_TURN_PASSWORD
```

### 3d. Configure dashboard

Create `compose/dashboard.env`:

```
NETBIRD_TOKEN_SOURCE=accessToken
NETBIRD_MGMT_API_ENDPOINT=http://YOUR_DOMAIN
NETBIRD_MGMT_GRPC_API_ENDPOINT=http://YOUR_DOMAIN
```

### 3e. Configure relay

Create `compose/relay.env`:

```
NB_RELAY_AUTH_SECRET=YOUR_RELAY_SECRET
```

### 3f. Configure database

Create `compose/zdb.env`:

```
POSTGRES_DB=zitadel
POSTGRES_USER=zitadel
POSTGRES_PASSWORD=YOUR_ZITADEL_DB_PASSWORD
```

### 3g. Start the base stack (without management)

```bash
chmod 0777 machinekey
docker compose up -d zdb
# Wait for zdb to be healthy
docker compose up -d zitadel
# Wait ~30s for machine key to appear
ls -la machinekey/zitadel-admin-sa.json
docker compose up -d signal relay coturn caddy dashboard
```

Verify Caddy is serving:

```bash
curl -s -o /dev/null -w '%{http_code}' http://YOUR_DOMAIN/
# Expected: 200
```

## 4. Bootstrap OAuth clients

### 4a. Exchange machine key JWT for access token

```python
import json, time, jwt, urllib.request, urllib.parse

data = json.load(open('machinekey/zitadel-admin-sa.json'))
now = int(time.time())
payload = {
    'iss': data['userId'],
    'sub': data['userId'],
    'aud': 'http://YOUR_DOMAIN',
    'iat': now,
    'exp': now + 3600
}
token = jwt.encode(payload, data['key'], algorithm='RS256',
                   headers={'kid': data['keyId']})
req = urllib.request.Request(
    'http://YOUR_DOMAIN/oauth/v2/token',
    data=urllib.parse.urlencode({
        'grant_type': 'urn:ietf:params:oauth:grant-type:jwt-bearer',
        'assertion': token,
        'scope': 'openid profile email urn:zitadel:iam:org:project:id:zitadel:aud'
    }).encode()
)
resp = urllib.request.urlopen(req)
access_token = json.loads(resp.read())['access_token']
print(access_token)
```

### 4b. Create NetBird project and OAuth clients

Use the access token to call the Zitadel Management API:

```bash
BASE="http://YOUR_DOMAIN"
AUTH="Authorization: Bearer $ACCESS_TOKEN"
CT="Content-Type: application/json"

# Create NETBIRD project
PROJECT_ID=$(curl -s -X POST "$BASE/management/v1/projects" \
  -H "$AUTH" -H "$CT" \
  -d '{"name":"NETBIRD","projectRoleAssertion":true}' | jq -r '.id')

# Create Dashboard SPA client
DASH=$(curl -s -X POST "$BASE/management/v1/projects/$PROJECT_ID/apps/oidc" \
  -H "$AUTH" -H "$CT" -d '{
    "name":"netbird-dashboard",
    "redirectUris":["'"$BASE"'/nb-auth","'"$BASE"'/silent-auth","'"$BASE"'/"],
    "postLogoutRedirectUris":["'"$BASE"'/"],
    "responseTypes":["OIDC_RESPONSE_TYPE_CODE"],
    "grantTypes":["OIDC_GRANT_TYPE_AUTHORIZATION_CODE","OIDC_GRANT_TYPE_REFRESH_TOKEN"],
    "appType":"OIDC_APP_TYPE_USER_AGENT",
    "authMethodType":"OIDC_AUTH_METHOD_TYPE_NONE",
    "version":"OIDC_VERSION_1_0",
    "devMode":true,
    "accessTokenType":"OIDC_TOKEN_TYPE_JWT",
    "accessTokenRoleAssertion":true,
    "idTokenRoleAssertion":true,
    "idTokenUserinfoAssertion":true
  }')
DASH_ID=$(echo "$DASH" | jq -r '.clientId')

# Create CLI client
CLI=$(curl -s -X POST "$BASE/management/v1/projects/$PROJECT_ID/apps/oidc" \
  -H "$AUTH" -H "$CT" -d '{
    "name":"netbird-cli",
    "redirectUris":["http://localhost:53000/"],
    "responseTypes":["OIDC_RESPONSE_TYPE_CODE"],
    "grantTypes":["OIDC_GRANT_TYPE_AUTHORIZATION_CODE","OIDC_GRANT_TYPE_DEVICE_CODE","OIDC_GRANT_TYPE_REFRESH_TOKEN"],
    "appType":"OIDC_APP_TYPE_NATIVE",
    "authMethodType":"OIDC_AUTH_METHOD_TYPE_NONE",
    "version":"OIDC_VERSION_1_0",
    "devMode":true,
    "accessTokenType":"OIDC_TOKEN_TYPE_JWT",
    "accessTokenRoleAssertion":true,
    "idTokenRoleAssertion":true,
    "idTokenUserinfoAssertion":true
  }')
CLI_ID=$(echo "$CLI" | jq -r '.clientId')

# Create IdP management machine user
MU_ID=$(curl -s -X POST "$BASE/management/v1/users/machine" \
  -H "$AUTH" -H "$CT" \
  -d '{"userName":"netbird-idp","name":"netbird-idp","description":"NetBird IdP mgmt","accessTokenType":"ACCESS_TOKEN_TYPE_JWT"}' | jq -r '.userId')

# Generate client secret
SEC=$(curl -s -X PUT "$BASE/management/v1/users/$MU_ID/secret" \
  -H "$AUTH" -H "$CT" -d '{}')
IDP_ID=$(echo "$SEC" | jq -r '.clientId')
IDP_SECRET=$(echo "$SEC" | jq -r '.clientSecret')

# Assign roles
curl -s -X POST "$BASE/management/v1/orgs/me/members" \
  -H "$AUTH" -H "$CT" \
  -d "{\"userId\":\"$MU_ID\",\"roles\":[\"ORG_OWNER\"]}"
curl -s -X POST "$BASE/admin/v1/members" \
  -H "$AUTH" -H "$CT" \
  -d "{\"userId\":\"$MU_ID\",\"roles\":[\"IAM_OWNER\"]}"
curl -s -X POST "$BASE/management/v1/projects/$PROJECT_ID/members" \
  -H "$AUTH" -H "$CT" \
  -d "{\"userId\":\"$MU_ID\",\"roles\":[\"PROJECT_OWNER\"]}"
```

### 4c. Update .env with OAuth client IDs

```bash
# Add to compose/.env
NETBIRD_AUTH_CLIENT_ID=$DASH_ID
NETBIRD_AUTH_AUDIENCE=$DASH_ID
NETBIRD_AUTH_CLIENT_ID_CLI=$CLI_ID
NETBIRD_IDP_MGMT_CLIENT_ID=$IDP_ID
NETBIRD_IDP_MGMT_CLIENT_SECRET=$IDP_SECRET
```

### 4d. Render management config and start management

```bash
../scripts/render-management-config.sh
docker compose up -d management
sleep 10
docker compose ps management
```

### 4e. Mint a reusable setup key

```bash
# Get management API token using IdP machine user credentials
AT=$(curl -s -X POST "$BASE/oauth/v2/token" \
  --data-urlencode "grant_type=client_credentials" \
  --data-urlencode "scope=openid urn:zitadel:iam:org:project:id:${DASH_ID}:aud" \
  -u "${IDP_ID}:${IDP_SECRET}" | jq -r '.access_token')

# Create setup key
KEY=$(curl -s -X POST "$BASE/api/setup-keys" \
  -H "Authorization: Bearer $AT" \
  -H "Content-Type: application/json" \
  -d '{"name":"spike-reusable","type":"reusable","expires_in":86400,"usage_limit":0,"ephemeral":false,"auto_groups":[]}' \
  | jq -r '.key')

echo "$KEY"
```

## 5. Run the SSE round-trip test

The round-trip test starts node A (SSE server + reverse proxy on the mesh), then node B (connects to node A through the mesh and captures the SSE stream), and verifies byte-identical output.

```bash
cd spikes/netbird-embed

# Set library path (netbird-embed's build.rs doesn't set rpath)
export DYLD_FALLBACK_LIBRARY_PATH="$(dirname $(find target/debug/build -name libnetbird_embed.dylib | head -1))"
# On Linux:
# export LD_LIBRARY_PATH="$(dirname $(find target/debug/build -name libnetbird_embed.so | head -1))"

export NB_SETUP_KEY="<key from step 4e>"
export NB_MANAGEMENT_URL="http://YOUR_DOMAIN"

./scripts/run-roundtrip.sh
```

Expected output:

```
=== Privilege check: running as non-root user ... ===
=== Starting node A ===
node A ready — NODE_A_ADDR=100.x.x.x:8080
=== Starting node B ===
...
Captured 1404 bytes
Wrote captured bytes to captured.bin
PASS: captured bytes are byte-identical to fixture
...
 PASS: Full round-trip completed successfully.
   - Byte-identical SSE diff: PASS
   - Unprivileged (no root/TUN): PASS
```

## 6. Run the identity persistence test

This test enrolls a node with a setup key, records its mesh IP and public key, stops it, restarts without a setup key, and verifies the same identity.

```bash
rm -rf ~/.netbird  # Clean slate

export DYLD_FALLBACK_LIBRARY_PATH="$(dirname $(find target/debug/build -name libnetbird_embed.dylib | head -1))"
export NB_SETUP_KEY="<key from step 4e>"
export NB_MANAGEMENT_URL="http://YOUR_DOMAIN"

./scripts/restart-persist.sh
```

Expected output:

```
=== Phase 1: Initial enrollment (with setup key) ===
Phase 1 results:
  Mesh IP:    100.x.x.x/16
  Pub key:    ...
  FQDN:       ...
=== Phase 2: Restart without setup key (stored credentials) ===
Phase 2 results:
  Mesh IP:    100.x.x.x/16  (same as Phase 1)
  Pub key:    ...            (same as Phase 1)
  FQDN:       ...            (same as Phase 1)
...
 PASS: Identity persists across restart.
```

## 7. Cross-platform validation

To validate on both macOS-arm64 and Linux-x86_64:

1. Build and run steps 3–6 on the macOS host (node A and node B both run locally).
2. SSH to the Linux host, clone the repo, build with Go 1.25, and run steps 3–6 there.
3. Alternatively, run node A on macOS and node B on Linux (or vice versa) by copying the `NODE_A_ADDR` output between machines. Both must target the same management URL.

## 8. Tear down

```bash
cd compose
docker compose down -v
```

## Troubleshooting

### Library not loaded: libnetbird_embed.dylib

The `netbird-embed` crate's `build.rs` doesn't set rpath. Export the library path:

```bash
export DYLD_FALLBACK_LIBRARY_PATH="$(dirname $(find target/debug/build -name libnetbird_embed.dylib | head -1))"
# Linux:
export LD_LIBRARY_PATH="$(dirname $(find target/debug/build -name libnetbird_embed.so | head -1))"
```

### Signal connection timeout (port 443)

The management config template uses `NETBIRD_HTTPS_PORT` for Signal/Relay URIs. For HTTP-only spikes, edit `compose/management.json` to use `NETBIRD_HTTP_PORT` instead:

```json
"Signal": {
    "Proto": "${NETBIRD_HTTP_PROTOCOL}",
    "URI": "${NETBIRD_DOMAIN}:${NETBIRD_HTTP_PORT}"
}
```

Then re-render: `../scripts/render-management-config.sh` and restart management.

### node B fails with "lookup 100.x.x.x/16: no such host"

The `NODE_A_ADDR` includes a CIDR suffix. The `node_a` binary strips it before printing. If using an older build, manually remove the `/16`:

```bash
export NODE_A_ADDR="100.111.56.138:8080"  # not 100.111.56.138/16:8080
```

### Management fails with "read-only file system"

The management config mount must not be `:ro` — management writes an encryption key back to the config file on first start. In `docker-compose.yml`:

```yaml
volumes:
  - ./management.rendered.json:/etc/netbird/management.json
```

### restart-persist Phase 2 fails with "one of SetupKey, JWTToken, or PrivateKey must be provided"

The `restart-persist` binary reads the private key from `~/.netbird/config.json` for Phase 2. Ensure `config_path` is set in `ClientOptions` and the config file exists after Phase 1.

### Go 1.26 build failure

```
vendor/gvisor.dev/gvisor/pkg/tcpip/transport/tcp/wait_reason.go: WaitReasonSelect redeclared
```

Use Go 1.25.x. The `netbird-embed` crate's vendored gvisor is incompatible with Go 1.26.

### Cross-compilation from macOS to Linux fails

`openssl-sys` requires a target sysroot. Build natively on Linux instead, or use `cross` with a Docker image that has `libssl-dev` for the target architecture.
