//! Agent enrollment HTTP handler (`POST /enroll`).

use std::sync::{Arc, Mutex};

use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use common::{EnrollRequest, EnrollResponse, validate_slug};
use rusqlite::Connection;

use crate::config::Config;
use crate::netbird::{CreatedSetupKey, NetbirdBroker, NetbirdBrokerError};
use crate::tokens::{TokenService, TokenVerifyError};

use super::authn;

/// Boundary for NetBird setup-key creation (mockable in tests).
pub trait SetupKeyBroker: Send + Sync {
    fn create_setup_key(
        &self,
        agent_name: &str,
    ) -> Result<CreatedSetupKey, NetbirdBrokerError>;
}

impl SetupKeyBroker for NetbirdBroker {
    fn create_setup_key(
        &self,
        agent_name: &str,
    ) -> Result<CreatedSetupKey, NetbirdBrokerError> {
        NetbirdBroker::create_setup_key(self, agent_name)
    }
}

/// Shared handler dependencies for agent enrollment.
#[derive(Clone)]
pub struct EnrollAppState {
    pub config: Config,
    pub db: Arc<Mutex<Connection>>,
    pub broker: Arc<dyn SetupKeyBroker>,
}

/// Mount agent enrollment routes on the public HTTPS router.
pub fn enroll_router(state: EnrollAppState) -> Router {
    Router::new()
        .route("/enroll", post(enroll))
        .with_state(state)
}

const INVALID_AGENT_TOKEN_CODE: &str = "invalid_agent_token";
const INVALID_AGENT_TOKEN_MESSAGE: &str =
    "Agent token is missing, invalid, or revoked. Create a new token with `agent auth`.";

#[derive(Debug)]
struct EnrollApiError {
    status: StatusCode,
    code: &'static str,
    message: String,
}

impl EnrollApiError {
    fn invalid_agent_token() -> Self {
        Self {
            status: StatusCode::UNAUTHORIZED,
            code: INVALID_AGENT_TOKEN_CODE,
            message: INVALID_AGENT_TOKEN_MESSAGE.to_owned(),
        }
    }

    fn invalid_agent_name(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            code: "invalid_agent_name",
            message: message.into(),
        }
    }

    fn agent_name_mismatch() -> Self {
        Self {
            status: StatusCode::FORBIDDEN,
            code: "agent_name_mismatch",
            message: "agent name does not match the authenticated token".to_owned(),
        }
    }

    fn netbird_unavailable() -> Self {
        Self {
            status: StatusCode::BAD_GATEWAY,
            code: "netbird_unavailable",
            message: "NetBird setup key could not be created".to_owned(),
        }
    }

    fn internal(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            code: "internal_error",
            message: message.into(),
        }
    }
}

impl IntoResponse for EnrollApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(serde_json::json!({
                "error": {
                    "code": self.code,
                    "message": self.message,
                }
            })),
        )
            .into_response()
    }
}

fn map_verify_error(err: TokenVerifyError) -> EnrollApiError {
    match err {
        TokenVerifyError::InvalidFormat
        | TokenVerifyError::NotFound
        | TokenVerifyError::Revoked => EnrollApiError::invalid_agent_token(),
        TokenVerifyError::Sqlite(err) => EnrollApiError::internal(err.to_string()),
    }
}

