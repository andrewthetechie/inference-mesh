# Postgres Backups

The `routes` table is the sole authoritative data store for the MVP. Backups are
gzip-compressed `pg_dump` SQL dumps stored in `./backups/`.

## Create a backup

```bash
# From the project root:
./scripts/pg-backup.sh

# Or via docker compose:
docker compose run --rm backup
```

Backups are named `inference_mesh_<UTC-timestamp>.sql.gz` and stored in
`./backups/`. By default the script keeps the 7 most recent backups (override
with `BACKUP_RETENTION=N`).

## Schedule regular backups

Add a cron job on the host machine:

```bash
# Every day at 02:00 UTC
0 2 * * * /path/to/inference-mesh/scripts/pg-backup.sh >> /var/log/im-backup.log 2>&1
```

Or use the docker-compose service with a cron sidecar (see `docker-compose.yml`
`backup-cron` service, uncomment for production).

## Restore a backup

```bash
# Stop services that depend on Postgres
docker compose stop control-plane metering-proxy

# Restore from a specific backup file
zcat backups/inference_mesh_20260601T020000Z.sql.gz \
  | docker compose exec -T postgres psql -U postgres -d inference_mesh

# Restart services
docker compose start control-plane metering-proxy
```

## Verify a backup

```bash
# List available backups
ls -lh backups/

# Inspect a backup (first 50 lines)
zcat backups/inference_mesh_LATEST.sql.gz | head -50

# Restore to a temporary database for verification
docker compose exec -T postgres createdb -U postgres inference_mesh_test
zcat backups/inference_mesh_LATEST.sql.gz \
  | docker compose exec -T postgres psql -U postgres -d inference_mesh_test
docker compose exec -T postgres psql -U postgres -d inference_mesh_test -c "SELECT count(*) FROM routes;"
docker compose exec -T postgres dropdb -U postgres inference_mesh_test
```
