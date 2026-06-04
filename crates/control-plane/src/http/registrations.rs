use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;

use crate::http::auth::AuthedContributor;
use crate::registry::RegistryError;
use crate::registry::repo::replace_host_backends;
use crate::state::AppState;

pub async fn put_registrations(
    State(state): State<AppState>,
    AuthedContributor(contributor): AuthedContributor,
    Json(payload): Json<common::registration::RegistrationPayload>,
) -> impl IntoResponse {
    if let Err(e) = common::registration::validate_registration(&payload) {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({"error": e.to_string()})),
        )
            .into_response();
    }

    match replace_host_backends(&state.pool, &contributor, &payload.host, &payload.backends).await {
        Ok(()) => Json(serde_json::json!({"ok": true})).into_response(),
        Err(RegistryError::DuplicateBackendName(name)) => (
            StatusCode::CONFLICT,
            Json(serde_json::json!({"error": format!("duplicate backend name: {}", name)})),
        )
            .into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::util::ServiceExt;

    use crate::http::router;
    use crate::testutil::{db_url, pool, unique_contributor, make_state};

    fn make_json_request(uri: &str, token: &str, body: &str) -> Request<Body> {
        Request::builder()
            .method("PUT")
            .uri(uri)
            .header("Authorization", format!("Bearer {}", token))
            .header("Content-Type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    }

    fn make_registration_body(host: &str, backends: &[(&str, &str, &str, &str, u16)]) -> String {
        let backends_json: Vec<String> = backends
            .iter()
            .map(|(name, bt, model, ip, port)| {
                format!(
                    r#"{{"name":"{}","type":"{}","model":"{}","mesh_ip":"{}","mesh_port":{}}}"#,
                    name, bt, model, ip, port
                )
            })
            .collect();
        format!(
            r#"{{"host":"{}","backends":[{}]}}"#,
            host,
            backends_json.join(",")
        )
    }

    #[tokio::test]
    async fn register_two_backends_returns_200_and_rows_present() {
        let _url = match db_url() {
            Some(u) => u,
            None => return,
        };
        let pool = pool().await;
        let contributor = unique_contributor("im14-reg");
        let state = make_state("ri_test1", &contributor, pool.clone());
        let app = router(state);

        let body = make_registration_body(
            "host-a",
            &[
                ("backend-a", "llamacpp", "qwen2.5-7b", "100.64.0.2", 8081),
                ("backend-b", "vllm", "llama3-8b", "100.64.0.3", 9090),
            ],
        );

        let req = make_json_request("/registrations", "ri_test1", &body);
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT name, model FROM routes WHERE contributor = $1 AND host = $2",
        )
        .bind(&contributor)
        .bind("host-a")
        .fetch_all(&pool)
        .await
        .expect("fetch");

        assert_eq!(rows.len(), 2);

        sqlx::query("DELETE FROM routes WHERE contributor = $1")
            .bind(&contributor)
            .execute(&pool)
            .await
            .ok();
    }

    #[tokio::test]
    async fn contributor_comes_from_token_not_body() {
        let _url = match db_url() {
            Some(u) => u,
            None => return,
        };
        let pool = pool().await;
        // Token resolves to "aherrington"
        let state = make_state("ri_test2", "aherrington", pool.clone());
        let app = router(state);

        let body = make_registration_body(
            "host-b",
            &[("my-backend", "llamacpp", "qwen2.5-7b", "100.64.0.2", 8081)],
        );

        let req = make_json_request("/registrations", "ri_test2", &body);
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // Row should be under "aherrington", not anything else
        let count: (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM routes WHERE contributor = $1 AND host = $2",
        )
        .bind("aherrington")
        .bind("host-b")
        .fetch_one(&pool)
        .await
        .expect("fetch");
        assert_eq!(count.0, 1);

        sqlx::query("DELETE FROM routes WHERE contributor = 'aherrington'")
            .execute(&pool)
            .await
            .ok();
    }

    #[tokio::test]
    async fn duplicate_backend_name_returns_409() {
        let _url = match db_url() {
            Some(u) => u,
            None => return,
        };
        let pool = pool().await;
        let contributor = unique_contributor("im14-dup");
        let state = make_state("ri_test3", &contributor, pool.clone());
        let app = router(state);

        let body = make_registration_body(
            "host-c",
            &[
                ("same", "llamacpp", "m1", "100.64.0.2", 8081),
                ("same", "vllm", "m2", "100.64.0.3", 9090),
            ],
        );

        let req = make_json_request("/registrations", "ri_test3", &body);
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::CONFLICT);

        let count: (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM routes WHERE contributor = $1 AND host = $2",
        )
        .bind(&contributor)
        .bind("host-c")
        .fetch_one(&pool)
        .await
        .expect("fetch");
        assert_eq!(count.0, 0);

        sqlx::query("DELETE FROM routes WHERE contributor = $1")
            .bind(&contributor)
            .execute(&pool)
            .await
            .ok();
    }

    #[tokio::test]
    async fn same_name_different_hosts_is_accepted() {
        let _url = match db_url() {
            Some(u) => u,
            None => return,
        };
        let pool = pool().await;
        let contributor = unique_contributor("im14-multihost");
        let state = make_state("ri_test4", &contributor, pool.clone());
        let app = router(state);

        let body1 = make_registration_body(
            "host-x",
            &[("shared-name", "llamacpp", "m1", "100.64.0.2", 8081)],
        );
        let req1 = make_json_request("/registrations", "ri_test4", &body1);
        let resp1 = app.clone().oneshot(req1).await.unwrap();
        assert_eq!(resp1.status(), StatusCode::OK);

        let body2 = make_registration_body(
            "host-y",
            &[("shared-name", "vllm", "m2", "100.64.0.3", 9090)],
        );
        let req2 = make_json_request("/registrations", "ri_test4", &body2);
        let resp2 = app.oneshot(req2).await.unwrap();
        assert_eq!(resp2.status(), StatusCode::OK);

        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT host, name FROM routes WHERE contributor = $1 AND name = $2",
        )
        .bind(&contributor)
        .bind("shared-name")
        .fetch_all(&pool)
        .await
        .expect("fetch");
        assert_eq!(rows.len(), 2);

        sqlx::query("DELETE FROM routes WHERE contributor = $1")
            .bind(&contributor)
            .execute(&pool)
            .await
            .ok();
    }

    #[tokio::test]
    async fn missing_token_returns_401() {
        let _url = match db_url() {
            Some(u) => u,
            None => return,
        };
        let pool = pool().await;
        let state = make_state("ri_test5", "alice", pool);
        let app = router(state);

        let body = r#"{"host":"h","backends":[]}"#;
        let req = Request::builder()
            .method("PUT")
            .uri("/registrations")
            .header("Content-Type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn invalid_token_returns_401() {
        let _url = match db_url() {
            Some(u) => u,
            None => return,
        };
        let pool = pool().await;
        let state = make_state("ri_test5", "alice", pool);
        let app = router(state);

        let body = r#"{"host":"h","backends":[]}"#;
        let req = Request::builder()
            .method("PUT")
            .uri("/registrations")
            .header("Authorization", "Bearer ri_nonexistent")
            .header("Content-Type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn registration_empty_host_returns_422() {
        let _url = match db_url() {
            Some(u) => u,
            None => return,
        };
        let pool = pool().await;
        let contributor = unique_contributor("im14-val-empty-host");
        let state = make_state("ri_val1", &contributor, pool);
        let app = router(state);

        let body = r#"{"host":"","backends":[{"name":"b","type":"llamacpp","model":"m","mesh_ip":"100.64.0.2","mesh_port":8081}]}"#;
        let req = make_json_request("/registrations", "ri_val1", body);
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }

    #[tokio::test]
    async fn registration_empty_backend_name_returns_422() {
        let _url = match db_url() {
            Some(u) => u,
            None => return,
        };
        let pool = pool().await;
        let contributor = unique_contributor("im14-val-empty-name");
        let state = make_state("ri_val2", &contributor, pool);
        let app = router(state);

        let body = r#"{"host":"strix","backends":[{"name":"","type":"llamacpp","model":"m","mesh_ip":"100.64.0.2","mesh_port":8081}]}"#;
        let req = make_json_request("/registrations", "ri_val2", body);
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }

    #[tokio::test]
    async fn registration_backend_name_too_long_returns_422() {
        let _url = match db_url() {
            Some(u) => u,
            None => return,
        };
        let pool = pool().await;
        let contributor = unique_contributor("im14-val-long-name");
        let state = make_state("ri_val3", &contributor, pool);
        let app = router(state);

        let long_name = "a".repeat(129);
        let body = format!(
            r#"{{"host":"strix","backends":[{{"name":"{}","type":"llamacpp","model":"m","mesh_ip":"100.64.0.2","mesh_port":8081}}]}}"#,
            long_name
        );
        let req = make_json_request("/registrations", "ri_val3", &body);
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }

    #[tokio::test]
    async fn registration_malformed_ip_returns_422() {
        let _url = match db_url() {
            Some(u) => u,
            None => return,
        };
        let pool = pool().await;
        let contributor = unique_contributor("im14-val-ip");
        let state = make_state("ri_val4", &contributor, pool);
        let app = router(state);

        let body = r#"{"host":"strix","backends":[{"name":"b","type":"llamacpp","model":"m","mesh_ip":"not-an-ip","mesh_port":8081}]}"#;
        let req = make_json_request("/registrations", "ri_val4", body);
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }

    #[tokio::test]
    async fn registration_port_zero_returns_422() {
        let _url = match db_url() {
            Some(u) => u,
            None => return,
        };
        let pool = pool().await;
        let contributor = unique_contributor("im14-val-port0");
        let state = make_state("ri_val5", &contributor, pool);
        let app = router(state);

        let body = r#"{"host":"strix","backends":[{"name":"b","type":"llamacpp","model":"m","mesh_ip":"100.64.0.2","mesh_port":0}]}"#;
        let req = make_json_request("/registrations", "ri_val5", body);
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }

    #[tokio::test]
    async fn empty_backends_deregisters_host() {
        let _url = match db_url() {
            Some(u) => u,
            None => return,
        };
        let pool = pool().await;
        let contributor = unique_contributor("im14-empty");
        let state = make_state("ri_test6", &contributor, pool.clone());
        let app = router(state);

        // First register a backend
        let body1 = make_registration_body(
            "host-d",
            &[("backend-a", "llamacpp", "m1", "100.64.0.2", 8081)],
        );
        let req1 = make_json_request("/registrations", "ri_test6", &body1);
        let resp1 = app.clone().oneshot(req1).await.unwrap();
        assert_eq!(resp1.status(), StatusCode::OK);

        // Now deregister with empty backends
        let body2 = r#"{"host":"host-d","backends":[]}"#;
        let req2 = make_json_request("/registrations", "ri_test6", body2);
        let resp2 = app.oneshot(req2).await.unwrap();
        assert_eq!(resp2.status(), StatusCode::OK);

        let count: (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM routes WHERE contributor = $1 AND host = $2",
        )
        .bind(&contributor)
        .bind("host-d")
        .fetch_one(&pool)
        .await
        .expect("fetch");
        assert_eq!(count.0, 0);

        sqlx::query("DELETE FROM routes WHERE contributor = $1")
            .bind(&contributor)
            .execute(&pool)
            .await
            .ok();
    }
}
