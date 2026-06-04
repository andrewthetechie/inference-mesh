use axum::extract::State;
use axum::http::StatusCode;
use axum::Json;

use crate::http::auth::AuthedContributor;
use crate::state::AppState;

pub async fn post_enroll(
    AuthedContributor(contributor): AuthedContributor,
    State(state): State<AppState>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    let broker = state.broker.as_ref().ok_or_else(|| {
        StatusCode::SERVICE_UNAVAILABLE
    })?;

    let setup_key = broker
        .mint_setup_key(&contributor)
        .await
        .map_err(|_| StatusCode::BAD_GATEWAY)?;

    Ok(Json(serde_json::json!({
        "setup_key": setup_key.key,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::netbird::{BrokerError, FakeBroker, SetupKeyBroker};
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use axum::routing::post;
    use sqlx::PgPool;
    use std::sync::Arc;
    use tower::util::ServiceExt;

    fn test_state(token: &str, handle: &str, broker: Option<FakeBroker>) -> AppState {
        let pool_url = std::env::var("DATABASE_URL").unwrap_or("postgres://localhost/test".to_string());
        let pool = PgPool::connect_lazy(&pool_url).expect("connect_lazy");
        let mut builder = crate::testutil::TestStateBuilder::new(pool).token(token, handle);
        if let Some(b) = broker {
            builder = builder.broker(Arc::new(b) as Arc<dyn SetupKeyBroker>);
        } else {
            builder = builder.no_broker();
        }
        builder.build()
    }

    fn make_request(uri: &str, auth: Option<&str>) -> Request<Body> {
        let mut builder = Request::builder()
            .method("POST")
            .uri(uri);
        if let Some(a) = auth {
            builder = builder.header("Authorization", a);
        }
        builder.body(Body::empty()).unwrap()
    }

    #[tokio::test]
    async fn enroll_returns_setup_key() {
        let broker = Some(FakeBroker::new("sk-test-abc123".to_string()));
        let state = test_state("ri_test", "alice", broker);
        let app = axum::Router::new()
            .route("/enroll", post(post_enroll))
            .with_state(state);

        let req = make_request("/enroll", Some("Bearer ri_test"));
        let resp = app.oneshot(req).await.unwrap();

        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["setup_key"], "sk-test-abc123");
    }

    #[tokio::test]
    async fn enroll_broker_failure_returns_502() {
        let broker = Some(FakeBroker::failing(BrokerError::Unexpected("simulated failure".into())));
        let state = test_state("ri_test", "alice", broker);
        let app = axum::Router::new()
            .route("/enroll", post(post_enroll))
            .with_state(state);

        let req = make_request("/enroll", Some("Bearer ri_test"));
        let resp = app.oneshot(req).await.unwrap();

        assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
    }

    #[tokio::test]
    async fn enroll_missing_token_returns_401() {
        let broker = Some(FakeBroker::new("sk-test".to_string()));
        let state = test_state("ri_test", "alice", broker);
        let app = axum::Router::new()
            .route("/enroll", post(post_enroll))
            .with_state(state);

        let req = make_request("/enroll", None);
        let resp = app.oneshot(req).await.unwrap();

        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn enroll_invalid_token_returns_401() {
        let broker = Some(FakeBroker::new("sk-test".to_string()));
        let state = test_state("ri_test", "alice", broker);
        let app = axum::Router::new()
            .route("/enroll", post(post_enroll))
            .with_state(state);

        let req = make_request("/enroll", Some("Bearer ri_invalid"));
        let resp = app.oneshot(req).await.unwrap();

        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn enroll_no_broker_returns_503() {
        let state = test_state("ri_test", "alice", None);
        let app = axum::Router::new()
            .route("/enroll", post(post_enroll))
            .with_state(state);

        let req = make_request("/enroll", Some("Bearer ri_test"));
        let resp = app.oneshot(req).await.unwrap();

        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    }
}
