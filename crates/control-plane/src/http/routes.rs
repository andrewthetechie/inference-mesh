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
    match crate::registry::repo::list_servable(&state.pool, state.servable_ttl_secs).await {
        Ok(routes) => Json(routes).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// GET /routes/{contributor}/{host}/{backend} — single-key servable route lookup.
pub async fn get_route(
    Path(key): Path<common::route::RouteKey>,
    State(state): State<AppState>,
) -> Result<Json<crate::registry::repo::ServableRoute>, StatusCode> {
    match crate::registry::repo::get_servable_one(&state.pool, &key, state.servable_ttl_secs).await {
        Ok(Some(route)) => Ok(Json(route)),
        Ok(None) => Err(StatusCode::NOT_FOUND),
        Err(_) => Err(StatusCode::INTERNAL_SERVER_ERROR),
    }
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::Request;
    use axum::http::StatusCode;
    use axum::routing::get;
    use axum::Router;
    use tower::util::ServiceExt;

    use crate::registry::repo::replace_host_backends;
    use crate::registry::repo::apply_heartbeat;
    use crate::registry::reaper::mark_ttl_expired_unhealthy;
    use crate::registry::reaper::reap_expired;
    use crate::state::AppState;
    use crate::testutil::{db_url, pool, unique_contributor, TestStateBuilder};
    use std::time::Duration;

    fn make_app(state: AppState) -> Router {
        Router::new()
            .route("/routes", get(super::get_routes))
            .route("/routes/{contributor}/{host}/{backend}", get(super::get_route))
            .with_state(state)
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

        let state = TestStateBuilder::new(pool.clone()).build();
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

       let state = TestStateBuilder::new(pool.clone()).build();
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

        let state = TestStateBuilder::new(pool.clone()).build();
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

        let state = TestStateBuilder::new(pool.clone()).build();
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
    async fn e2e_route_lifecycle() {
        let _url = match db_url() {
            Some(u) => u,
            None => return,
        };
        let pool = pool().await;
        let contributor = unique_contributor("im-e2e-lifecycle");
        let host = "e2e-lifecycle-host";

        // 1. Register: Insert a route row via replace_host_backends.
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

        // 2. Heartbeat: Apply heartbeat to set last_seen_at = now() and healthy = true.
        let hb = vec![common::registration::BackendHealth {
            name: "backend-a".into(),
            healthy: true,
        }];
        apply_heartbeat(&pool, &contributor, host, &hb)
            .await
            .expect("heartbeat");

        // 3. Servable: GET /routes should return the route.
        let state = TestStateBuilder::new(pool.clone()).build();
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

        // 4. TTL Expire: Simulate TTL expiry by backdating last_seen_at.
        sqlx::query(
            "UPDATE routes SET last_seen_at = now() - interval '60 seconds' WHERE contributor = $1 AND host = $2 AND name = $3",
        )
        .bind(&contributor)
        .bind(host)
        .bind("backend-a")
        .execute(&pool)
        .await
        .expect("expire ttl");

        // 5. Marked Unhealthy: mark_ttl_expired_unhealthy should flip healthy to false.
        let marked = mark_ttl_expired_unhealthy(&pool, Duration::from_secs(30))
            .await
            .expect("mark unhealthy");
        assert_eq!(marked, 1, "should have marked exactly 1 route unhealthy");

        // Verify healthy = false in DB.
        let healthy: (bool,) = sqlx::query_as(
            "SELECT healthy FROM routes WHERE contributor = $1 AND host = $2 AND name = $3",
        )
        .bind(&contributor)
        .bind(host)
        .bind("backend-a")
        .fetch_one(&pool)
        .await
        .expect("fetch healthy");
        assert!(!healthy.0, "route should be marked unhealthy");

        // 6. Disappeared: GET /routes should no longer return the route.
        let state = TestStateBuilder::new(pool.clone()).build();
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
        assert_eq!(json.as_array().unwrap().len(), 0, "unhealthy route should not appear in servable list");

        // 7. Grace Period Expire: Simulate past grace window.
        sqlx::query(
            "UPDATE routes SET last_seen_at = now() - interval '10 minutes' WHERE contributor = $1 AND host = $2 AND name = $3",
        )
        .bind(&contributor)
        .bind(host)
        .bind("backend-a")
        .execute(&pool)
        .await
        .expect("expire grace");

        // 8. Hard-Deleted: reap_expired should delete the row.
        let deleted = reap_expired(&pool, Duration::from_secs(300))
            .await
            .expect("reap expired");
        assert_eq!(deleted, 1, "should have deleted exactly 1 expired route");

        // Verify row count is 0.
        let count: (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM routes WHERE contributor = $1 AND host = $2",
        )
        .bind(&contributor)
        .bind(host)
        .fetch_one(&pool)
        .await
        .expect("count");
        assert_eq!(count.0, 0, "route should be hard-deleted");

        // Cleanup.
        sqlx::query("DELETE FROM routes WHERE contributor = $1")
            .bind(&contributor)
            .execute(&pool)
            .await
            .ok();
    }

    #[tokio::test]
    async fn http_bulk_accepts_unauthenticated_request() {
        let _url = match db_url() {
            Some(u) => u,
            None => return,
        };
        let pool = pool().await;

        let state = TestStateBuilder::new(pool.clone()).build();
        let app = make_app(state);
        let req = Request::builder()
            .uri("/routes")
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }
}
