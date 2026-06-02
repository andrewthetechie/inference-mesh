# netbird-embed-spike

Throwaway Phase S gate spike per `docs/plans/path-to-mvp.md`.

## Dependency Acquisition

- **Source:** crates.io — `netbird-embed = "0.3.1"`
- **Upstream repo:** https://github.com/tham-le/netbird-embed-rs
- **License:** BSD-3-Clause

## Prerequisites

- **Go toolchain:** Go >= 1.24 (the crate's build script compiles a Go C-shared library via CGO)
- **Rust:** edition 2021, MSRV 1.85 (per crate metadata)
- **CGO:** enabled by default when Go is on `$PATH`

## Host bootstrap (Linux-x86_64 — `ai-dev-2`)

The round-trip was validated on `ubuntu@10.10.0.218` (hostname `ai-dev-2`),
Linux x86_64, Ubuntu kernel 6.8. Docker 29.5.2 + Compose v5.1.4 and `git` are
pre-installed. The following steps install the remaining toolchain as a normal
user:

```bash
# Install Rust toolchain (rustup)
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
source "$HOME/.cargo/env"

# Install Go (required by netbird-embed build script for CGO)
wget https://go.dev/dl/go1.24.1.linux-amd64.tar.gz
rm -rf "$HOME/go"
tar -C "$HOME" -xzf go1.24.1.linux-amd64.tar.gz
export PATH="$HOME/go/bin:$PATH"
```

After installing, `cargo build --bins` from `spikes/netbird-embed/` will compile
the Go C-shared library and link the Rust binaries natively on Linux-x86_64.

## Results

Last validated 2026-05-31 on a macOS-arm64 dev box (Apple Silicon, macOS 26.5,
Rust 1.96.0, Go 1.25.10) with `ai-dev-2` (`ubuntu@10.10.0.218`, x86_64, Ubuntu
6.8, Docker 29.4 / Compose v5.1.4, Go 1.25.10) as the Linux peer + mesh host.
The previous table's macOS-arm64 PASS rows were unsubstantiated (the box had
never built the crate) and have been replaced with what was actually observed.

| Check | Platform | Result | Notes |
|-------|----------|--------|-------|
| `netbird-embed` v0.3.1 links into a Rust binary | macOS-arm64 | **PASS** | `cargo build --bins` clean; embedded `libnetbird_embed.dylib` = 31 MB, `node_a` = 8.2 MB. Requires a Go toolchain on `PATH` — Go **1.25** (`go@1.25` via Homebrew, or the tarball into `~/sdk`). **Go 1.26 breaks the build** (vendored gvisor: `WaitReasonSelect redeclared`, go125 vs go126 build tags), so the crate's real ceiling is Go ≤ 1.25 — supersedes the PRD's "≥ 1.25" note. |
| `cargo test` (diff + SSE fixture) | macOS-arm64 | **PASS** | 12/12 pass; `tests/fixtures/sse_expected.txt` confirmed byte-identical to the generator (100×`data: msg-<i>` + `data: [DONE]`, 1404 bytes). |
| `.so`/`.dylib` builds for the 4 targets | macOS-arm64 host | **2/4 PASS** | `aarch64-apple-darwin` PASS, `x86_64-apple-darwin` PASS (both native on this host). `x86_64-unknown-linux-gnu` and `aarch64-unknown-linux-gnu` FAIL to **cross-compile from macOS** — `openssl-sys` has no cross pkg-config sysroot (host-toolchain limitation, not a target-viability result; both Linux targets build natively on a Linux host with `libssl-dev`). |
| `netbird-embed` v0.3.1 links into a Rust binary | Linux-x86_64 | **PASS** | Native build on `ai-dev-2` once Go was pinned to 1.25 (see ceiling note above). |
| Byte-identical SSE round-trip, unprivileged | macOS-arm64 | **PASS** | 1404 bytes captured, byte-identical to fixture. No TUN/root required. Relay via WS. |
| Byte-identical SSE round-trip, unprivileged | Linux-x86_64 | **PASS** | 1404 bytes captured, byte-identical to fixture. No TUN/root required. Relay via WS. |
| Identity persists across restart | macOS-arm64 | **PASS** | Same mesh IP, pub key, FQDN after restart without new setup key. Credentials at `~/.netbird/config.json`. |
| Identity persists across restart | Linux-x86_64 | **PASS** | Same mesh IP, pub key, FQDN after restart without new setup key. Credentials at `~/.netbird/config.json`. |

