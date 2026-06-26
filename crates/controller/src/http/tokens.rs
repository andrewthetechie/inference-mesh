//! Agent token create/revoke HTTP handlers (`POST /agent-tokens`, `DELETE /agent-tokens/{agent_name}`).

use std::sync::{Arc, Mutex};

use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use common::validate_slug;
use rusqlite::Connection;
use serde::Deserialize;

use crate::agents::AgentRepo;
use crate::auth::Clock;
use crate::config::Config;
use crate::litellm::ModelAvailabilityBoundary;
use crate::tokens::{TokenService, TokenServiceError};

use super::authn::{self, OperatorSessionError};

/// Shared handler dependencies for agent token routes.
#[derive(Clone)]
pub struct TokensAppState {
    pub config: Config,
    pub db: Arc<Mutex<Connection>>,
    pub clock: Arc<dyn Clock>,
    pub availability: Arc<dyn ModelAvailabilityBoundary>,
}

/// Mount agent token routes on the public HTTPS router.
pub fn tokens_router(state: TokensAppState) -> Router {
    Router::new()
        .route("/agent-tokens", post(create_token))
        .route("/agent-tokens/{agent_name}", axum::routing::delete(revoke_token))
        .with_state(state)
}

#[derive(Debug, Deserialize)]
struct CreateTokenRequest {
    agent_name: String,
}

const INVALID_OPERATOR_SESSION_CODE: &str = "invalid_operator_session";
const INVALID_OPERATOR_SESSION_MESSAGE: &str =
    "Operator session is missing, invalid, or expired. Run `agent auth <username>` again.";

#[derive(Debug)]
struct TokenApiError {
    status: StatusCode,
    code: &'static str,
    message: String,
}

impl TokenApiError {
    fn invalid_operator_session() -> Self {
        Self {
            status: StatusCode::UNAUTHORIZED,
            code: INVALID_OPERATOR_SESSION_CODE,
            message: INVALID_OPERATOR_SESSION_MESSAGE.to_owned(),
        }
    }

