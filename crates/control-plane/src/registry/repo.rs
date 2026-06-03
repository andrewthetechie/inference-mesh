use std::collections::HashSet;

use serde::Serialize;
use sqlx::PgPool;

use crate::registry::RegistryError;

/// JSON response shape for a servable route.
#[derive(Debug, Clone, Serialize)]
pub struct ServableRoute {
    pub contributor: String,
    pub host: String,
    #[serde(rename = "backend")]
    pub name: String,
    pub mesh_ip: String,
    pub mesh_port: i32,
    #[serde(rename = "type")]
    pub backend_type: String,
    pub model: String,
}

/// Returns all routes that are currently servable: healthy AND last_seen within the window.
pub async fn list_servable(pool: &PgPool, window_secs: u64) -> Result<Vec<ServableRoute>, RegistryError> {
    let rows: Vec<(String, String, String, String, i32, String, String)> = sqlx::query_as(
        r#"SELECT contributor, host, name, mesh_ip, mesh_port, backend_type, model
           FROM routes
           WHERE healthy = true
             AND last_seen_at IS NOT NULL
             AND last_seen_at > now() - (interval '1 second' * $1)
           ORDER BY contributor, host, name"#,
    )
    .bind(window_secs as i64)
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(|(contributor, host, name, mesh_ip, mesh_port, backend_type, model)| ServableRoute {
            contributor,
            host,
            name,
            mesh_ip,
            mesh_port,
            backend_type,
            model,
        })
        .collect())
}

/// Returns a single servable route by its route key, or None if absent/unservable.
pub async fn get_servable_one(
    pool: &PgPool,
    key: &common::route::RouteKey,
    window_secs: u64,
) -> Result<Option<ServableRoute>, RegistryError> {
    let row: Option<(String, String, i32, String, String)> = sqlx::query_as(
        r#"SELECT name, mesh_ip, mesh_port, backend_type, model
           FROM routes
           WHERE contributor = $1
             AND host = $2
             AND name = $3
             AND healthy = true
             AND last_seen_at IS NOT NULL
             AND last_seen_at > now() - (interval '1 second' * $4)"#,
    )
    .bind(&key.contributor)
    .bind(&key.host)
    .bind(&key.backend)
    .bind(window_secs as i64)
    .fetch_optional(pool)
    .await?;

    Ok(row.map(|(name, mesh_ip, mesh_port, backend_type, model)| ServableRoute {
        contributor: key.contributor.clone(),
        host: key.host.clone(),
        name,
        mesh_ip,
        mesh_port,
        backend_type,
        model,
    }))
}

pub async fn apply_heartbeat(
    pool: &PgPool,
    contributor: &str,
    host: &str,
    backends: &[common::registration::BackendHealth],
) -> Result<(), RegistryError> {
    let mut tx = pool.begin().await?;

    for b in backends {
        sqlx::query(
            r#"UPDATE routes SET healthy = $1, last_seen_at = now()
               WHERE contributor = $2 AND host = $3 AND name = $4"#,
        )
        .bind(b.healthy)
        .bind(contributor)
        .bind(host)
        .bind(&b.name)
        .execute(&mut *tx)
        .await?;
    }

    tx.commit().await?;
    Ok(())
}

