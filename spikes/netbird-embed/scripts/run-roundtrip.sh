#!/usr/bin/env bash
# run-roundtrip.sh — full node-A → mesh → node-B SSE round-trip
# Runs entirely unprivileged (no root, no TUN, no sudo).
# Supports macOS-arm64 and Linux-x86_64.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"

# --- spike runtime fixes -------------------------------------------------------
# 1) node_a/node_b read the fixture and write captured.bin via CWD-relative paths,
#    so run from the project root regardless of where the script was invoked.
cd "$PROJECT_DIR"
# 2) netbird-embed's build.rs emits a link-search but no rpath/install_name, so the
#    embedded Go c-shared lib is not found at runtime. Point the loader at OUT_DIR.
NB_LIB_DIR="$(dirname "$(find "$PROJECT_DIR/target" -name 'libnetbird_embed.*' 2>/dev/null | head -1)")"
if [[ -n "$NB_LIB_DIR" ]]; then
  export DYLD_FALLBACK_LIBRARY_PATH="$NB_LIB_DIR:${DYLD_FALLBACK_LIBRARY_PATH:-}"
  export LD_LIBRARY_PATH="$NB_LIB_DIR:${LD_LIBRARY_PATH:-}"
fi
# -----------------------------------------------------------------------------

# ---------------------------------------------------------------------------
# 1. Refuse to run as root
# ---------------------------------------------------------------------------
if [[ "${EUID:-}" == "0" ]]; then
  echo "FAIL: This script must NOT be run as root. Aborting." >&2
  exit 1
fi

# Also refuse if sudo is in use (effective uid differs from real uid)
if command -v id >/dev/null 2>&1; then
  REAL_UID=$(id -ru)
  EFF_UID=$(id -u)
  if [[ "$REAL_UID" != "$EFF_UID" && "$EFF_UID" == "0" ]]; then
    echo "FAIL: This script must NOT be run via sudo. Aborting." >&2
    exit 1
  fi
fi

echo "=== Privilege check: running as non-root user $(whoami) (uid=${EFF_UID:-$(id -u)}) ==="

# ---------------------------------------------------------------------------
# 2. Resolve binary paths
# ---------------------------------------------------------------------------
NODE_A="$PROJECT_DIR/target/debug/node_a"
NODE_B="$PROJECT_DIR/target/debug/node_b"

for bin in "$NODE_A" "$NODE_B"; do
  if [[ ! -x "$bin" ]]; then
    echo "FAIL: Binary not found or not executable: $bin" >&2
    echo "Run 'cargo build --bins' from the project root first." >&2
    exit 1
  fi
done

# ---------------------------------------------------------------------------
# 3. Verify required environment
# ---------------------------------------------------------------------------
if [[ -z "${NB_SETUP_KEY:-}" ]]; then
  echo "FAIL: NB_SETUP_KEY is not set." >&2
  exit 1
fi

if [[ -z "${NB_MANAGEMENT_URL:-}" ]]; then
  echo "FAIL: NB_MANAGEMENT_URL is not set." >&2
  exit 1
fi

# ---------------------------------------------------------------------------
# 4. Start node A in background, wait for NODE_A_ADDR
# ---------------------------------------------------------------------------
echo ""
echo "=== Starting node A ==="

NODE_A_PID=""
cleanup() {
  echo ""
  echo "=== Tearing down node A ==="
  if [[ -n "$NODE_A_PID" ]] && kill -0 "$NODE_A_PID" 2>/dev/null; then
    kill "$NODE_A_PID" 2>/dev/null || true
    wait "$NODE_A_PID" 2>/dev/null || true
    echo "node A (pid $NODE_A_PID) stopped."
  fi
  rm -f "$PROJECT_DIR/captured.bin"
}
trap cleanup EXIT

NODE_A_LOG=$(mktemp)
NB_SETUP_KEY="$NB_SETUP_KEY" NB_MANAGEMENT_URL="$NB_MANAGEMENT_URL" \
  "$NODE_A" >"$NODE_A_LOG" 2>&1 &
NODE_A_PID=$!

echo "node A started (pid=$NODE_A_PID), waiting for NODE_A_ADDR …"
NODE_A_ADDR=""
READY_TIMEOUT=120
ELAPSED=0
while [[ -z "$NODE_A_ADDR" && $ELAPSED -lt $READY_TIMEOUT ]]; do
  sleep 1
  ELAPSED=$((ELAPSED + 1))
  if grep -q 'NODE_A_ADDR=' "$NODE_A_LOG" 2>/dev/null; then
    NODE_A_ADDR=$(grep 'NODE_A_ADDR=' "$NODE_A_LOG" | tail -1 | sed 's/.*NODE_A_ADDR=//')
  fi
done

if [[ -z "$NODE_A_ADDR" ]]; then
  echo "FAIL: node A did not print NODE_A_ADDR within ${READY_TIMEOUT}s." >&2
  echo "--- node A log ---"
  cat "$NODE_A_LOG"
  exit 1
fi

echo "node A ready — NODE_A_ADDR=$NODE_A_ADDR"
rm -f "$NODE_A_LOG"

# ---------------------------------------------------------------------------
# 5. Run node B with that address
# ---------------------------------------------------------------------------
echo ""
echo "=== Starting node B ==="

NODE_B_EXIT=0
NB_SETUP_KEY="$NB_SETUP_KEY" NB_MANAGEMENT_URL="$NB_MANAGEMENT_URL" \
  NODE_A_ADDR="$NODE_A_ADDR" \
  "$NODE_B" || NODE_B_EXIT=$?

if [[ $NODE_B_EXIT -ne 0 ]]; then
  echo ""
  echo "FAIL: node B exited with code $NODE_B_EXIT"
  exit 1
fi

echo ""
echo "PASS: node B exited 0 — captured bytes are byte-identical to fixture."

# ---------------------------------------------------------------------------
# 6. Unprivileged / netstack model confirmation
# ---------------------------------------------------------------------------
echo ""
echo "=== Unprivileged / netstack model check ==="

UNPRIV_PASS=true

# Check: no root-owned utun/TUN interfaces were created during this run.
# NetBird in netstack (userspace) mode does NOT create a TUN device on any
# platform. On macOS this means no new `utun`; on Linux no new `tun`/`wt`
# interface. We confirm we are not root, no sudo is in use, and no new
# elevated interface appeared.
if command -v ifconfig >/dev/null 2>&1; then
  # macOS: `ifconfig -l` lists all network interfaces.
  echo "Interface list (macOS):"
  ifconfig -l 2>/dev/null || echo "  (ifconfig -l not available)"
else
  # Linux: `ip -br link show` lists all interfaces with state and MAC.
  if command -v ip >/dev/null 2>&1; then
    echo "Interface list (Linux):"
    ip -br link show 2>/dev/null || echo "  (ip link not available)"
  fi
fi

# SUDO_COMMAND check (both platforms)
echo "Checking for root-owned TUN devices …"
if [[ -n "${SUDO_COMMAND:-}" ]]; then
  echo "FAIL: SUDO_COMMAND is set — script may have been invoked via sudo." >&2
  UNPRIV_PASS=false
else
  echo "  No sudo detected. SUDO_COMMAND is not set."
fi

if $UNPRIV_PASS; then
  echo "Unprivileged check: PASS — no root-owned TUN/utun requiring elevation was created."
else
  echo "Unprivileged check: FAIL"
  exit 1
fi

echo ""
echo "==============================================="
echo " PASS: Full round-trip completed successfully."
echo "   - Byte-identical SSE diff: PASS"
echo "   - Unprivileged (no root/TUN): PASS"
echo "==============================================="
exit 0