### Self-hosted stack status (RESOLVED)

All blockers from the initial validation session have been resolved:

1. **`management` service (fixed).** Distroless image fix: host-rendered config + flags-only command.
2. **Zitadel FirstInstance PAT (fixed).** Changed `ZITADEL_FIRSTINSTANCE_PATPATH` to `ZITADEL_FIRSTINSTANCE_MACHINEKEYPATH` with `ZITADEL_FIRSTINSTANCE_ORG_MACHINE_MACHINEKEY_TYPE=1`. Machine key JWT exchanged via OAuth2 JWT-bearer grant for management API access.
3. **Binaries can't find the embedded lib at runtime (fixed).** Scripts export `DYLD_FALLBACK_LIBRARY_PATH` / `LD_LIBRARY_PATH` pointing at the crate's `OUT_DIR`.
4. **Signal/Relay port mismatch (fixed).** Management config updated to use HTTP port 80 instead of HTTPS port 443 (Caddy serves HTTP-only for the spike).
5. **node_a CIDR notation in mesh IP (fixed).** Strip `/16` suffix from mesh IP before printing `NODE_A_ADDR`.
6. **Identity persistence config path (fixed).** `restart-persist` binary now sets `config_path` to `~/.netbird/config.json` and loads private key from stored config for Phase 2.

**Gate verdict: GO** — recorded in ADR-0002.

## Cross-build matrix (issue #13)

`scripts/cross-build.sh` attempts `cargo build --target <triple>` for each of the four
target platforms and reports per-target build/link result. Run it from the project root:

```bash
./scripts/cross-build.sh
```

| Target                     | builds+links | Toolchain needed                                   | Notes |
|---------------------------|-------------|---------------------------------------------------|-------|
| x86_64-unknown-linux-gnu  | PASS        | Native (Rust + Go on host)                        | Binary 4.2 MB; embedded `libnetbird_embed.so` ~51 MB |
| aarch64-unknown-linux-gnu | FAIL        | `cross` + Docker, or aarch64 OpenSSL sysroot      | `openssl-sys` cannot find aarch64 OpenSSL via pkg-config; needs cross-compilation sysroot or `cross`/Docker container with aarch64 dev libraries |
| x86_64-apple-darwin       | FAIL        | osxcross, or native macOS CI runner               | Go CGO cannot find a darwin-targeting clang cross-compiler; needs osxcross toolchain or a macOS host to produce the `.dylib` |
| aarch64-apple-darwin      | FAIL        | osxcross (arm64 SDK), or native macOS CI runner   | Same as x86_64-apple-darwin — Go CGO requires a darwin C cross-compiler; without it the embedded `.dylib` cannot be produced |

**Summary:** Only the native host target (`x86_64-unknown-linux-gnu`) builds from this
machine. The three cross targets each require infrastructure not present on this host:
aarch64-linux needs a cross-compilation sysroot with OpenSSL dev libraries, and both
darwin targets need a macOS C cross-compiler for Go's CGO. A CI with native runners
(e.g. GitHub Actions `ubuntu-latest` for aarch64 via `cross`, and `macos-latest` for
both darwin targets) can close these gaps.

## Identity persistence path

NetBird stores peer identity and credentials on disk at:

```
$HOME/.netbird/
```

Key files in this directory:

- **`config.json`** — management URL, device name, WireGuard port, and other
  connection settings.
- **`device.db`** (or `id_token.json` / `refresh_token.json` depending on
  NetBird version) — the WireGuard private key, management API tokens, and
  OAuth refresh credentials that allow the node to re-authenticate without a
  new setup key.

When `ClientOptions::setup_key` is `None` (not provided), `netbird-embed` reads
the stored credentials from this directory and re-registers as the same peer.
Deleting this directory forces a fresh enrollment requiring a new setup key
(negative control for the persistence test).

