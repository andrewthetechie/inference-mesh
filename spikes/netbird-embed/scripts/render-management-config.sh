#!/usr/bin/env bash
# render-management-config.sh — render compose/management.json (a ${VAR} template)
# into compose/management.rendered.json using values from compose/.env.
#
# The netbirdio/management image is distroless (no shell, no envsubst), so the
# config must be rendered on the host before `docker compose up management`.
# Uses python3 (no gettext dependency) so it works on minimal hosts.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
COMPOSE_DIR="$(cd "$SCRIPT_DIR/../compose" && pwd)"
TPL="$COMPOSE_DIR/management.json"
ENV_FILE="$COMPOSE_DIR/.env"
OUT="$COMPOSE_DIR/management.rendered.json"

[[ -f "$TPL" ]] || { echo "FAIL: template not found: $TPL" >&2; exit 1; }
[[ -f "$ENV_FILE" ]] || { echo "FAIL: env file not found: $ENV_FILE" >&2; exit 1; }

python3 - "$TPL" "$ENV_FILE" "$OUT" <<'PY'
import re, sys
tpl_path, env_path, out_path = sys.argv[1:4]
env = {}
with open(env_path) as f:
    for line in f:
        line = line.strip()
        if not line or line.startswith("#") or "=" not in line:
            continue
        k, v = line.split("=", 1)
        env[k.strip()] = v.strip()
tpl = open(tpl_path).read()
missing = []
def repl(m):
    key = m.group(1)
    if key not in env or env[key] == "":
        missing.append(key)
        return ""
    return env[key]
rendered = re.sub(r"\$\{([A-Z0-9_]+)\}", repl, tpl)
if missing:
    sys.stderr.write("WARN: unset/empty vars while rendering: %s\n" % ", ".join(sorted(set(missing))))
open(out_path, "w").write(rendered)
print("rendered -> %s (%d bytes)" % (out_path, len(rendered)))
PY