pub async fn replace_host_backends(
    pool: &PgPool,
    contributor: &str,
    host: &str,
    backends: &[common::registration::Backend],
) -> Result<(), RegistryError> {
    // 1. Validate backend name uniqueness within the submitted list.
    let mut seen = HashSet::new();
    for b in backends {
        if !seen.insert(b.name.clone()) {
            return Err(RegistryError::DuplicateBackendName(b.name.clone()));
        }
    }

    // 2. Begin a single transaction for the entire operation.
    let mut tx = pool.begin().await?;

    // 3. Upsert each backend.
    for b in backends {
        let backend_type_str = match b.backend_type {
            common::registration::BackendType::Llamacpp => "llamacpp",
            common::registration::BackendType::Vllm => "vllm",
        };

        sqlx::query(
            r#"INSERT INTO routes
               (contributor, host, name, backend_type, model, mesh_ip, mesh_port, healthy, last_seen_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, false, now())
               ON CONFLICT (contributor, host, name)
               DO UPDATE SET
                   backend_type = EXCLUDED.backend_type,
                   model = EXCLUDED.model,
                   mesh_ip = EXCLUDED.mesh_ip,
                   mesh_port = EXCLUDED.mesh_port"#,
        )
        .bind(contributor)
        .bind(host)
        .bind(&b.name)
        .bind(backend_type_str)
        .bind(&b.model)
        .bind(&b.mesh_ip)
        .bind(b.mesh_port as i32)
        .execute(&mut *tx)
        .await?;
    }

    // 4. Delete backends absent from the full-state body.
    //    Empty backends ⇒ deregister-all for (contributor, host).
    let names: Vec<&str> = backends.iter().map(|b| b.name.as_str()).collect();
    if names.is_empty() {
        sqlx::query("DELETE FROM routes WHERE contributor = $1 AND host = $2")
            .bind(contributor)
            .bind(host)
            .execute(&mut *tx)
            .await?;
    } else {
        sqlx::query(
            "DELETE FROM routes WHERE contributor = $1 AND host = $2 AND name <> ALL($3)",
        )
        .bind(contributor)
        .bind(host)
        .bind(&names)
        .execute(&mut *tx)
        .await?;
    }

    tx.commit().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use sqlx::PgPool;

    use crate::registry::repo::replace_host_backends;
    use crate::registry::RegistryError;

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

    #[tokio::test]
    async fn insert_new_host_verifies_rows() {
        let _url = match db_url() {
            Some(u) => u,
            None => return,
        };
        let pool = pool().await;
        let contributor = unique_contributor("im13-insert");
        let host = "test-host-1";

        let backends = vec![
            common::registration::Backend {
                name: "backend-a".into(),
                backend_type: common::registration::BackendType::Llamacpp,
                model: "qwen2.5-7b".into(),
                mesh_ip: "100.64.0.2".into(),
                mesh_port: 8081,
            },
            common::registration::Backend {
                name: "backend-b".into(),
                backend_type: common::registration::BackendType::Vllm,
                model: "llama3-8b".into(),
                mesh_ip: "100.64.0.3".into(),
                mesh_port: 9090,
            },
        ];

        replace_host_backends(&pool, &contributor, host, &backends)
            .await
            .expect("replace_host_backends");

        let rows: Vec<(String, String, String, String, i32, bool)> = sqlx::query_as(
            "SELECT name, backend_type, model, mesh_ip, mesh_port, healthy FROM routes WHERE contributor = $1 AND host = $2",
        )
        .bind(&contributor)
        .bind(host)
        .fetch_all(&pool)
        .await
        .expect("fetch");

        assert_eq!(rows.len(), 2);

        let a = &rows[0];
        let b = &rows[1];
        let (first, second) = if a.0 == "backend-a" { (a, b) } else { (b, a) };

        assert_eq!(first.0, "backend-a");
        assert_eq!(first.1, "llamacpp");
        assert_eq!(first.2, "qwen2.5-7b");
        assert_eq!(first.3, "100.64.0.2");
        assert_eq!(first.4, 8081);
        assert!(!first.5);

        assert_eq!(second.0, "backend-b");
        assert_eq!(second.1, "vllm");
        assert_eq!(second.2, "llama3-8b");
        assert_eq!(second.3, "100.64.0.3");
        assert_eq!(second.4, 9090);
        assert!(!second.5);

        sqlx::query("DELETE FROM routes WHERE contributor = $1")
            .bind(&contributor)
            .execute(&pool)
            .await
            .ok();
    }

    #[tokio::test]
    async fn reconcile_omitted_backend_deletes_only_that_row() {
        let _url = match db_url() {
            Some(u) => u,
            None => return,
        };
        let pool = pool().await;
        let contributor = unique_contributor("im13-reconcile");
        let host = "test-host-2";

        let initial = vec![
            common::registration::Backend {
                name: "backend-a".into(),
                backend_type: common::registration::BackendType::Llamacpp,
                model: "qwen2.5-7b".into(),
                mesh_ip: "100.64.0.2".into(),
                mesh_port: 8081,
            },
            common::registration::Backend {
                name: "backend-b".into(),
                backend_type: common::registration::BackendType::Vllm,
                model: "llama3-8b".into(),
                mesh_ip: "100.64.0.3".into(),
                mesh_port: 9090,
            },
        ];

        replace_host_backends(&pool, &contributor, host, &initial)
            .await
            .expect("initial register");

        // Re-register omitting backend-b.
        let updated = vec![common::registration::Backend {
            name: "backend-a".into(),
            backend_type: common::registration::BackendType::Llamacpp,
            model: "qwen2.5-7b-updated".into(),
            mesh_ip: "100.64.0.2".into(),
            mesh_port: 8081,
        }];

        replace_host_backends(&pool, &contributor, host, &updated)
            .await
            .expect("re-register");

        let count: (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM routes WHERE contributor = $1 AND host = $2",
        )
        .bind(&contributor)
        .bind(host)
        .fetch_one(&pool)
        .await
        .expect("count");

        assert_eq!(count.0, 1);

        let row: (String, String) = sqlx::query_as(
            "SELECT name, model FROM routes WHERE contributor = $1 AND host = $2",
        )
        .bind(&contributor)
        .bind(host)
        .fetch_one(&pool)
        .await
        .expect("fetch");

        assert_eq!(row.0, "backend-a");
        assert_eq!(row.1, "qwen2.5-7b-updated");

        sqlx::query("DELETE FROM routes WHERE contributor = $1")
            .bind(&contributor)
            .execute(&pool)
            .await
            .ok();
    }

    #[tokio::test]
    async fn empty_backends_deletes_all_for_host() {
        let _url = match db_url() {
            Some(u) => u,
            None => return,
        };
        let pool = pool().await;
        let contributor = unique_contributor("im13-empty");
        let host = "test-host-3";

        let initial = vec![
            common::registration::Backend {
                name: "backend-a".into(),
                backend_type: common::registration::BackendType::Llamacpp,
                model: "qwen2.5-7b".into(),
                mesh_ip: "100.64.0.2".into(),
                mesh_port: 8081,
            },
            common::registration::Backend {
                name: "backend-b".into(),
                backend_type: common::registration::BackendType::Vllm,
                model: "llama3-8b".into(),
                mesh_ip: "100.64.0.3".into(),
                mesh_port: 9090,
            },
        ];

        replace_host_backends(&pool, &contributor, host, &initial)
            .await
            .expect("initial register");

        let count: (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM routes WHERE contributor = $1 AND host = $2",
        )
        .bind(&contributor)
        .bind(host)
        .fetch_one(&pool)
        .await
        .expect("count before");
        assert_eq!(count.0, 2);

        replace_host_backends(&pool, &contributor, host, &[])
            .await
            .expect("deregister all");

        let count: (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM routes WHERE contributor = $1 AND host = $2",
        )
        .bind(&contributor)
        .bind(host)
        .fetch_one(&pool)
        .await
        .expect("count after");
        assert_eq!(count.0, 0);
    }

    #[tokio::test]
    async fn duplicate_backend_name_returns_error_and_writes_nothing() {
        let _url = match db_url() {
            Some(u) => u,
            None => return,
        };
        let pool = pool().await;
        let contributor = unique_contributor("im13-dup");
        let host = "test-host-4";

        let backends = vec![
            common::registration::Backend {
                name: "same-name".into(),
                backend_type: common::registration::BackendType::Llamacpp,
                model: "model1".into(),
                mesh_ip: "100.64.0.2".into(),
                mesh_port: 8081,
            },
            common::registration::Backend {
                name: "same-name".into(),
                backend_type: common::registration::BackendType::Vllm,
                model: "model2".into(),
                mesh_ip: "100.64.0.3".into(),
                mesh_port: 9090,
            },
        ];

        let err = replace_host_backends(&pool, &contributor, host, &backends)
            .await
            .expect_err("should return error");

        match &err {
            RegistryError::DuplicateBackendName(name) => {
                assert_eq!(name, "same-name");
            }
            _ => panic!("expected DuplicateBackendName, got {:?}", err),
        }

        let count: (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM routes WHERE contributor = $1 AND host = $2",
        )
        .bind(&contributor)
        .bind(host)
        .fetch_one(&pool)
        .await
        .expect("count");
        assert_eq!(count.0, 0);
    }

    #[tokio::test]
    async fn re_register_preserves_healthy_and_last_seen() {
        let _url = match db_url() {
            Some(u) => u,
            None => return,
        };
        let pool = pool().await;
        let contributor = unique_contributor("im13-health");
        let host = "test-host-5";

        let backends = vec![common::registration::Backend {
            name: "backend-a".into(),
            backend_type: common::registration::BackendType::Llamacpp,
            model: "qwen2.5-7b".into(),
            mesh_ip: "100.64.0.2".into(),
            mesh_port: 8081,
        }];

        replace_host_backends(&pool, &contributor, host, &backends)
            .await
            .expect("initial register");

        // Directly set the row to healthy=true and last_seen_at to a specific value.
        let preserved_ts: chrono::DateTime<chrono::Utc> = chrono::Utc::now();
        sqlx::query(
            "UPDATE routes SET healthy = true, last_seen_at = $1 WHERE contributor = $2 AND host = $3 AND name = $4",
        )
        .bind(preserved_ts)
        .bind(&contributor)
        .bind(host)
        .bind("backend-a")
        .execute(&pool)
        .await
        .expect("update health");

        // Re-register the same backend.
        replace_host_backends(&pool, &contributor, host, &backends)
            .await
            .expect("re-register");

        let row: (bool, Option<chrono::DateTime<chrono::Utc>>) = sqlx::query_as(
            "SELECT healthy, last_seen_at FROM routes WHERE contributor = $1 AND host = $2 AND name = $3",
        )
        .bind(&contributor)
        .bind(host)
        .bind("backend-a")
        .fetch_one(&pool)
        .await
        .expect("fetch");

        assert!(row.0, "healthy should still be true after re-register");
        assert!(
            row.1.is_some(),
            "last_seen_at should still be set after re-register"
        );
        let actual_ts = row.1.unwrap();
        assert_eq!(
            actual_ts.timestamp(),
            preserved_ts.timestamp(),
            "last_seen_at should not change on re-register"
        );

        sqlx::query("DELETE FROM routes WHERE contributor = $1")
            .bind(&contributor)
            .execute(&pool)
            .await
            .ok();
    }

    #[tokio::test]
    async fn heartbeat_updates_healthy_and_last_seen() {
        let _url = match db_url() {
            Some(u) => u,
            None => return,
        };
        let pool = pool().await;
        let contributor = unique_contributor("im15-hb");
        let host = "test-host-hb";

        // Register a backend first.
        let backends = vec![common::registration::Backend {
            name: "backend-a".into(),
            backend_type: common::registration::BackendType::Llamacpp,
            model: "qwen2.5-7b".into(),
            mesh_ip: "100.64.0.2".into(),
            mesh_port: 8081,
        }];
        replace_host_backends(&pool, &contributor, host, &backends)
            .await
            .expect("register");

        let before_ts: chrono::DateTime<chrono::Utc> = chrono::Utc::now();

        // Heartbeat with healthy=true.
        let hb = vec![common::registration::BackendHealth {
            name: "backend-a".into(),
            healthy: true,
        }];
        super::apply_heartbeat(&pool, &contributor, host, &hb)
            .await
            .expect("heartbeat");

        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        let row: (bool, Option<chrono::DateTime<chrono::Utc>>) = sqlx::query_as(
            "SELECT healthy, last_seen_at FROM routes WHERE contributor = $1 AND host = $2 AND name = $3",
        )
        .bind(&contributor)
        .bind(host)
        .bind("backend-a")
        .fetch_one(&pool)
        .await
        .expect("fetch");

        assert!(row.0, "healthy should be true");
        let actual_ts = row.1.expect("last_seen_at should be set");
        assert!(actual_ts >= before_ts, "last_seen_at should have advanced");

        // Heartbeat an unknown backend name — should be a no-op (no row created).
        let hb_unknown = vec![common::registration::BackendHealth {
            name: "unknown-backend".into(),
            healthy: true,
        }];
        super::apply_heartbeat(&pool, &contributor, host, &hb_unknown)
            .await
            .expect("heartbeat unknown");

        let count: (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM routes WHERE contributor = $1 AND host = $2 AND name = $3",
        )
        .bind(&contributor)
        .bind(host)
        .bind("unknown-backend")
        .fetch_one(&pool)
        .await
        .expect("count");
        assert_eq!(count.0, 0, "unknown backend should not create a row");

        sqlx::query("DELETE FROM routes WHERE contributor = $1")
            .bind(&contributor)
            .execute(&pool)
            .await
            .ok();
    }

    #[tokio::test]
    async fn heartbeat_only_affects_authed_contributor() {
        let _url = match db_url() {
            Some(u) => u,
            None => return,
        };
        let pool = pool().await;
        let contributor1 = unique_contributor("im15-hb1");
        let contributor2 = unique_contributor("im15-hb2");
        let host = "shared-host-hb";

        // Both contributors register the same backend name on the same host.
        let backends = vec![common::registration::Backend {
            name: "backend-a".into(),
            backend_type: common::registration::BackendType::Llamacpp,
            model: "qwen2.5-7b".into(),
            mesh_ip: "100.64.0.2".into(),
            mesh_port: 8081,
        }];
        replace_host_backends(&pool, &contributor1, host, &backends)
            .await
            .expect("register c1");
        replace_host_backends(&pool, &contributor2, host, &backends)
            .await
            .expect("register c2");

        // Initially both are unhealthy (registration sets healthy=false).
        let hb = vec![common::registration::BackendHealth {
            name: "backend-a".into(),
            healthy: true,
        }];
        super::apply_heartbeat(&pool, &contributor1, host, &hb)
            .await
            .expect("heartbeat c1");

        // contributor1's row should be healthy.
        let row1: (bool,) = sqlx::query_as(
            "SELECT healthy FROM routes WHERE contributor = $1 AND host = $2 AND name = $3",
        )
        .bind(&contributor1)
        .bind(host)
        .bind("backend-a")
        .fetch_one(&pool)
        .await
        .expect("fetch c1");
        assert!(row1.0, "c1 should be healthy");

        // contributor2's row should still be unhealthy.
        let row2: (bool,) = sqlx::query_as(
            "SELECT healthy FROM routes WHERE contributor = $1 AND host = $2 AND name = $3",
        )
        .bind(&contributor2)
        .bind(host)
        .bind("backend-a")
        .fetch_one(&pool)
        .await
        .expect("fetch c2");
        assert!(!row2.0, "c2 should still be unhealthy");

        sqlx::query("DELETE FROM routes WHERE contributor = $1 OR contributor = $2")
            .bind(&contributor1)
            .bind(&contributor2)
            .execute(&pool)
            .await
            .ok();
    }

    #[tokio::test]
    async fn heartbeat_atomicity_partial_failure_rolls_back_all_updates() {
        let _url = match db_url() {
            Some(u) => u,
            None => return,
        };
        let pool = pool().await;
        let contributor = unique_contributor("im15-hb-atomic");
        let host = "test-host-hb-atomic";

        // Register two backends.
        let backends = vec![
            common::registration::Backend {
                name: "backend-a".into(),
                backend_type: common::registration::BackendType::Llamacpp,
                model: "qwen2.5-7b".into(),
                mesh_ip: "100.64.0.2".into(),
                mesh_port: 8081,
            },
            common::registration::Backend {
                name: "backend-b".into(),
                backend_type: common::registration::BackendType::Vllm,
                model: "llama3-8b".into(),
                mesh_ip: "100.64.0.3".into(),
                mesh_port: 9090,
            },
        ];
        replace_host_backends(&pool, &contributor, host, &backends)
            .await
            .expect("register");

        // Heartbeat both backends to establish a baseline.
        let hb = vec![
            common::registration::BackendHealth {
                name: "backend-a".into(),
                healthy: true,
            },
            common::registration::BackendHealth {
                name: "backend-b".into(),
                healthy: true,
            },
        ];
        super::apply_heartbeat(&pool, &contributor, host, &hb)
            .await
            .expect("initial heartbeat");

        // Record state before the failing heartbeat.
        let before: Vec<(String, bool, Option<chrono::DateTime<chrono::Utc>>)> = sqlx::query_as(
            "SELECT name, healthy, last_seen_at FROM routes WHERE contributor = $1 AND host = $2 ORDER BY name",
        )
        .bind(&contributor)
        .bind(host)
        .fetch_all(&pool)
        .await
        .expect("fetch before");

        assert_eq!(before.len(), 2);
        let ts_a = before[0].2.expect("backend-a last_seen_at");
        let ts_b = before[1].2.expect("backend-b last_seen_at");

        // Small sleep so a successful update would produce a newer timestamp.
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;

        // Create a trigger that raises an error when backend-b is updated.
        sqlx::query(
            r#"CREATE OR REPLACE FUNCTION fail_backend_b_update()
               RETURNS trigger AS $$
               BEGIN
                   IF NEW.name = 'backend-b' THEN
                       RAISE EXCEPTION 'simulated failure for backend-b';
                   END IF;
                   RETURN NEW;
               END;
               $$ LANGUAGE plpgsql"#,
        )
        .execute(&pool)
        .await
        .expect("create trigger function");

        sqlx::query(
            "CREATE TRIGGER trg_fail_backend_b BEFORE UPDATE ON routes FOR EACH ROW EXECUTE FUNCTION fail_backend_b_update()",
        )
        .execute(&pool)
        .await
        .expect("create trigger");

        // Heartbeat should fail because backend-b's UPDATE triggers an error.
        let hb_fail = vec![
            common::registration::BackendHealth {
                name: "backend-a".into(),
                healthy: true,
            },
            common::registration::BackendHealth {
                name: "backend-b".into(),
                healthy: true,
            },
        ];
        let result = super::apply_heartbeat(&pool, &contributor, host, &hb_fail).await;
        assert!(result.is_err(), "heartbeat should fail due to trigger");

        // Drop the trigger so subsequent queries work.
        sqlx::query("DROP TRIGGER IF EXISTS trg_fail_backend_b ON routes")
            .execute(&pool)
            .await
            .ok();
        sqlx::query("DROP FUNCTION IF EXISTS fail_backend_b_update()")
            .execute(&pool)
            .await
            .ok();

        // Verify neither backend's row changed (transaction rolled back).
        let after: Vec<(String, bool, Option<chrono::DateTime<chrono::Utc>>)> = sqlx::query_as(
            "SELECT name, healthy, last_seen_at FROM routes WHERE contributor = $1 AND host = $2 ORDER BY name",
        )
        .bind(&contributor)
        .bind(host)
        .fetch_all(&pool)
        .await
        .expect("fetch after");

        assert_eq!(after.len(), 2);
        assert_eq!(after[0].0, "backend-a");
        assert_eq!(after[1].0, "backend-b");

        // backend-a should NOT have been updated (timestamp unchanged).
        let after_ts_a = after[0].2.expect("backend-a last_seen_at after");
        assert_eq!(
            after_ts_a, ts_a,
            "backend-a should not have been updated — transaction must have rolled back"
        );

        // backend-b should NOT have been updated either.
        let after_ts_b = after[1].2.expect("backend-b last_seen_at after");
        assert_eq!(
            after_ts_b, ts_b,
            "backend-b should not have been updated"
        );

        sqlx::query("DELETE FROM routes WHERE contributor = $1")
            .bind(&contributor)
            .execute(&pool)
            .await
            .ok();
    }

    #[tokio::test]
    async fn servable_fresh_healthy_row_present_in_bulk_and_single() {
        let _url = match db_url() {
            Some(u) => u,
            None => return,
        };
        let pool = pool().await;
        let contributor = unique_contributor("im16-servable");
        let host = "test-host-servable";

        let backends = vec![common::registration::Backend {
            name: "backend-a".into(),
            backend_type: common::registration::BackendType::Llamacpp,
            model: "qwen2.5-7b".into(),
            mesh_ip: "100.64.0.2".into(),
            mesh_port: 8081,
        }];
        replace_host_backends(&pool, &contributor, host, &backends)
            .await
            .expect("register");

        let hb = vec![common::registration::BackendHealth {
            name: "backend-a".into(),
            healthy: true,
        }];
        super::apply_heartbeat(&pool, &contributor, host, &hb)
            .await
            .expect("heartbeat");

        let bulk = super::list_servable(&pool, 30).await.expect("list_servable");
        assert_eq!(bulk.len(), 1);
        assert_eq!(bulk[0].contributor, contributor);
        assert_eq!(bulk[0].host, host);
        assert_eq!(bulk[0].name, "backend-a");
        assert_eq!(bulk[0].mesh_ip, "100.64.0.2");
        assert_eq!(bulk[0].mesh_port, 8081);
        assert_eq!(bulk[0].backend_type, "llamacpp");
        assert_eq!(bulk[0].model, "qwen2.5-7b");

        let key = common::route::RouteKey::new(&contributor, host, "backend-a");
        let single = super::get_servable_one(&pool, &key, 30)
            .await
            .expect("get_servable_one");
        assert!(single.is_some());
        let single = single.unwrap();
        assert_eq!(single.name, "backend-a");

        let json = serde_json::to_value(&bulk[0]).expect("serialize");
        assert!(json.get("contributor").is_some(), "missing contributor key");
        assert!(json.get("host").is_some(), "missing host key");
        assert!(json.get("backend").is_some(), "missing backend key");
        assert!(json.get("mesh_ip").is_some(), "missing mesh_ip key");
        assert!(json.get("mesh_port").is_some(), "missing mesh_port key");
        assert!(json.get("type").is_some(), "missing type key");
        assert!(json.get("model").is_some(), "missing model key");
        assert_eq!(json["backend"], "backend-a");
        assert_eq!(json["type"], "llamacpp");

        sqlx::query("DELETE FROM routes WHERE contributor = $1")
            .bind(&contributor)
            .execute(&pool)
            .await
            .ok();
    }

    #[tokio::test]
    async fn servable_expired_last_seen_excluded_from_both() {
        let _url = match db_url() {
            Some(u) => u,
            None => return,
        };
        let pool = pool().await;
        let contributor = unique_contributor("im16-expired");
        let host = "test-host-expired";

        let backends = vec![common::registration::Backend {
            name: "backend-a".into(),
            backend_type: common::registration::BackendType::Vllm,
            model: "llama3-8b".into(),
            mesh_ip: "100.64.0.3".into(),
            mesh_port: 9090,
        }];
        replace_host_backends(&pool, &contributor, host, &backends)
            .await
            .expect("register");

        let hb = vec![common::registration::BackendHealth {
            name: "backend-a".into(),
            healthy: true,
        }];
        super::apply_heartbeat(&pool, &contributor, host, &hb)
            .await
            .expect("heartbeat");

        sqlx::query(
            "UPDATE routes SET last_seen_at = now() - interval '60 seconds' WHERE contributor = $1 AND host = $2 AND name = $3",
        )
        .bind(&contributor)
        .bind(host)
        .bind("backend-a")
        .execute(&pool)
        .await
        .expect("expire");

        let bulk = super::list_servable(&pool, 30).await.expect("list_servable");
        assert!(
            bulk.is_empty(),
            "expired route should not appear in bulk"
        );

        let key = common::route::RouteKey::new(&contributor, host, "backend-a");
        let single = super::get_servable_one(&pool, &key, 30)
            .await
            .expect("get_servable_one");
        assert!(
            single.is_none(),
            "expired route should return None from single-key lookup"
        );

        sqlx::query("DELETE FROM routes WHERE contributor = $1")
            .bind(&contributor)
            .execute(&pool)
            .await
            .ok();
    }

    #[tokio::test]
    async fn servable_unhealthy_excluded_from_both() {
        let _url = match db_url() {
            Some(u) => u,
            None => return,
        };
        let pool = pool().await;
        let contributor = unique_contributor("im16-unhealthy");
        let host = "test-host-unhealthy";

        let backends = vec![common::registration::Backend {
            name: "backend-a".into(),
            backend_type: common::registration::BackendType::Llamacpp,
            model: "qwen2.5-7b".into(),
            mesh_ip: "100.64.0.2".into(),
            mesh_port: 8081,
        }];
        replace_host_backends(&pool, &contributor, host, &backends)
            .await
            .expect("register");

        let hb = vec![common::registration::BackendHealth {
            name: "backend-a".into(),
            healthy: false,
        }];
        super::apply_heartbeat(&pool, &contributor, host, &hb)
            .await
            .expect("heartbeat unhealthy");

        let bulk = super::list_servable(&pool, 30).await.expect("list_servable");
        assert!(
            bulk.is_empty(),
            "unhealthy route should not appear in bulk"
        );

        let key = common::route::RouteKey::new(&contributor, host, "backend-a");
        let single = super::get_servable_one(&pool, &key, 30)
            .await
            .expect("get_servable_one");
        assert!(
            single.is_none(),
            "unhealthy route should return None from single-key lookup"
        );

        sqlx::query("DELETE FROM routes WHERE contributor = $1")
            .bind(&contributor)
            .execute(&pool)
            .await
            .ok();
    }
}
