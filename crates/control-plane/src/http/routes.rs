use axum::extract::Path;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;

use crate::state::AppState;

/// GET /routes — bulk list of all currently servable routes.
pub async fn get_routes(
    State(state): State<AppState>,
) -> impl IntoResponse {
    let pool = state.pool.as_ref().expect("pool not initialized");
    match crate::registry::repo::list_servable(pool, state.servable_ttl_secs).await {
        Ok(routes) => Json(routes).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// GET /routes/{contributor}/{host}/{backend} — single-key servable route lookup.
pub async fn get_route(
    Path(key): Path<common::route::RouteKey>,
    State(state): State<AppState>,
) -> Result<Json<crate::registry::repo::ServableRoute>, StatusCode> {
    let pool = state.pool.as_ref().expect("pool not initialized");
    match crate::registry::repo::get_servable_one(pool, &key, state.servable_ttl_secs).await {
        Ok(Some(route)) => Ok(Json(route)),
        Ok(None) => Err(StatusCode::NOT_FOUND),
        Err(_) => Err(StatusCode::INTERNAL_SERVER_ERROR),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::body::Body;
    use axum::http::Request;
    use axum::http::StatusCode;
    use axum::routing::get;
    use axum::Router;
    use sqlx::PgPool;
    use tower::util::ServiceExt;

    use crate::auth::TokenStore;
    use crate::registry::repo::replace_host_backends;
    use crate::registry::repo::apply_heartbeat;
    use crate::state::AppState;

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

    fn make_app(state: AppState) -> Router {
        Router::new()
            .route("/routes", get(super::get_routes))
            .route("/routes/{contributor}/{host}/{backend}", get(super::get_route))
            .with_state(state)
    }

    fn make_state(pool: PgPool) -> AppState {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("tokens.toml");
        std::fs::write(&path, "[tokens]\n").unwrap();
        AppState {
            pool: Some(pool),
            token_store: Arc::new(TokenStore::from_file(&path).unwrap()),
            servable_ttl_secs: 30,
            broker: Arc::new(crate::netbird::FakeBroker::new("sk-fake".to_string())),
        }
    }

    #[tokio::test]
    async fn http_bulk_returns_servable_routes() {
        let _url = match db_url() {
            Some(u) => u,
            None => return,
        };
        let pool = pool().await;
        let contributor = unique_contributor("im16-http-bulk");
        let host = "http-test-host";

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
        apply_heartbeat(&pool, &contributor, host, &hb)
            .await
            .expect("heartbeat");

        let state = make_state(pool.clone());
        let app = make_app(state);
        let req = Request::builder()
            .uri("/routes")
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json.as_array().unwrap().len(), 1);
        assert_eq!(json[0]["contributor"], contributor);
        assert_eq!(json[0]["host"], host);
        assert_eq!(json[0]["backend"], "backend-a");
        assert_eq!(json[0]["type"], "llamacpp");

        sqlx::query("DELETE FROM routes WHERE contributor = $1")
            .bind(&contributor)
            .execute(&pool)
            .await
            .ok();
    }

    #[tokio::test]
    async fn http_single_key_returns_200_for_servable() {
        let _url = match db_url() {
            Some(u) => u,
            None => return,
        };
        let pool = pool().await;
        let contributor = unique_contributor("im16-http-single");
        let host = "http-test-host-single";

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
        apply_heartbeat(&pool, &contributor, host, &hb)
            .await
            .expect("heartbeat");

       let state = make_state(pool.clone());
        let app = make_app(state);
        let uri = format!("/routes/{}/{}/backend-a", contributor, host);
        let req = Request::builder()
            .uri(&uri)
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["backend"], "backend-a");
        assert_eq!(json["type"], "vllm");
        assert_eq!(json["model"], "llama3-8b");

        sqlx::query("DELETE FROM routes WHERE contributor = $1")
            .bind(&contributor)
            .execute(&pool)
            .await
            .ok();
    }

    #[tokio::test]
    async fn http_single_key_returns_404_for_expired() {
        let _url = match db_url() {
            Some(u) => u,
            None => return,
        };
        let pool = pool().await;
        let contributor = unique_contributor("im16-http-404");
        let host = "http-test-host-404";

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
        apply_heartbeat(&pool, &contributor, host, &hb)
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

        let state = make_state(pool.clone());
        let app = make_app(state);
        let uri = format!("/routes/{}/{}/backend-a", contributor, host);
        let req = Request::builder()
            .uri(&uri)
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);

        sqlx::query("DELETE FROM routes WHERE contributor = $1")
            .bind(&contributor)
            .execute(&pool)
            .await
            .ok();
    }

    #[tokio::test]
    async fn http_single_key_returns_404_for_unhealthy() {
        let _url = match db_url() {
            Some(u) => u,
            None => return,
        };
        let pool = pool().await;
        let contributor = unique_contributor("im16-http-unhealthy");
        let host = "http-test-host-unhealthy";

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
        apply_heartbeat(&pool, &contributor, host, &hb)
            .await
            .expect("heartbeat");

        let state = make_state(pool.clone());
        let app = make_app(state);
        let uri = format!("/routes/{}/{}/backend-a", contributor, host);
        let req = Request::builder()
            .uri(&uri)
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);

        sqlx::query("DELETE FROM routes WHERE contributor = $1")
            .bind(&contributor)
            .execute(&pool)
            .await
            .ok();
    }
}
