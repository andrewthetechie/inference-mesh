pub mod auth;
mod enroll;
mod heartbeat;
mod registrations;
mod routes;

use axum::{routing::get, routing::post, routing::put, Json, Router};

use crate::state::AppState;

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/enroll", post(enroll::post_enroll))
        .route("/routes", get(routes::get_routes))
        .route("/routes/{contributor}/{host}/{backend}", get(routes::get_route))
        .route("/registrations", put(registrations::put_registrations))
        .route("/heartbeat", post(heartbeat::post_heartbeat))
        .with_state(state)
}

async fn healthz() -> Json<serde_json::Value> {
    Json(serde_json::json!({"status": "ok"}))
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use axum::routing::get;
    use tower::util::ServiceExt;

    use super::healthz;

    #[tokio::test]
    async fn healthz_returns_200() {
        let app = axum::Router::new().route("/healthz", get(healthz));
        let req = Request::builder()
            .uri("/healthz")
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["status"], "ok");
    }
}