    fn invalid_agent_name(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            code: "invalid_agent_name",
            message: message.into(),
        }
    }

    fn agent_name_conflict() -> Self {
        Self {
            status: StatusCode::CONFLICT,
            code: "agent_name_conflict",
            message: crate::agents::AGENT_NAME_CONFLICT_MESSAGE.to_owned(),
        }
    }

    fn active_token_exists() -> Self {
        Self {
            status: StatusCode::CONFLICT,
            code: "active_token_exists",
            message: crate::tokens::ACTIVE_TOKEN_EXISTS_MESSAGE.to_owned(),
        }
    }

    fn active_token_not_found() -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            code: "active_token_not_found",
            message: "no active agent token for this agent".to_owned(),
        }
    }

    fn agent_name_not_owned() -> Self {
        Self {
            status: StatusCode::FORBIDDEN,
            code: "agent_name_not_owned",
            message: "agent name is reserved by another operator".to_owned(),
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

impl IntoResponse for TokenApiError {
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

fn map_create_error(err: TokenServiceError) -> TokenApiError {
    match err {
        TokenServiceError::InvalidAgentName(naming_err) => {
            TokenApiError::invalid_agent_name(naming_err.to_string())
        }
        TokenServiceError::AgentNameConflict => TokenApiError::agent_name_conflict(),
        TokenServiceError::ActiveTokenExists => TokenApiError::active_token_exists(),
        TokenServiceError::OperatorNotFound => TokenApiError::invalid_operator_session(),
        other => TokenApiError::internal(other.to_string()),
    }
}

async fn create_token(
    State(state): State<TokensAppState>,
    headers: HeaderMap,
    Json(body): Json<CreateTokenRequest>,
) -> Result<Response, TokenApiError> {
    let bearer = authn::extract_bearer_token(&headers)
        .map_err(|_| TokenApiError::invalid_operator_session())?;
    let conn = state.db.lock().expect("db lock");
    let oidc_subject = authn::resolve_operator_oidc_subject(&conn, state.clock.as_ref(), &bearer)
        .map_err(|err| match err {
            OperatorSessionError::InvalidSession => TokenApiError::invalid_operator_session(),
            OperatorSessionError::Internal(message) => TokenApiError::internal(message),
        })?;

    let created = TokenService::new(&conn, &state.config.agent_token_pepper)
        .create_token(&oidc_subject, &body.agent_name)
        .map_err(map_create_error)?;

    Ok((
        StatusCode::CREATED,
        [(axum::http::header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        created.plaintext_token,
    )
        .into_response())
}

async fn revoke_token(
    State(state): State<TokensAppState>,
    headers: HeaderMap,
    Path(agent_name): Path<String>,
) -> Result<StatusCode, TokenApiError> {
    if let Err(naming_err) = validate_slug("agent_name", &agent_name) {
        return Err(TokenApiError::invalid_agent_name(naming_err.to_string()));
    }

    let bearer = authn::extract_bearer_token(&headers)
        .map_err(|_| TokenApiError::invalid_operator_session())?;
    let conn = state.db.lock().expect("db lock");
    let oidc_subject = authn::resolve_operator_oidc_subject(&conn, state.clock.as_ref(), &bearer)
        .map_err(|err| match err {
            OperatorSessionError::InvalidSession => TokenApiError::invalid_operator_session(),
            OperatorSessionError::Internal(message) => TokenApiError::internal(message),
        })?;

    let ownership = AgentRepo::new(&conn)
        .fetch_by_agent_name(&agent_name)
        .map_err(|err| TokenApiError::internal(err.to_string()))?;

    let Some(ownership) = ownership else {
        return Err(TokenApiError::active_token_not_found());
    };

    if ownership.oidc_subject != oidc_subject {
        return Err(TokenApiError::agent_name_not_owned());
    }

    let revoked = TokenService::new(&conn, &state.config.agent_token_pepper)
        .revoke_token(&oidc_subject, &agent_name)
        .map_err(|err| match err {
            TokenServiceError::NoActiveToken => TokenApiError::active_token_not_found(),
            TokenServiceError::AgentNotFound => TokenApiError::active_token_not_found(),
            other => TokenApiError::internal(other.to_string()),
        })?;

    let now = state
        .clock
        .now(&conn)
        .map_err(|err| TokenApiError::internal(err.to_string()))?;

    state
        .availability
        .remove_for_agent(&conn, revoked.agent_id, &now)
        .map_err(|err| TokenApiError::internal(err.to_string()))?;

    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{AuthStore, StoredSessionStatus};
    use crate::litellm::AvailabilityError;
    use crate::testutil::{test_config, TestDb};
    use crate::tokens::TokenService;
    use crate::FixedClock;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use std::sync::atomic::{AtomicI64, Ordering};
    use tower::ServiceExt;

    const T0: &str = "2025-06-01T12:00:00.000000Z";

    struct RecordingAvailability {
        removed: Arc<AtomicI64>,
    }

    impl RecordingAvailability {
        fn new() -> (Self, Arc<AtomicI64>) {
            let removed = Arc::new(AtomicI64::new(0));
            (
                Self {
                    removed: Arc::clone(&removed),
                },
                removed,
            )
        }
    }

    impl ModelAvailabilityBoundary for RecordingAvailability {
        fn remove_for_agent(
            &self,
            _conn: &Connection,
            agent_id: i64,
            _now: &str,
        ) -> Result<(), AvailabilityError> {
            self.removed.store(agent_id, Ordering::SeqCst);
            Ok(())
        }
    }

    fn complete_session(db: &TestDb, polling_handle: &str, oidc_subject: &str) {
        let store = AuthStore::new(db.connection());
        store
            .create_pending_session("alice", polling_handle, "state-1", "nonce-1", T0)
            .expect("create session");
        store
            .complete("state-1", oidc_subject, "Alice", T0)
            .expect("complete session");
    }

    fn test_app(db: &TestDb, availability: Arc<dyn ModelAvailabilityBoundary>) -> Router {
        let config = test_config(db.canonical_path());
        tokens_router(TokensAppState {
            config,
            db: Arc::new(Mutex::new(db.open_second_handle())),
            clock: Arc::new(FixedClock::new(T0)),
            availability,
        })
    }

    async fn json_body(response: axum::response::Response) -> serde_json::Value {
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes();
        serde_json::from_slice(&bytes).expect("json body")
    }

    async fn text_body(response: axum::response::Response) -> String {
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes();
        String::from_utf8(bytes.to_vec()).expect("utf8 body")
    }

    fn auth_header(handle: &str) -> String {
        format!("Bearer {handle}")
    }

    #[tokio::test]
    async fn create_token_returns_plaintext_201() {
        let db = TestDb::new();
        complete_session(&db, "poll-alice", "sub-alice");
        let app = test_app(&db, Arc::new(crate::litellm::NoopModelAvailabilityRemover));

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/agent-tokens")
                    .header("content-type", "application/json")
                    .header("authorization", auth_header("poll-alice"))
                    .body(Body::from(r#"{"agent_name":"alice-workstation"}"#))
                    .unwrap(),
            )
            .await
            .expect("create");

        assert_eq!(resp.status(), StatusCode::CREATED);
        assert_eq!(
            resp.headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok()),
            Some("text/plain; charset=utf-8")
        );
        let token = text_body(resp).await;
        assert!(token.starts_with(crate::tokens::TOKEN_PREFIX));
    }

    #[tokio::test]
    async fn create_token_missing_bearer_returns_401() {
        let db = TestDb::new();
        let app = test_app(&db, Arc::new(crate::litellm::NoopModelAvailabilityRemover));

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/agent-tokens")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"agent_name":"alice-workstation"}"#))
                    .unwrap(),
            )
            .await
            .expect("create");

        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        let body = json_body(resp).await;
        assert_eq!(body["error"]["code"], "invalid_operator_session");
        assert_eq!(body["error"]["message"], INVALID_OPERATOR_SESSION_MESSAGE);
    }

    #[tokio::test]
    async fn create_token_pending_session_returns_401() {
        let db = TestDb::new();
        db.seed_operator("sub-alice", "Alice");
        AuthStore::new(db.connection())
            .create_pending_session("alice", "poll-pending", "state-1", "nonce-1", T0)
            .expect("pending");

        let app = test_app(&db, Arc::new(crate::litellm::NoopModelAvailabilityRemover));
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/agent-tokens")
                    .header("content-type", "application/json")
                    .header("authorization", auth_header("poll-pending"))
                    .body(Body::from(r#"{"agent_name":"alice-workstation"}"#))
                    .unwrap(),
            )
            .await
            .expect("create");

        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            json_body(resp).await["error"]["code"],
            "invalid_operator_session"
        );
    }

    #[tokio::test]
    async fn create_token_invalid_agent_name_returns_400() {
        let db = TestDb::new();
        complete_session(&db, "poll-alice", "sub-alice");
        let app = test_app(&db, Arc::new(crate::litellm::NoopModelAvailabilityRemover));

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/agent-tokens")
                    .header("content-type", "application/json")
                    .header("authorization", auth_header("poll-alice"))
                    .body(Body::from(r#"{"agent_name":"Bad_Name"}"#))
                    .unwrap(),
            )
            .await
            .expect("create");

        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            json_body(resp).await["error"]["code"],
            "invalid_agent_name"
        );
    }

    #[tokio::test]
    async fn create_token_cross_owner_conflict_returns_409() {
        let db = TestDb::new();
        let alice_id = db.seed_operator("sub-alice", "Alice");
        db.seed_operator("sub-bob", "Bob");
        db.seed_agent("alice-workstation", alice_id);
        complete_session(&db, "poll-bob", "sub-bob");

        let app = test_app(&db, Arc::new(crate::litellm::NoopModelAvailabilityRemover));
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/agent-tokens")
                    .header("content-type", "application/json")
                    .header("authorization", auth_header("poll-bob"))
                    .body(Body::from(r#"{"agent_name":"alice-workstation"}"#))
                    .unwrap(),
            )
            .await
            .expect("create");

        assert_eq!(resp.status(), StatusCode::CONFLICT);
        assert_eq!(
            json_body(resp).await["error"]["code"],
            "agent_name_conflict"
        );
    }

    #[tokio::test]
    async fn create_token_active_token_exists_returns_409() {
        let db = TestDb::new();
        complete_session(&db, "poll-alice", "sub-alice");
        TokenService::new(db.connection(), "test-pepper")
            .create_token("sub-alice", "alice-workstation")
            .expect("seed token");

        let app = test_app(&db, Arc::new(crate::litellm::NoopModelAvailabilityRemover));
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/agent-tokens")
                    .header("content-type", "application/json")
                    .header("authorization", auth_header("poll-alice"))
                    .body(Body::from(r#"{"agent_name":"alice-workstation"}"#))
                    .unwrap(),
            )
            .await
            .expect("create");

        assert_eq!(resp.status(), StatusCode::CONFLICT);
        assert_eq!(
            json_body(resp).await["error"]["code"],
            "active_token_exists"
        );
    }

    #[tokio::test]
    async fn revoke_token_returns_204_and_invokes_availability_boundary() {
        let db = TestDb::new();
        complete_session(&db, "poll-alice", "sub-alice");
        let created = TokenService::new(db.connection(), "test-pepper")
            .create_token("sub-alice", "alice-workstation")
            .expect("create");

        let (availability, removed) = RecordingAvailability::new();
        let app = test_app(&db, Arc::new(availability));

        let resp = app
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri("/agent-tokens/alice-workstation")
                    .header("authorization", auth_header("poll-alice"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("revoke");

        assert_eq!(resp.status(), StatusCode::NO_CONTENT);
        assert_eq!(removed.load(Ordering::SeqCst), created.agent_id);
        assert!(matches!(
            TokenService::new(db.connection(), "test-pepper")
                .verify_token(&created.plaintext_token),
            Err(crate::tokens::TokenVerifyError::Revoked)
        ));
    }

    #[tokio::test]
    async fn revoke_token_wrong_owner_returns_403() {
        let db = TestDb::new();
        let alice_id = db.seed_operator("sub-alice", "Alice");
        db.seed_operator("sub-bob", "Bob");
        db.seed_agent("alice-workstation", alice_id);
        TokenService::new(db.connection(), "test-pepper")
            .create_token("sub-alice", "alice-workstation")
            .expect("alice token");
        complete_session(&db, "poll-bob", "sub-bob");

        let app = test_app(&db, Arc::new(crate::litellm::NoopModelAvailabilityRemover));
        let resp = app
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri("/agent-tokens/alice-workstation")
                    .header("authorization", auth_header("poll-bob"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("revoke");

        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            json_body(resp).await["error"]["code"],
            "agent_name_not_owned"
        );
    }

    #[tokio::test]
    async fn revoke_token_no_active_token_returns_404() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        complete_session(&db, "poll-alice", "sub-alice");
        db.seed_agent("alice-workstation", operator_id);

        let app = test_app(&db, Arc::new(crate::litellm::NoopModelAvailabilityRemover));
        let resp = app
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri("/agent-tokens/alice-workstation")
                    .header("authorization", auth_header("poll-alice"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("revoke");

        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            json_body(resp).await["error"]["code"],
            "active_token_not_found"
        );
    }

    #[tokio::test]
    async fn revoke_token_unknown_agent_returns_404() {
        let db = TestDb::new();
        complete_session(&db, "poll-alice", "sub-alice");

        let app = test_app(&db, Arc::new(crate::litellm::NoopModelAvailabilityRemover));
        let resp = app
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri("/agent-tokens/missing-agent")
                    .header("authorization", auth_header("poll-alice"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("revoke");

        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            json_body(resp).await["error"]["code"],
            "active_token_not_found"
        );
    }

    #[tokio::test]
    async fn revoke_token_invalid_agent_name_returns_400() {
        let db = TestDb::new();
        complete_session(&db, "poll-alice", "sub-alice");
        let app = test_app(&db, Arc::new(crate::litellm::NoopModelAvailabilityRemover));

        let resp = app
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri("/agent-tokens/Bad_Name")
                    .header("authorization", auth_header("poll-alice"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("revoke");

        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            json_body(resp).await["error"]["code"],
            "invalid_agent_name"
        );
    }

    #[tokio::test]
    async fn completed_session_past_expiry_returns_401() {
        let db = TestDb::new();
        complete_session(&db, "poll-alice", "sub-alice");

        let config = test_config(db.canonical_path());
        let app = tokens_router(TokensAppState {
            config,
            db: Arc::new(Mutex::new(db.open_second_handle())),
            clock: Arc::new(FixedClock::new("2025-06-01T12:10:01.000000Z")),
            availability: Arc::new(crate::litellm::NoopModelAvailabilityRemover),
        });

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/agent-tokens")
                    .header("content-type", "application/json")
                    .header("authorization", auth_header("poll-alice"))
                    .body(Body::from(r#"{"agent_name":"alice-workstation"}"#))
                    .unwrap(),
            )
            .await
            .expect("create");

        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            json_body(resp).await["error"]["code"],
            "invalid_operator_session"
        );

        let session = AuthStore::new(db.connection())
            .fetch_by_oidc_state("state-1")
            .expect("session");
        assert_eq!(session.status, StoredSessionStatus::Completed);
    }
}