async fn enroll(
    State(state): State<EnrollAppState>,
    headers: HeaderMap,
    Json(body): Json<EnrollRequest>,
) -> Result<Json<EnrollResponse>, EnrollApiError> {
    if let Err(naming_err) = validate_slug("agent_name", &body.agent_name) {
        return Err(EnrollApiError::invalid_agent_name(naming_err.to_string()));
    }

    let bearer = authn::extract_bearer_token(&headers)
        .map_err(|_| EnrollApiError::invalid_agent_token())?;
    let conn = state.db.lock().expect("db lock");

    let verified = TokenService::new(&conn, &state.config.agent_token_pepper)
        .verify_token(&bearer)
        .map_err(map_verify_error)?;

    if verified.agent_name != body.agent_name {
        return Err(EnrollApiError::agent_name_mismatch());
    }

    let created = state
        .broker
        .create_setup_key(&body.agent_name)
        .map_err(|_| EnrollApiError::netbird_unavailable())?;

    Ok(Json(EnrollResponse {
        setup_key: created.setup_key,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::netbird::HttpResponse;
    use crate::testutil::{test_config, TestDb};
    use crate::tokens::TokenService;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use serde_json::Value;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tower::ServiceExt;

    struct MockBroker {
        setup_key: Result<CreatedSetupKey, NetbirdBrokerError>,
        calls: Arc<AtomicUsize>,
        last_agent_name: Arc<Mutex<Option<String>>>,
    }

    impl MockBroker {
        fn success(setup_key: &str) -> (Self, Arc<AtomicUsize>, Arc<Mutex<Option<String>>>) {
            let calls = Arc::new(AtomicUsize::new(0));
            let last_agent_name = Arc::new(Mutex::new(None));
            (
                Self {
                    setup_key: Ok(CreatedSetupKey {
                        setup_key: setup_key.to_owned(),
                    }),
                    calls: Arc::clone(&calls),
                    last_agent_name: Arc::clone(&last_agent_name),
                },
                calls,
                last_agent_name,
            )
        }

        fn failure(err: NetbirdBrokerError) -> Self {
            Self {
                setup_key: Err(err),
                calls: Arc::new(AtomicUsize::new(0)),
                last_agent_name: Arc::new(Mutex::new(None)),
            }
        }
    }

    impl SetupKeyBroker for MockBroker {
        fn create_setup_key(
            &self,
            agent_name: &str,
        ) -> Result<CreatedSetupKey, NetbirdBrokerError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            *self.last_agent_name.lock().expect("lock") = Some(agent_name.to_owned());
            self.setup_key.clone()
        }
    }

    fn test_app(db: &TestDb, broker: Arc<dyn SetupKeyBroker>) -> Router {
        let config = test_config(db.canonical_path());
        enroll_router(EnrollAppState {
            config,
            db: Arc::new(Mutex::new(db.open_second_handle())),
            broker,
        })
    }

    async fn json_body(response: axum::response::Response) -> Value {
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes();
        serde_json::from_slice(&bytes).expect("json body")
    }

    fn auth_header(token: &str) -> String {
        format!("Bearer {token}")
    }

    fn seed_token(db: &TestDb, oidc_subject: &str, agent_name: &str) -> String {
        TokenService::new(db.connection(), "test-pepper")
            .create_token(oidc_subject, agent_name)
            .expect("create token")
            .plaintext_token
    }

    #[tokio::test]
    async fn enroll_returns_setup_key_200() {
        let db = TestDb::new();
        db.seed_operator("sub-alice", "Alice");
        let token = seed_token(&db, "sub-alice", "alice-workstation");
        let (broker, calls, last_agent_name) = MockBroker::success("setup-key-abc");
        let app = test_app(&db, Arc::new(broker));

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/enroll")
                    .header("content-type", "application/json")
                    .header("authorization", auth_header(&token))
                    .body(Body::from(r#"{"agent_name":"alice-workstation"}"#))
                    .unwrap(),
            )
            .await
            .expect("enroll");

        assert_eq!(resp.status(), StatusCode::OK);
        let body = json_body(resp).await;
        assert_eq!(body["setup_key"], "setup-key-abc");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            *last_agent_name.lock().expect("lock"),
            Some("alice-workstation".to_owned())
        );
    }

    #[tokio::test]
    async fn enroll_missing_bearer_returns_401() {
        let db = TestDb::new();
        let app = test_app(&db, Arc::new(MockBroker::failure(NetbirdBrokerError::MissingKey)));

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/enroll")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"agent_name":"alice-workstation"}"#))
                    .unwrap(),
            )
            .await
            .expect("enroll");

        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        let body = json_body(resp).await;
        assert_eq!(body["error"]["code"], INVALID_AGENT_TOKEN_CODE);
        assert_eq!(body["error"]["message"], INVALID_AGENT_TOKEN_MESSAGE);
    }

    #[tokio::test]
    async fn enroll_invalid_token_returns_401() {
        let db = TestDb::new();
        let app = test_app(&db, Arc::new(MockBroker::failure(NetbirdBrokerError::MissingKey)));

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/enroll")
                    .header("content-type", "application/json")
                    .header(
                        "authorization",
                        auth_header("llmr_agent_deadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef"),
                    )
                    .body(Body::from(r#"{"agent_name":"alice-workstation"}"#))
                    .unwrap(),
            )
            .await
            .expect("enroll");

        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            json_body(resp).await["error"]["code"],
            INVALID_AGENT_TOKEN_CODE
        );
    }

    #[tokio::test]
    async fn enroll_revoked_token_returns_401() {
        let db = TestDb::new();
        db.seed_operator("sub-alice", "Alice");
        let created = TokenService::new(db.connection(), "test-pepper")
            .create_token("sub-alice", "alice-workstation")
            .expect("create");
        TokenService::new(db.connection(), "test-pepper")
            .revoke_token("sub-alice", "alice-workstation")
            .expect("revoke");

        let app = test_app(&db, Arc::new(MockBroker::failure(NetbirdBrokerError::MissingKey)));
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/enroll")
                    .header("content-type", "application/json")
                    .header("authorization", auth_header(&created.plaintext_token))
                    .body(Body::from(r#"{"agent_name":"alice-workstation"}"#))
                    .unwrap(),
            )
            .await
            .expect("enroll");

        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            json_body(resp).await["error"]["code"],
            INVALID_AGENT_TOKEN_CODE
        );
    }

    #[tokio::test]
    async fn enroll_invalid_agent_name_returns_400() {
        let db = TestDb::new();
        db.seed_operator("sub-alice", "Alice");
        let token = seed_token(&db, "sub-alice", "alice-workstation");
        let (broker, _, _) = MockBroker::success("setup-key");
        let app = test_app(&db, Arc::new(broker));

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/enroll")
                    .header("content-type", "application/json")
                    .header("authorization", auth_header(&token))
                    .body(Body::from(r#"{"agent_name":"Bad_Name"}"#))
                    .unwrap(),
            )
            .await
            .expect("enroll");

        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            json_body(resp).await["error"]["code"],
            "invalid_agent_name"
        );
    }

    #[tokio::test]
    async fn enroll_agent_name_mismatch_returns_403() {
        let db = TestDb::new();
        db.seed_operator("sub-alice", "Alice");
        let token = seed_token(&db, "sub-alice", "alice-workstation");
        let (broker, calls, _) = MockBroker::success("setup-key");
        let app = test_app(&db, Arc::new(broker));

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/enroll")
                    .header("content-type", "application/json")
                    .header("authorization", auth_header(&token))
                    .body(Body::from(r#"{"agent_name":"other-workstation"}"#))
                    .unwrap(),
            )
            .await
            .expect("enroll");

        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            json_body(resp).await["error"]["code"],
            "agent_name_mismatch"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn enroll_netbird_unavailable_returns_502() {
        let db = TestDb::new();
        db.seed_operator("sub-alice", "Alice");
        let token = seed_token(&db, "sub-alice", "alice-workstation");
        let broker = MockBroker::failure(NetbirdBrokerError::UnexpectedStatus { status: 503 });
        let app = test_app(&db, Arc::new(broker));

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/enroll")
                    .header("content-type", "application/json")
                    .header("authorization", auth_header(&token))
                    .body(Body::from(r#"{"agent_name":"alice-workstation"}"#))
                    .unwrap(),
            )
            .await
            .expect("enroll");

        assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
        assert_eq!(
            json_body(resp).await["error"]["code"],
            "netbird_unavailable"
        );
    }

    #[tokio::test]
    async fn enroll_with_recording_http_client() {
        use crate::netbird::{HttpClient, HttpClientError, NetbirdBroker};
        use std::sync::Mutex;

        struct RecordingClient {
            last_agent_name: Arc<Mutex<Option<String>>>,
        }

        impl HttpClient for RecordingClient {
            fn post_json(
                &self,
                _url: &str,
                _authorization: &str,
                body: &Value,
            ) -> Result<HttpResponse, HttpClientError> {
                *self.last_agent_name.lock().expect("lock") =
                    body["name"].as_str().map(str::to_owned);
                Ok(HttpResponse {
                    status: 200,
                    body: r#"{"key":"broker-setup-key"}"#.to_owned(),
                })
            }
        }

        let db = TestDb::new();
        db.seed_operator("sub-alice", "Alice");
        let token = seed_token(&db, "sub-alice", "alice-workstation");

        let last_agent_name = Arc::new(Mutex::new(None));
        let mut config = test_config(db.canonical_path());
        config.netbird_management_url = "https://netbird.test.example".to_owned();
        config.netbird_management_token = "test-netbird-token".to_owned();
        let broker = NetbirdBroker::with_client(
            &config,
            Arc::new(RecordingClient {
                last_agent_name: Arc::clone(&last_agent_name),
            }),
        )
        .expect("broker");

        let app = enroll_router(EnrollAppState {
            config,
            db: Arc::new(Mutex::new(db.open_second_handle())),
            broker: Arc::new(broker),
        });

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/enroll")
                    .header("content-type", "application/json")
                    .header("authorization", auth_header(&token))
                    .body(Body::from(r#"{"agent_name":"alice-workstation"}"#))
                    .unwrap(),
            )
            .await
            .expect("enroll");

        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(json_body(resp).await["setup_key"], "broker-setup-key");
        assert_eq!(
            *last_agent_name.lock().expect("lock"),
            Some("llmr-enroll-alice-workstation".to_owned())
        );
    }
}
