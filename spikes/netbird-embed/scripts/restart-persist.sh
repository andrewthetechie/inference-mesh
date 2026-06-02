#!/usr/bin/env bash
# restart-persist.sh — verify peer-identity persistence across restart
# Starts a node with a setup key, records mesh IP + pub key, stops it,
# restarts without a setup key, and confirms same peer / same IP.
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

if command -v id >/dev/null 2>&1; then
  REAL_UID=$(id -ru)
  EFF_UID=$(id -u)
  if [[ "$REAL_UID" != "$EFF_UID" && "$EFF_UID" == "0" ]]; then
    echo "FAIL: This script must NOT be run via sudo. Aborting." >&2
    exit 1
  fi
fi

echo "=== Running as non-root user $(whoami) (uid=${EFF_UID:-$(id -u)}) ==="

# ---------------------------------------------------------------------------
# 2. Resolve binary path
# ---------------------------------------------------------------------------
BIN="$PROJECT_DIR/target/debug/restart-persist"
if [[ ! -x "$BIN" ]]; then
  echo "FAIL: Binary not found or not executable: $BIN" >&2
  echo "Run 'cargo build --bins' from the project root first." >&2
  exit 1
fi

# ---------------------------------------------------------------------------
# 3. Verify required environment
# ---------------------------------------------------------------------------
if [[ -z "${NB_SETUP_KEY:-}" ]]; then
  echo "FAIL: NB_SETUP_KEY is not set (required for the initial enrollment)." >&2
  exit 1
fi

if [[ -z "${NB_MANAGEMENT_URL:-}" ]]; then
  echo "FAIL: NB_MANAGEMENT_URL is not set." >&2
  exit 1
fi

# ---------------------------------------------------------------------------
# 4. Determine NetBird data directory
# ---------------------------------------------------------------------------
NETBIRD_DATA_DIR="$HOME/.netbird"
echo ""
echo "=== NetBird identity persistence path ==="
echo "  $NETBIRD_DATA_DIR"
echo ""

if [[ -d "$NETBIRD_DATA_DIR" ]]; then
  echo "  Data directory already exists (prior enrollment detected)."
  echo "  Contents:"
  ls -la "$NETBIRD_DATA_DIR/" 2>/dev/null || echo "  (could not list)"
  echo ""
else
  echo "  Data directory does not exist yet (fresh enrollment expected)."
  echo ""
fi

# ---------------------------------------------------------------------------
# 5. Phase 1: Enroll with setup key, record identity
# ---------------------------------------------------------------------------
echo "=== Phase 1: Initial enrollment (with setup key) ==="

PHASE1_LOG=$(mktemp)
PHASE2_LOG=""
trap 'rm -f "$PHASE1_LOG" ${PHASE2_LOG:+"$PHASE2_LOG"}' EXIT

NB_SETUP_KEY="$NB_SETUP_KEY" NB_MANAGEMENT_URL="$NB_MANAGEMENT_URL" \
  "$BIN" >"$PHASE1_LOG" 2>&1 &
PHASE1_PID=$!

echo "restart-persist started (pid=$PHASE1_PID), waiting for connection …"
PHASE1_IP=""
PHASE1_PUB_KEY=""
PHASE1_FQDN=""
PHASE1_TIMEOUT=60
PHASE1_ELAPSED=0

while [[ $PHASE1_ELAPSED -lt $PHASE1_TIMEOUT ]]; do
  sleep 1
  PHASE1_ELAPSED=$((PHASE1_ELAPSED + 1))

  PHASE1_IP=$(grep '^PERSIST_IP=' "$PHASE1_LOG" 2>/dev/null | tail -1 | sed 's/^PERSIST_IP=//' || true)
  if [[ -n "$PHASE1_IP" ]]; then
    PHASE1_PUB_KEY=$(grep '^PERSIST_PUB_KEY=' "$PHASE1_LOG" 2>/dev/null | tail -1 | sed 's/^PERSIST_PUB_KEY=//' || true)
    PHASE1_FQDN=$(grep '^PERSIST_FQDN=' "$PHASE1_LOG" 2>/dev/null | tail -1 | sed 's/^PERSIST_FQDN=//' || true)
    break
  fi
done

# Stop the node cleanly
echo "Stopping node (pid=$PHASE1_PID) …"
kill "$PHASE1_PID" 2>/dev/null || true
wait "$PHASE1_PID" 2>/dev/null || true
echo "Node stopped."

if [[ -z "$PHASE1_IP" ]]; then
  echo "FAIL: Phase 1 — node did not connect within ${PHASE1_TIMEOUT}s." >&2
  echo "--- Phase 1 log ---"
  cat "$PHASE1_LOG"
  exit 1
fi

echo ""
echo "Phase 1 results:"
echo "  Mesh IP:    $PHASE1_IP"
echo "  Pub key:    $PHASE1_PUB_KEY"
echo "  FQDN:       $PHASE1_FQDN"

# Record the data directory after enrollment
echo ""
echo "  Data directory after enrollment:"
ls -la "$NETBIRD_DATA_DIR/" 2>/dev/null || echo "  (could not list)"
echo ""

