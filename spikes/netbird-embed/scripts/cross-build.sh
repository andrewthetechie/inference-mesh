#!/usr/bin/env bash
# cross-build.sh — Attempt cargo build for all four target platforms and report results.
#
# Usage:  ./scripts/cross-build.sh
#
# The netbird-embed crate embeds a Go C-shared library, so cross-compiling
# requires per-target Go/CGO cross-toolchains. This script attempts each
# target and records whether it builds+links or fails (with the reason).

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
PROJECT_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"

TARGETS=(
  "x86_64-unknown-linux-gnu"
  "aarch64-unknown-linux-gnu"
  "x86_64-apple-darwin"
  "aarch64-apple-darwin"
)

HOST_TARGET="$(rustc -vV | grep '^host:' | cut -d' ' -f2)"
PASS=0
FAIL=0

echo "=============================================="
echo " netbird-embed cross-build check"
echo " Host: ${HOST_TARGET}"
echo " Go:   $(go version 2>/dev/null || echo 'NOT FOUND')"
echo " Rust: $(rustc --version 2>/dev/null || echo 'NOT FOUND')"
echo "=============================================="
echo ""

# Print header
printf "%-30s | %-8s | %s\n" "Target" "Result" "Notes"
printf "%-30s-+-%-8s-+-%s\n" "------------------------------" "--------" "---------------------------------------------"

for TARGET in "${TARGETS[@]}"; do
  echo ""
  echo "--- Building for ${TARGET} ---"

  # Ensure the Rust target is installed
  if ! rustup target list --installed 2>/dev/null | grep -q "^${TARGET}$"; then
    echo "Installing Rust target ${TARGET}..."
    rustup target add "$TARGET" 2>&1 || true
  fi

  # Attempt the build
  OUTPUT=$(cd "$PROJECT_DIR" && cargo build --target "$TARGET" 2>&1) && BUILD_RC=0 || BUILD_RC=$?

  if [ "$BUILD_RC" -eq 0 ]; then
    printf "%-30s | %-8s | %s\n" "$TARGET" "PASS" "cargo build --target ${TARGET}"
    PASS=$((PASS + 1))
  else
    # Extract the meaningful error
    REASON=$(echo "$OUTPUT" | grep -iE '(error:|could not|not found|cannot|failed to)' | head -3 | tr '\n' ' ' | sed 's/  */ /g')
    if [ -z "$REASON" ]; then
      REASON="build exited ${BUILD_RC}"
    fi
    printf "%-30s | %-8s | %s\n" "$TARGET" "FAIL" "$REASON"
    FAIL=$((FAIL + 1))

    # Print detailed error for operator reference
    echo "  Full error (last 10 lines):"
    echo "$OUTPUT" | tail -10 | sed 's/^/    /'
  fi
done

echo ""
echo "=============================================="
echo " Summary: ${PASS} passed, ${FAIL} failed"
echo "=============================================="

if [ "$FAIL" -gt 0 ]; then
  echo ""
  echo "Cross-compilation notes:"
  echo ""
  echo "- x86_64-unknown-linux-gnu: native build, no special toolchain needed."
  echo "- aarch64-unknown-linux-gnu: requires a cross-compilation sysroot with"
  echo "  OpenSSL dev libraries for aarch64. Options:"
  echo "    * cross (https://github.com/cross-rs/cross) with Docker"
  echo "    * Docker with rust:alpine and multiarch sysroot"
  echo "    * Manual: install aarch64 pkg-config + OpenSSL sysroot"
  echo "    * CI runner with native aarch64"
  echo ""
  echo "- x86_64-apple-darwin, aarch64-apple-darwin: Go CGO requires a macOS"
  echo "  C cross-compiler (clang targeting darwin). Options:"
  echo "    * osxcross (https://github.com/tpoechtrager/osxcross)"
  echo "    * Native macOS CI runner (GitHub Actions macos-latest)"
  echo "    * Docker with macos-cross-image (limited support)"
  echo "  Without a darwin cross-compiler, Go cannot produce the C-shared"
  echo "  .dylib that netbird-embed depends on."
fi

exit "$FAIL"
