use std::time::Duration;

use sqlx::PgPool;

/// Marks routes as `healthy=false` when their `last_seen_at` has exceeded the
/// servable TTL but they are still within the hard-delete grace window.
/// This aligns the database `healthy` column with the PRD's stated behavior for
/// soft-unservable routes: "kept with `healthy=false` and excluded from `GET /routes`."
/// Returns the number of marked rows.
pub async fn mark_ttl_expired_unhealthy(
    pool: &PgPool,
    servable_ttl: Duration,
) -> Result<u64, sqlx::Error> {
    let secs = servable_ttl.as_secs() as i64;
    let result = sqlx::query(
        r#"UPDATE routes SET healthy = false
           WHERE healthy = true
             AND (
               (last_seen_at IS NOT NULL AND last_seen_at < now() - (interval '1 second' * $1))
               OR (last_seen_at IS NULL AND created_at < now() - (interval '1 second' * $1))
             )"#,
    )
    .bind(secs)
    .execute(pool)
    .await?;

    Ok(result.rows_affected())
}

/// Hard-deletes routes whose `last_seen_at` is older than the grace window,
/// or whose `last_seen_at IS NULL` and `created_at` is older than the grace window.
/// Returns the number of deleted rows.
pub async fn reap_expired(pool: &PgPool, grace: Duration) -> Result<u64, sqlx::Error> {
    let secs = grace.as_secs() as i64;
    let result = sqlx::query(
        r#"DELETE FROM routes
           WHERE (last_seen_at IS NOT NULL AND last_seen_at < now() - (interval '1 second' * $1))
              OR (last_seen_at IS NULL AND created_at < now() - (interval '1 second' * $1))"#,
    )
    .bind(secs)
    .execute(pool)
    .await?;

    Ok(result.rows_affected())
}