This path informs PRD-004's `0600` identity-file permission decision.

## Stack

Self-hosted NetBird compose stack lives in `compose/`. Copy `compose/.env.example` to
`compose/.env`, fill in the placeholders, then run `docker compose -f compose/docker-compose.yml up -d`.

| Service    | Image                          | Published ports    | Role                              |
|------------|--------------------------------|--------------------|-----------------------------------|
| caddy      | `caddy:latest`                 | 80, 443 (TCP+UDP)  | Reverse proxy / TLS termination   |
| dashboard  | `netbirdio/dashboard:latest`   | — (behind caddy)   | NetBird web UI                    |
| signal     | `netbirdio/signal:latest`      | — (behind caddy)   | WebSocket signalling server       |
| relay      | `netbirdio/relay:latest`       | — (behind caddy)   | WebSocket relay (fallback path)   |
| management | `netbirdio/management:latest`  | — (behind caddy)   | Central management API            |
| coturn     | `coturn/coturn:latest`         | 3478 (UDP), 5349   | STUN/TURN relay                   |
| zitadel    | `ghcr.io/zitadel/zitadel`      | — (behind caddy)   | Bundled identity provider (IdP)   |
| zdb        | `postgres:16-alpine`           | — (internal)       | Zitadel PostgreSQL database       |

## Runbook

The following steps bring up the self-hosted NetBird stack, bootstrap the Zitadel
identity provider, and mint a single-use setup key for enrolling embedded nodes.

### 1. Configure environment

Copy the example environment file and fill in every `CHANGE_ME` placeholder:

```bash
cp compose/.env.example compose/.env
```

Generate secrets:

```bash
# Relay auth secret
openssl rand -base64 32 | tr -d '=\n'

# Zitadel master key (exactly 32 bytes, base64)
openssl rand -base64 32 | head -c 32

# TURN password hash
turnadmin -k -u self -r wiretrustee.com -p YOUR_TURN_PASSWORD

# PostgreSQL passwords — pick two strong values
```

Set `NETBIRD_DOMAIN` to a hostname that resolves to this host (for local spikes
`localhost` works; for the remote host use the public FQDN).

For local development / spike use `NETBIRD_HTTP_PROTOCOL=http` (default). Set to
`https` for production with a real TLS certificate.

> **Secret handling:** `compose/.env` contains secrets. It is listed in `.gitignore`
> and must never be committed.

### 2. Bring up the compose stack

```bash
docker compose -f compose/docker-compose.yml up -d
```

### 3. Confirm all services are healthy

```bash
docker compose -f compose/docker-compose.yml ps
```

Every service should show `Up` (or `Up (healthy)` for `zdb`). Wait until `zitadel`
reports `Up` — it performs its initial database migration on first boot, which may
take 30–60 seconds.

Monitor Zitadel's startup logs:

```bash
docker compose -f compose/docker-compose.yml logs -f zitadel
```

Look for `ready to serve` in the output.

### 4. Bootstrap Zitadel admin account

Navigate to the Zitadel bootstrap UI in a browser:

```
http://${NETBIRD_DOMAIN}/ui/login
```

Complete the organization setup wizard:

1. Enter your organization name (e.g. `netbird`).
2. Create the initial admin user — use the credentials from `.env`
   (`ZITADEL_ADMIN_USERNAME` / `ZITADEL_ADMIN_PASSWORD`).
3. Complete the wizard. You will be logged in to the Zitadel console.

After bootstrap, log in to the Zitadel console at:

```
http://${NETBIRD_DOMAIN}/ui/console
```

### 5. Register NetBird OAuth clients in Zitadel

NetBird management needs two OAuth clients registered in Zitadel.

#### 5a. Dashboard / Web UI client

1. In the Zitadel console, go to **Settings → Machines → OAuth Clients** (or
   **Developers → Clients**).
2. Create a new machine/OAuth client:
   - **Name:** `netbird-dashboard`
   - **Type:** Machine / Service account (client credentials grant)
   - **Scopes:** `openid profile email offline_access`
3. Record the **Client ID** and **Client Secret**.

