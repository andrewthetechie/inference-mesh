#!/usr/bin/env bash
# pg-backup.sh — Create a timestamped pg_dump of the inference-mesh Postgres database.
#
# Usage:
#   # From the project root (where docker-compose.yml lives):
#   ./scripts/pg-backup.sh
#
# Backups are stored in ./backups/ as gzip-compressed SQL dumps.
# Oldest backups are pruned to keep at most $BACKUP_RETENTION (default: 7) files.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
PROJECT_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
BACKUP_DIR="${PROJECT_DIR}/backups"
RETENTION_COUNT="${BACKUP_RETENTION:-7}"
TIMESTAMP="$(date -u +%Y%m%dT%H%M%SZ)"
BACKUP_FILE="${BACKUP_DIR}/inference_mesh_${TIMESTAMP}.sql.gz"

mkdir -p "$BACKUP_DIR"

echo "==> Backing up inference_mesh database to ${BACKUP_FILE}"
docker compose -f "${PROJECT_DIR}/docker-compose.yml" exec -T postgres pg_dump \
    --no-owner \
    --no-acl \
    --clean \
    --if-exists \
    -U "${POSTGRES_USER:-postgres}" \
    -d inference_mesh \
| gzip > "$BACKUP_FILE"

echo "==> Backup complete: $(du -h "$BACKUP_FILE" | cut -f1)"

# Prune old backups
echo "==> Pruning backups older than ${RETENTION_COUNT} most recent..."
cd "$BACKUP_DIR"
ls -1t inference_mesh_*.sql.gz 2>/dev/null | tail -n +$((RETENTION_COUNT + 1)) | xargs -r rm -v

echo "==> Done."
