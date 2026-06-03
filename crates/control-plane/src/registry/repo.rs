use std::collections::HashSet;

use sqlx::PgPool;

use crate::registry::RegistryError;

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
}