/// Spawns a background task that marks TTL-expired routes as unhealthy and
/// hard-deletes routes past the grace window, running on the given interval.
///
/// The returned `JoinHandle` **must not be dropped** — the caller must await it
/// (e.g. via `tokio::select!`) so that a panic inside the reaper loop propagates
/// as an `Err` and can be logged. Dropping the handle silently discards panics
/// and leaves stale routes accumulating forever.
pub fn spawn_reaper(
    pool: PgPool,
    interval: Duration,
    servable_ttl: Duration,
    grace: Duration,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(interval);
        // Consume the first immediate tick so we don't fire at spawn time.
        ticker.tick().await;
        loop {
            ticker.tick().await;
            match mark_ttl_expired_unhealthy(&pool, servable_ttl).await {
                Ok(0) => {}
                Ok(n) => {
                    tracing::info!(marked = n, "reaper marked TTL-expired routes unhealthy");
                }
                Err(e) => {
                    tracing::error!(error = %e, "reaper: mark_ttl_expired_unhealthy failed");
                }
            }
            match reap_expired(&pool, grace).await {
                Ok(0) => {
                    tracing::debug!("reaper: no expired routes");
                }
                Ok(n) => {
                    tracing::info!(reaped = n, "reaper deleted expired routes");
                }
                Err(e) => {
                    tracing::error!(error = %e, "reaper: reap_expired failed");
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use sqlx::PgPool;

    use super::reap_expired;

    fn db_url() -> Option<String> {
        std::env::var("DATABASE_URL").ok()
    }

    async fn pool() -> PgPool {
        PgPool::connect(db_url().as_ref().expect("DATABASE_URL not set").as_str())
            .await
            .expect("connect")
    }

    fn unique_contributor(prefix: &str) -> String {
        format!("{}-{}", prefix, chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0))
    }

    use super::mark_ttl_expired_unhealthy;

    #[tokio::test]
    async fn mark_ttl_expired_sets_healthy_false() {
        let _url = match db_url() {
            Some(u) => u,
            None => return,
        };
        let pool = pool().await;
        let contributor = unique_contributor("im85-mark");
        let host = "test-host-mark";

        // Insert a healthy route with an old last_seen_at (60s ago, past 30s TTL).
        sqlx::query(
            r#"INSERT INTO routes (contributor, host, name, backend_type, model, mesh_ip, mesh_port, healthy, last_seen_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, true, now() - interval '60 seconds')"#,
        )
        .bind(&contributor)
        .bind(host)
        .bind("ttl-expired")
        .bind("llamacpp")
        .bind("qwen2.5-7b")
        .bind("100.64.0.2")
        .bind(8081i32)
        .execute(&pool)
        .await
        .expect("insert expired");

        // Insert a healthy route with a fresh last_seen_at.
        sqlx::query(
            r#"INSERT INTO routes (contributor, host, name, backend_type, model, mesh_ip, mesh_port, healthy, last_seen_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, true, now())"#,
        )
        .bind(&contributor)
        .bind(host)
        .bind("fresh")
        .bind("llamacpp")
        .bind("qwen2.5-7b")
        .bind("100.64.0.3")
        .bind(8082i32)
        .execute(&pool)
        .await
        .expect("insert fresh");

        // Insert an already-unhealthy route with an old last_seen_at.
        sqlx::query(
            r#"INSERT INTO routes (contributor, host, name, backend_type, model, mesh_ip, mesh_port, healthy, last_seen_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, false, now() - interval '60 seconds')"#,
        )
        .bind(&contributor)
        .bind(host)
        .bind("already-unhealthy")
        .bind("llamacpp")
        .bind("qwen2.5-7b")
        .bind("100.64.0.4")
        .bind(8083i32)
        .execute(&pool)
        .await
        .expect("insert unhealthy");

        let marked = mark_ttl_expired_unhealthy(&pool, std::time::Duration::from_secs(30))
            .await
            .expect("mark");

        assert_eq!(marked, 1, "should have marked exactly 1 TTL-expired route");

        // Verify the expired route is now unhealthy.
        let healthy: (bool,) = sqlx::query_as(
            "SELECT healthy FROM routes WHERE contributor = $1 AND host = $2 AND name = $3",
        )
        .bind(&contributor)
        .bind(host)
        .bind("ttl-expired")
        .fetch_one(&pool)
        .await
        .expect("fetch expired");
        assert!(!healthy.0, "TTL-expired route should be marked unhealthy");

        // Verify the fresh route is still healthy.
        let healthy: (bool,) = sqlx::query_as(
            "SELECT healthy FROM routes WHERE contributor = $1 AND host = $2 AND name = $3",
        )
        .bind(&contributor)
        .bind(host)
        .bind("fresh")
        .fetch_one(&pool)
        .await
        .expect("fetch fresh");
        assert!(healthy.0, "fresh route should remain healthy");

        // Verify the already-unhealthy route is unchanged.
        let healthy: (bool,) = sqlx::query_as(
            "SELECT healthy FROM routes WHERE contributor = $1 AND host = $2 AND name = $3",
        )
        .bind(&contributor)
        .bind(host)
        .bind("already-unhealthy")
        .fetch_one(&pool)
        .await
        .expect("fetch unhealthy");
        assert!(!healthy.0, "already-unhealthy route should remain unhealthy");

        // Cleanup.
        sqlx::query("DELETE FROM routes WHERE contributor = $1")
            .bind(&contributor)
            .execute(&pool)
            .await
            .ok();
    }

    #[tokio::test]
    async fn reap_expired_deletes_old_last_seen_keeps_fresh() {
        let _url = match db_url() {
            Some(u) => u,
            None => return,
        };
        let pool = pool().await;
        let contributor = unique_contributor("im17-reap");
        let host = "test-host-reap";

        // Insert an old row (last_seen_at = 10 minutes ago).
        sqlx::query(
            r#"INSERT INTO routes (contributor, host, name, backend_type, model, mesh_ip, mesh_port, healthy, last_seen_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, true, now() - interval '10 minutes')"#,
        )
        .bind(&contributor)
        .bind(host)
        .bind("old-backend")
        .bind("llamacpp")
        .bind("qwen2.5-7b")
        .bind("100.64.0.2")
        .bind(8081i32)
        .execute(&pool)
        .await
        .expect("insert old");

        // Insert a fresh row (last_seen_at = now).
        sqlx::query(
            r#"INSERT INTO routes (contributor, host, name, backend_type, model, mesh_ip, mesh_port, healthy, last_seen_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, true, now())"#,
        )
        .bind(&contributor)
        .bind(host)
        .bind("fresh-backend")
        .bind("llamacpp")
        .bind("qwen2.5-7b")
        .bind("100.64.0.3")
        .bind(8082i32)
        .execute(&pool)
        .await
        .expect("insert fresh");

        let deleted = reap_expired(&pool, std::time::Duration::from_secs(300))
            .await
            .expect("reap_expired");

        assert_eq!(deleted, 1, "should have deleted exactly 1 expired row");

        // Verify fresh row remains.
        let count: (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM routes WHERE contributor = $1 AND host = $2",
        )
        .bind(&contributor)
        .bind(host)
        .fetch_one(&pool)
        .await
        .expect("count");
        assert_eq!(count.0, 1, "fresh row should remain");

        let name: (String,) = sqlx::query_as(
            "SELECT name FROM routes WHERE contributor = $1 AND host = $2",
        )
        .bind(&contributor)
        .bind(host)
        .fetch_one(&pool)
        .await
        .expect("fetch name");
        assert_eq!(name.0, "fresh-backend");

        // Cleanup.
        sqlx::query("DELETE FROM routes WHERE contributor = $1")
            .bind(&contributor)
            .execute(&pool)
            .await
            .ok();
    }

    /// Verifies that a panicked spawned task propagates its panic through the
    /// `JoinHandle` as an `Err`, so the caller can detect and log it. This is the
    /// contract that `main.rs` relies on: awaiting the reaper `JoinHandle` in a
    /// `tokio::select!` will surface any panic as a critical error and shut down.
    #[tokio::test]
    async fn join_handle_propagates_panic() {
        let handle = tokio::spawn(async {
            panic!("simulated reaper panic");
        });
        let result = handle.await;
        assert!(result.is_err(), "JoinHandle should propagate panic as Err");
    }

    #[tokio::test]
    async fn reap_expired_deletes_null_last_seen_old_created_at() {
        let _url = match db_url() {
            Some(u) => u,
            None => return,
        };
        let pool = pool().await;
        let contributor = unique_contributor("im17-reap-null");
        let host = "test-host-reap-null";

        // Insert a row with last_seen_at IS NULL and old created_at.
        sqlx::query(
            r#"INSERT INTO routes (contributor, host, name, backend_type, model, mesh_ip, mesh_port, healthy, last_seen_at, created_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, true, NULL, now() - interval '10 minutes')"#,
        )
        .bind(&contributor)
        .bind(host)
        .bind("no-heartbeat-backend")
        .bind("vllm")
        .bind("llama3-8b")
        .bind("100.64.0.4")
        .bind(9090i32)
        .execute(&pool)
        .await
        .expect("insert null last_seen");

        // Insert a row with last_seen_at IS NULL but fresh created_at.
        sqlx::query(
            r#"INSERT INTO routes (contributor, host, name, backend_type, model, mesh_ip, mesh_port, healthy, last_seen_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, true, NULL)"#,
        )
        .bind(&contributor)
        .bind(host)
        .bind("fresh-no-heartbeat")
        .bind("vllm")
        .bind("llama3-8b")
        .bind("100.64.0.5")
        .bind(9091i32)
        .execute(&pool)
        .await
        .expect("insert fresh null last_seen");

        let deleted = reap_expired(&pool, std::time::Duration::from_secs(300))
            .await
            .expect("reap_expired");

        assert_eq!(deleted, 1, "should have deleted exactly 1 expired row with null last_seen");

        // Verify fresh row remains.
        let count: (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM routes WHERE contributor = $1 AND host = $2",
        )
        .bind(&contributor)
        .bind(host)
        .fetch_one(&pool)
        .await
        .expect("count");
        assert_eq!(count.0, 1, "fresh null-last_seen row should remain");

        let name: (String,) = sqlx::query_as(
            "SELECT name FROM routes WHERE contributor = $1 AND host = $2",
        )
        .bind(&contributor)
        .bind(host)
        .fetch_one(&pool)
        .await
        .expect("fetch name");
        assert_eq!(name.0, "fresh-no-heartbeat");

        // Cleanup.
        sqlx::query("DELETE FROM routes WHERE contributor = $1")
            .bind(&contributor)
            .execute(&pool)
            .await
            .ok();
    }
}