#### 5b. CLI / Device flow client

1. Create a second machine/OAuth client:
   - **Name:** `netbird-cli`
   - **Type:** Machine / Service account
   - **Scopes:** `openid profile email offline_access`
2. Record the **Client ID** and **Client Secret**.

#### 5c. IdP management service account

1. Create a third machine user for Zitadel's own management API:
   - **Name:** `netbird-idp-mgmt`
   - **Type:** Machine / Service account
   - **Scopes:** `openid`
2. Record the **Client ID** and **Client Secret**.

#### 5d. Update `compose/.env`

Populate the OAuth fields in `compose/.env`:

```
NETBIRD_AUTH_CLIENT_ID=<dashboard client id>
NETBIRD_AUTH_CLIENT_SECRET=<dashboard client secret>
NETBIRD_AUTH_AUDIENCE=<dashboard client id>
NETBIRD_AUTH_CLIENT_ID_CLI=<cli client id>
NETBIRD_IDP_MGMT_CLIENT_ID=<idp-mgmt client id>
NETBIRD_IDP_MGMT_CLIENT_SECRET=<idp-mgmt client secret>
```

Restart management to pick up the new values:

```bash
docker compose -f compose/docker-compose.yml restart management
```

### 6. Access the NetBird dashboard

Navigate to:

```
http://${NETBIRD_DOMAIN}
```

Log in with the Zitadel admin credentials (`ZITADEL_ADMIN_USERNAME` /
`ZITADEL_ADMIN_PASSWORD`). The dashboard should load and show an empty peer list.

### 7. Mint a single-use setup key

A setup key is how a node enrolls into the mesh. For the spike we create a
**persistent** key with `usage_limit: 1` (single-use) and a short expiry.

Via the management API (recommended — reproducible):

```bash
# Management API base URL (used by embedded nodes)
export NB_MANAGEMENT_URL="http://${NETBIRD_DOMAIN}"

# Obtain a management API JWT from Zitadel using the IdP management service
# account credentials recorded in step 5c/5d (NETBIRD_IDP_MGMT_CLIENT_ID and
# NETBIRD_IDP_MGMT_CLIENT_SECRET).
NB_ADMIN_TOKEN=$(
  curl -s "http://${NETBIRD_DOMAIN}/oauth/v2/token" \
    -X POST \
    -d "grant_type=client_credentials" \
    -d "client_id=${NETBIRD_IDP_MGMT_CLIENT_ID}" \
    -d "client_secret=${NETBIRD_IDP_MGMT_CLIENT_SECRET}" \
    | jq -r '.access_token'
)

curl -s "${NB_MANAGEMENT_URL}/api/setup-keys" \
  -X POST \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer ${NB_ADMIN_TOKEN}" \
  -d '{
    "name": "spike-node-key",
    "expires_in": "24h",
    "usage_limit": 1,
    "persistent": true,
    "auto_connect": true
  }'
```

Or via the dashboard:

1. In the NetBird dashboard, navigate to **Settings → Setup Keys**.
2. Click **Create Setup Key**.
3. Set:
   - **Name:** `spike-node-key`
   - **Persistent:** ON (do NOT leave as ephemeral)
   - **Usage limit:** `1`
   - **Expires in:** `24h` (or shorter)
   - **Auto-connect:** ON
4. Copy the generated key value immediately — it won't be shown again.

### 8. Store the setup key out-of-band

**Do NOT commit the setup key to the repository.** Store it in one of:

- An environment variable on the host running the embedded node:

  ```bash
  export NB_SETUP_KEY="<your-key-here>"
  ```

- A `0600` file on the host:

  ```bash
  echo -n "<your-key-here>" > ~/.netbird_setup_key
  chmod 0600 ~/.netbird_setup_key
  ```

Verify the key is not tracked by git:

```bash
git status
```

The working tree must show no committed secrets.

## Downstream environment variables