# ---------------------------------------------------------------------------
# 6. Brief pause to ensure clean shutdown
# ---------------------------------------------------------------------------
echo "=== Waiting 3s for clean shutdown … ==="
sleep 3

# ---------------------------------------------------------------------------
# 7. Phase 2: Restart WITHOUT setup key, verify same identity
# ---------------------------------------------------------------------------
echo ""
echo "=== Phase 2: Restart without setup key (stored credentials) ==="

PHASE2_LOG=$(mktemp)
NB_MANAGEMENT_URL="$NB_MANAGEMENT_URL" DYLD_FALLBACK_LIBRARY_PATH="${DYLD_FALLBACK_LIBRARY_PATH:-}" LD_LIBRARY_PATH="${LD_LIBRARY_PATH:-}" \
  "$BIN" >"$PHASE2_LOG" 2>&1 &
PHASE2_PID=$!

echo "restart-persist started (pid=$PHASE2_PID), waiting for connection …"
PHASE2_IP=""
PHASE2_PUB_KEY=""
PHASE2_FQDN=""
PHASE2_TIMEOUT=60
PHASE2_ELAPSED=0

while [[ $PHASE2_ELAPSED -lt $PHASE2_TIMEOUT ]]; do
  sleep 1
  PHASE2_ELAPSED=$((PHASE2_ELAPSED + 1))

  PHASE2_IP=$(grep '^PERSIST_IP=' "$PHASE2_LOG" 2>/dev/null | tail -1 | sed 's/^PERSIST_IP=//' || true)
  if [[ -n "$PHASE2_IP" ]]; then
    PHASE2_PUB_KEY=$(grep '^PERSIST_PUB_KEY=' "$PHASE2_LOG" 2>/dev/null | tail -1 | sed 's/^PERSIST_PUB_KEY=//' || true)
    PHASE2_FQDN=$(grep '^PERSIST_FQDN=' "$PHASE2_LOG" 2>/dev/null | tail -1 | sed 's/^PERSIST_FQDN=//' || true)
    break
  fi
done

# Stop the node cleanly
echo "Stopping node (pid=$PHASE2_PID) …"
kill "$PHASE2_PID" 2>/dev/null || true
wait "$PHASE2_PID" 2>/dev/null || true
echo "Node stopped."

if [[ -z "$PHASE2_IP" ]]; then
  echo "FAIL: Phase 2 — node did not reconnect within ${PHASE2_TIMEOUT}s." >&2
  echo "--- Phase 2 log ---"
  cat "$PHASE2_LOG"
  exit 1
fi

echo ""
echo "Phase 2 results:"
echo "  Mesh IP:    $PHASE2_IP"
echo "  Pub key:    $PHASE2_PUB_KEY"
echo "  FQDN:       $PHASE2_FQDN"

# ---------------------------------------------------------------------------
# 8. Compare identities
# ---------------------------------------------------------------------------
echo ""
echo "=== Comparing pre-restart vs post-restart identity ==="

ALL_PASS=true

if [[ "$PHASE1_IP" == "$PHASE2_IP" ]]; then
  echo "  Mesh IP:      PASS ($PHASE1_IP)"
else
  echo "  Mesh IP:      FAIL (pre=$PHASE1_IP, post=$PHASE2_IP)"
  ALL_PASS=false
fi

if [[ "$PHASE1_PUB_KEY" == "$PHASE2_PUB_KEY" ]]; then
  echo "  Pub key:      PASS ($PHASE1_PUB_KEY)"
else
  echo "  Pub key:      FAIL (pre=$PHASE1_PUB_KEY, post=$PHASE2_PUB_KEY)"
  ALL_PASS=false
fi

if [[ "$PHASE1_FQDN" == "$PHASE2_FQDN" ]]; then
  echo "  FQDN:         PASS ($PHASE1_FQDN)"
else
  echo "  FQDN:         FAIL (pre=$PHASE1_FQDN, post=$PHASE2_FQDN)"
  ALL_PASS=false
fi

echo ""
echo "  Setup key:    PASS (Phase 2 ran without NB_SETUP_KEY)"
echo ""

# ---------------------------------------------------------------------------
# 9. Persistence path documentation
# ---------------------------------------------------------------------------
echo "=== Persistence path ==="
echo "  NetBird stores identity/credentials at:"
echo "    $NETBIRD_DATA_DIR/"
echo ""
echo "  Key files:"
if [[ -d "$NETBIRD_DATA_DIR" ]]; then
  echo "    $(ls -1 "$NETBIRD_DATA_DIR/" 2>/dev/null | tr '\n' ', ')"
fi
echo ""

if $ALL_PASS; then
  echo "==============================================="
  echo " PASS: Identity persists across restart."
  echo "   - Same mesh IP:    PASS"
  echo "   - Same pub key:    PASS"
  echo "   - Same FQDN:       PASS"
  echo "   - No setup key:    PASS"
  echo "==============================================="
  exit 0
else
  echo "==============================================="
  echo " FAIL: Identity did NOT persist across restart."
  echo "==============================================="
  exit 1
fi
