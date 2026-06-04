use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;

use crate::http::auth::AuthedContributor;
use crate::registry::repo::apply_heartbeat;
use crate::state::AppState;

pub async fn post_heartbeat(
    State(state): State<AppState>,
    AuthedContributor(contributor): AuthedContributor,
    Json(payload): Json<common::registration::HeartbeatPayload>,
) -> impl IntoResponse {
    if let Err(e) = common::registration::validate_heartbeat(&payload) {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({"error": e.to_string()})),
        )
            .into_response();
    }

    match apply_heartbeat(&state.pool, &contributor, &payload.host, &payload.backends).await {
        Ok(()) => StatusCode::OK.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::util::ServiceExt;

    use crate::registry::repo::replace_host_backends;
    use crate::http::router;
    use crate::testutil::{db_url, pool, unique_contributor, make_state};

    fn make_json_request(uri: &str, token: &str, body: &str) -> Request<Body> {
        Request::builder()
            .method("POST")
            .uri(uri)
            .header("Authorization", format!("Bearer {}", token))
            .header("Content-Type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    }

    #[tokio::test]
    async fn heartbeat_updates_healthy_and_last_seen() {
        let _url = match db_url() {
            Some(u) => u,
            None => return,
        };
        let pool = pool().await;
        let contributor = unique_contributor("im15-http-hb");
        let state = make_state("ri_hb1", &contributor, pool.clone());
        let app = router(state);

        // Register a backend first.
        let backends = vec![common::registration::Backend {
            name: "backend-a".into(),
            backend_type: common::registration::BackendType::Llamacpp,
            model: "qwen2.5-7b".into(),
            mesh_ip: "100.64.0.2".into(),
            mesh_port: 8081,
        }];
        replace_host_backends(&pool, &contributor, "host-a", &backends)
            .await
            .expect("register");

        let before_ts: chrono::DateTime<chrono::Utc> = chrono::Utc::now();

        // Heartbeat with healthy=true.
        let body = r#"{"host":"host-a","backends":[{"name":"backend-a","healthy":true}]}"#;
        let req = make_json_request("/heartbeat", "ri_hb1", body);
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        let row: (bool, Option<chrono::DateTime<chrono::Utc>>) = sqlx::query_as(
            "SELECT healthy, last_seen_at FROM routes WHERE contributor = $1 AND host = $2 AND name = $3",
        )
        .bind(&contributor)
        .bind("host-a")
        .bind("backend-a")
        .fetch_one(&pool)
        .await
        .expect("fetch");

        assert!(row.0, "healthy should be true");
        let actual_ts = row.1.expect("last_seen_at should be set");
        assert!(actual_ts >= before_ts, "last_seen_at should have advanced");

        sqlx::query("DELETE FROM routes WHERE contributor = $1")
            .bind(&contributor)
            .execute(&pool)
            .await
            .ok();
    }

    #[tokio::test]
    async fn heartbeat_unknown_name_returns_200_and_creates_no_row() {
        let _url = match db_url() {
            Some(u) => u,
            None => return,
        };
        let pool = pool().await;
        let contributor = unique_contributor("im15-http-unk");
        let state = make_state("ri_hb2", &contributor, pool.clone());
        let app = router(state);

        // Register a backend.
        let backends = vec![common::registration::Backend {
            name: "backend-a".into(),
            backend_type: common::registration::BackendType::Llamacpp,
            model: "qwen2.5-7b".into(),
            mesh_ip: "100.64.0.2".into(),
            mesh_port: 8081,
        }];
        replace_host_backends(&pool, &contributor, "host-b", &backends)
            .await
            .expect("register");

        // Heartbeat for an unknown backend name.
        let body = r#"{"host":"host-b","backends":[{"name":"unknown-backend","healthy":true}]}"#;
        let req = make_json_request("/heartbeat", "ri_hb2", body);
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        let count: (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM routes WHERE contributor = $1 AND host = $2 AND name = $3",
        )
        .bind(&contributor)
        .bind("host-b")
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
    async fn heartbeat_different_host_does_not_affect_other_host() {
        let _url = match db_url() {
            Some(u) => u,
            None => return,
        };
        let pool = pool().await;
        let contributor = unique_contributor("im15-http-host");
        let state = make_state("ri_hb3", &contributor, pool.clone());
        let app = router(state);

        // Register backend on host-x.
        let backends = vec![common::registration::Backend {
            name: "backend-a".into(),
            backend_type: common::registration::BackendType::Llamacpp,
            model: "qwen2.5-7b".into(),
            mesh_ip: "100.64.0.2".into(),
            mesh_port: 8081,
        }];
        replace_host_backends(&pool, &contributor, "host-x", &backends)
            .await
            .expect("register");

        // Heartbeat for host-y (different host) — should not affect host-x.
        let body = r#"{"host":"host-y","backends":[{"name":"backend-a","healthy":true}]}"#;
        let req = make_json_request("/heartbeat", "ri_hb3", body);
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // host-x backend should still be unhealthy.
        let row: (bool,) = sqlx::query_as(
            "SELECT healthy FROM routes WHERE contributor = $1 AND host = $2 AND name = $3",
        )
        .bind(&contributor)
        .bind("host-x")
        .bind("backend-a")
        .fetch_one(&pool)
        .await
        .expect("fetch");
        assert!(!row.0, "host-x backend should still be unhealthy");

        sqlx::query("DELETE FROM routes WHERE contributor = $1")
            .bind(&contributor)
            .execute(&pool)
            .await
            .ok();
    }

    #[tokio::test]
    async fn heartbeat_empty_host_returns_422() {
        let _url = match db_url() {
            Some(u) => u,
            None => return,
        };
        let pool = pool().await;
        let contributor = unique_contributor("im15-hb-val-host");
        let state = make_state("ri_hb_val1", &contributor, pool);
        let app = router(state);

        let body = r#"{"host":"","backends":[{"name":"b","healthy":true}]}"#;
        let req = make_json_request("/heartbeat", "ri_hb_val1", body);
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }

    #[tokio::test]
    async fn heartbeat_empty_backend_name_returns_422() {
        let _url = match db_url() {
            Some(u) => u,
            None => return,
        };
        let pool = pool().await;
        let contributor = unique_contributor("im15-hb-val-name");
        let state = make_state("ri_hb_val2", &contributor, pool);
        let app = router(state);

        let body = r#"{"host":"strix","backends":[{"name":"","healthy":true}]}"#;
        let req = make_json_request("/heartbeat", "ri_hb_val2", body);
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }

    #[tokio::test]
    async fn heartbeat_backend_name_too_long_returns_422() {
        let _url = match db_url() {
            Some(u) => u,
            None => return,
        };
        let pool = pool().await;
        let contributor = unique_contributor("im15-hb-val-long");
        let state = make_state("ri_hb_val3", &contributor, pool);
        let app = router(state);

        let long_name = "a".repeat(129);
        let body = format!(
            r#"{{"host":"strix","backends":[{{"name":"{}","healthy":true}}]}}"#,
            long_name
        );
        let req = make_json_request("/heartbeat", "ri_hb_val3", &body);
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }

    #[tokio::test]
    async fn heartbeat_missing_token_returns_401() {
        let _url = match db_url() {
            Some(u) => u,
            None => return,
        };
        let pool = pool().await;
        let state = make_state("ri_hb4", "alice", pool);
        let app = router(state);

        let body = r#"{"host":"h","backends":[{"name":"b","healthy":true}]}"#;
        let req = Request::builder()
            .method("POST")
            .uri("/heartbeat")
            .header("Content-Type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn heartbeat_invalid_token_returns_401() {
        let _url = match db_url() {
            Some(u) => u,
            None => return,
        };
        let pool = pool().await;
        let state = make_state("ri_hb5", "alice", pool);
        let app = router(state);

        let body = r#"{"host":"h","backends":[{"name":"b","healthy":true}]}"#;
        let req = Request::builder()
            .method("POST")
            .uri("/heartbeat")
            .header("Authorization", "Bearer ri_nonexistent")
            .header("Content-Type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }
}
