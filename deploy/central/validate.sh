#!/usr/bin/env bash
# Static validation for deploy/central/docker-compose.yml
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
COMPOSE_FILE="$ROOT/deploy/central/docker-compose.yml"
ENV_FILE="${ENV_FILE:-$ROOT/.env.example}"

cd "$ROOT"

if [[ ! -f "$COMPOSE_FILE" ]]; then
  echo "error: missing $COMPOSE_FILE" >&2
  exit 1
fi

echo "==> docker compose config"
RENDERED="$(docker compose --env-file "$ENV_FILE" -f "$COMPOSE_FILE" config)"

assert_contains() {
  local pattern="$1"
  local message="$2"
  if ! grep -qE "$pattern" <<<"$RENDERED"; then
    echo "error: $message" >&2
    echo "  expected pattern: $pattern" >&2
    exit 1
  fi
}

assert_not_contains() {
  local pattern="$1"
  local message="$2"
  if grep -qE "$pattern" <<<"$RENDERED"; then
    echo "error: $message" >&2
    exit 1
  fi
}

REQUIRED_SERVICES=(
  caddy
  controller
  litellm
  litellm-postgres
  litellm-redis
  netbird-management
  netbird-client
)

for svc in "${REQUIRED_SERVICES[@]}"; do
  assert_contains "^  ${svc}:" "missing required service: ${svc}"
done

assert_not_contains "^  authentik:" "authentik service must not be deployed"
assert_not_contains "^  zitadel:" "zitadel service must not be deployed"
assert_not_contains "^  zitadel_db:" "zitadel_db service must not be deployed"

assert_contains "controller_sqlite:" "missing controller_sqlite volume"
assert_contains "litellm_postgres_data:" "missing litellm_postgres_data volume"
assert_contains "caddy_data:" "missing caddy_data volume"
assert_contains "caddy_config:" "missing caddy_config volume"
assert_contains "/var/lib/controller" "controller sqlite mount path must be explicit"
assert_contains "/var/lib/postgresql/data" "litellm postgres data mount path must be explicit"
assert_contains "/etc/caddy/Caddyfile" "caddy must mount the central Caddyfile"

assert_contains "STORE_MODEL_IN_DB: \"?True\"?" "litellm must set store_model_in_db=true equivalent"

CONTROLLER_ENV_VARS=(
  CONTROLLER_SQLITE_PATH
  CONTROLLER_PUBLIC_BIND_ADDR
  CONTROLLER_MESH_BIND_ADDR
  CONTROLLER_PUBLIC_BASE_URL
  CONTROLLER_LITELLM_ADMIN_URL
  CONTROLLER_LITELLM_ADMIN_KEY
  CONTROLLER_NETBIRD_MANAGEMENT_URL
  CONTROLLER_NETBIRD_MANAGEMENT_TOKEN
  CONTROLLER_OIDC_ISSUER_URL
  CONTROLLER_OIDC_CLIENT_ID
  CONTROLLER_OIDC_CLIENT_SECRET
  CONTROLLER_OIDC_CALLBACK_URL
  CONTROLLER_AGENT_TOKEN_PEPPER
  CONTROLLER_MESH_PORT_START
  CONTROLLER_MESH_PORT_END
  CONTROLLER_HEARTBEAT_INTERVAL_SECS
  CONTROLLER_OFFLINE_TIMEOUT_SECS
  CONTROLLER_MONITOR_INTERVAL_SECS
  CONTROLLER_GRACEFUL_DEREGISTRATION_TIMEOUT_SECS
)

for var in "${CONTROLLER_ENV_VARS[@]}"; do
  assert_contains "${var}:" "controller must pass through ${var}"
done

assert_contains "deploy/controller/Dockerfile" "controller must reference issue 044 Dockerfile once"
DOCKERFILE_REFS="$(grep -c 'deploy/controller/Dockerfile' <<<"$RENDERED" || true)"
if [[ "$DOCKERFILE_REFS" -ne 1 ]]; then
  echo "error: expected exactly one reference to deploy/controller/Dockerfile, found ${DOCKERFILE_REFS}" >&2
  exit 1
fi

assert_contains "central-internal" "services must share central-internal network"
assert_contains "CADDY_CONTROLLER_DOMAIN:" "caddy must receive controller domain"
assert_contains "CADDY_LITELLM_DOMAIN:" "caddy must receive litellm domain"
assert_contains "published: \"80\"" "caddy must publish HTTP port 80"
assert_contains "published: \"443\"" "caddy must publish HTTPS port 443"
assert_contains "AUTH_AUTHORITY:" "netbird dashboard must use external Authentik authority"
assert_contains "NETBIRD_MGMT_API_ENDPOINT: https://nb.herrington.network" "netbird dashboard must use the public TLS management endpoint"
assert_contains "NETBIRD_AUTH_OIDC_CONFIGURATION_ENDPOINT:" "netbird management init must receive external Authentik OIDC discovery"
assert_contains "NETBIRD_IDP_MGMT_EXTRA_USERNAME:" "netbird management init must receive Authentik service account username"
assert_contains "NETBIRD_IDP_MGMT_EXTRA_PASSWORD:" "netbird management init must receive Authentik service account app password"
CONTROLLER_BLOCK="$(awk '/^  controller:/{flag=1} flag && /^  [a-z]/ && !/^  controller:/{flag=0} flag' <<<"$RENDERED")"
LITELLM_BLOCK="$(awk '/^  litellm:/{flag=1} flag && /^  [a-z]/ && !/^  litellm:/{flag=0} flag' <<<"$RENDERED")"
NETBIRD_DASHBOARD_BLOCK="$(awk '/^  netbird-dashboard:/{flag=1} flag && /^  [a-z]/ && !/^  netbird-dashboard:/{flag=0} flag' <<<"$RENDERED")"
if ! grep -q 'published: "8443"' <<<"$CONTROLLER_BLOCK"; then
  echo "error: controller local listener must be published on localhost port 8443 for health checks" >&2
  exit 1
fi
if ! grep -q 'host_ip: 127.0.0.1' <<<"$CONTROLLER_BLOCK"; then
  echo "error: controller host port must bind to 127.0.0.1; public traffic must enter through caddy" >&2
  exit 1
fi
if grep -q 'published: "9443"' <<<"$CONTROLLER_BLOCK"; then
  echo "error: controller mesh listener must not be published as a host port" >&2
  exit 1
fi
if ! grep -q 'host_ip: 127.0.0.1' <<<"$LITELLM_BLOCK"; then
  echo "error: litellm host port must bind to 127.0.0.1; public traffic must enter through caddy" >&2
  exit 1
fi
if ! grep -q 'host_ip: 127.0.0.1' <<<"$NETBIRD_DASHBOARD_BLOCK"; then
  echo "error: netbird dashboard host port must bind to 127.0.0.1; public traffic must enter through caddy" >&2
  exit 1
fi

assert_contains "litellm:4000" "controller litellm admin url must resolve on internal network"
assert_contains "netbird-management:80" "controller netbird url must resolve on internal network"

# Controller must be attached to the NetBird overlay so Agents can reach its mesh
# listener after joining the mesh (PRD-001 admin story 16).
assert_contains "^  netbird-client:" "missing netbird-client mesh sidecar"
assert_contains "service:controller" "netbird-client must share the controller network namespace for mesh attachment"
assert_contains "controller_netbird_state:" "missing controller_netbird_state volume for persistent mesh peer identity"

echo "==> all static checks passed"