Later spike issues (#5 and beyond) consume these two variables to enroll nodes:

| Variable            | Description                                                | Example                               |
|---------------------|------------------------------------------------------------|---------------------------------------|
| `NB_MANAGEMENT_URL` | Self-hosted NetBird management API base URL                | `http://netbird.example.com`          |
| `NB_SETUP_KEY`      | Single-use persistent setup key for node enrollment        | `<key-from-step-7>`                   |

Set both before running any embedded-node binary. Never commit `NB_SETUP_KEY`.

## Running node A

Node A starts the loopback SSE server, joins the mesh, and exposes the SSE server
on the mesh via `start_reverse_proxy`. It prints `NODE_A_ADDR=<mesh_ip>:<mesh_port>`
which node B needs to dial back through the overlay.

```bash
export NB_SETUP_KEY="<your-setup-key>"
export NB_MANAGEMENT_URL="http://${NETBIRD_DOMAIN}"
cargo run --bin node_a
```

Expected output when successful:

```
SSE server listening on 127.0.0.1:<port>
Client started
  state=Connecting, ip=, management=..., signal=...
--- Connected ---
Mesh IP: 100.x.x.x
start_reverse_proxy Ok — mesh_port=8080

NODE_A_ADDR=100.x.x.x:8080

Node A is running. Press Ctrl+C to stop.
```

Copy the `NODE_A_ADDR=...` line and paste it as `NODE_A_ADDR` on the machine
running node B (issue #10).

### Manual validation

From the same host, confirm the SSE server is reachable before involving node B:

```bash
curl -s http://127.0.0.1:<sse-port>/events | head -c 40
```

Expected: `data: msg-0` (first SSE event).

## Running the full round-trip (issue #10)

```bash
export NB_SETUP_KEY="<your-setup-key>"
export NB_MANAGEMENT_URL="http://${NETBIRD_DOMAIN}"
./scripts/run-roundtrip.sh
```

The script orchestrates the complete node A → mesh → node B flow and prints
`PASS` or `FAIL`. It refuses to run as root or under `sudo`.

### Privilege / TUN inspection method

The unprivileged claim is enforced and confirmed by the following checks inside
`scripts/run-roundtrip.sh`:

1. **Root guard:** The script exits immediately with `FAIL` if `EUID == 0`.
2. **Sudo guard:** If `id -ru` (real uid) differs from `id -u` (effective uid)
   and the effective uid is `0`, the script exits — this catches `sudo` invocation
   where the real user is not root but the effective user is.
3. **`SUDO_COMMAND` check:** The environment variable `SUDO_COMMAND` is checked;
   if set, the unprivileged check is marked `FAIL`.
4. **Interface inspection (platform-specific):**
   - **macOS:** `ifconfig -l` lists all network interfaces. NetBird's netstack
     (userspace) model does **not** create a `utun` TUN device. The script prints
     the interface list so the operator can visually confirm no new `utun` device
     appeared.
   - **Linux:** `ip -br link show` lists all interfaces with state and MAC address.
     In netstack mode NetBird does **not** create a `tun` or `wt` interface. The
     operator confirms no new elevated interface appeared in the output.
5. **Neither binary is launched with `sudo`:** `node_a` and `node_b` are invoked
   directly by the script as the current unprivileged user.

These checks together confirm that the round-trip uses the userspace/netstack model
with no elevated privileges and no root-owned TUN device.

## Running the identity persistence test (issue #12)

```bash
export NB_SETUP_KEY="<your-setup-key>"
export NB_MANAGEMENT_URL="http://${NETBIRD_DOMAIN}"
./scripts/restart-persist.sh
```

The script enrolls a node with the setup key, records its mesh IP and WireGuard
public key, stops the node, restarts it **without** `NB_SETUP_KEY`, and verifies
the same peer rejoins with the same mesh IP.

Expected output: `PASS: Identity persists across restart.` with matching IP,
pub key, and FQDN across both phases.

### Negative control

To confirm the persistence path is the real mechanism:

1. Run the full test once successfully (so credentials are persisted).
2. Stop any running `restart-persist` processes.
3. Delete the identity directory: `rm -rf ~/.netbird`
4. Run the binary **without** `NB_SETUP_KEY`:

```bash
unset NB_SETUP_KEY
./target/debug/restart-persist
```

This should fail — the node cannot reconnect without stored credentials
and will require a new setup key.
