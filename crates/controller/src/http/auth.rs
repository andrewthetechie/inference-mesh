//! OIDC auth session HTTP handlers (`/auth/start`, `/auth/callback`, `/auth/poll`).

use std::sync::{Arc, Mutex};

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::auth::{
    build_authorization_url, AuthStore, AuthStoreError, Clock, CodeExchanger, IdTokenVerifier,
    PollStatus, TokenGenerator,
};
use crate::config::Config;

/// Shared handler dependencies.
#[derive(Clone)]
pub struct AppState {
    pub config: Config,
    pub db: Arc<Mutex<Connection>>,
    pub clock: Arc<dyn Clock>,
    pub exchanger: Arc<dyn CodeExchanger>,
    pub verifier: Arc<dyn IdTokenVerifier>,
    pub tokens: Arc<dyn TokenGenerator>,
}

/// Mount OIDC auth routes on the public HTTPS router.
pub fn auth_router(state: AppState) -> Router {
    Router::new()
        .route("/auth/start", post(start))
        .route("/auth/callback", get(callback))
        .route("/auth/poll/{polling_handle}", get(poll))
        .with_state(state)
}

#[derive(Debug, Deserialize)]
struct StartRequest {
    login_hint: String,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
struct StartResponse {
    authorization_url: String,
    polling_handle: String,
    expires_at: String,
}

#[derive(Debug, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum PollResponse {
    Pending,
    Complete {
        display_name: String,
        expires_at: String,
    },
    Failed,
    Expired,
}

#[derive(Debug, Deserialize, Default)]
struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
    #[allow(dead_code)]
    error_description: Option<String>,
}

async fn start(
    State(state): State<AppState>,
    Json(body): Json<StartRequest>,
) -> Result<Json<StartResponse>, ApiError> {
    let login_hint = body.login_hint.trim();
    if login_hint.is_empty() {
        return Err(ApiError::bad_request("login_hint is required"));
    }

    let polling_handle = state.tokens.generate();
    let oidc_state = state.tokens.generate();
    let oidc_nonce = state.tokens.generate();

    let conn = state.db.lock().expect("db lock");
    let now = state.clock.now(&conn)?;
    let store = AuthStore::new(&conn);
    let session = store.create_pending_session(
        login_hint,
        &polling_handle,
        &oidc_state,
        &oidc_nonce,
        &now,
    )?;

    let authorization_url =
        build_authorization_url(&state.config, &oidc_state, &oidc_nonce, login_hint)?;

    Ok(Json(StartResponse {
        authorization_url,
        polling_handle,
        expires_at: session.expires_at,
    }))
}

async fn callback(
    State(state): State<AppState>,
    Query(query): Query<CallbackQuery>,
) -> Result<Response, ApiError> {
    let oidc_state = query
        .state
        .as_deref()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::bad_request("missing state"))?;

    let conn = state.db.lock().expect("db lock");
    let now = state.clock.now(&conn)?;
    let store = AuthStore::new(&conn);

    let session = match store.fetch_by_oidc_state(oidc_state) {
        Ok(session) => session,
        Err(AuthStoreError::SessionNotFound) => {
            return Err(ApiError::bad_request("unknown state"));
        }
        Err(err) => return Err(ApiError::from_store(err)),
    };

    if session.status != crate::auth::StoredSessionStatus::Pending {
        return Ok(success_html().into_response());
    }

    if is_session_expired(&conn, &session.expires_at, &now)? {
        return Err(ApiError::gone("auth session expired"));
    }

    if query.error.is_some() {
        warn!(
            oidc_error = query.error.as_deref().unwrap_or("<missing>"),
            "OIDC provider returned an error during callback"
        );
        let _ = store.mark_failed(oidc_state, &now);
        return Err(ApiError::bad_request("OIDC provider returned an error"));
    }

    let code = query
        .code
        .as_deref()
        .filter(|c| !c.is_empty())
        .ok_or_else(|| {
            let _ = store.mark_failed(oidc_state, &now);
            ApiError::bad_request("missing authorization code")
        })?;

    let token_response = match state.exchanger.exchange_code(code) {
        Ok(response) => response,
        Err(err) => {
            warn!(error = %err, "OIDC code exchange failed");
            let _ = store.mark_failed(oidc_state, &now);
            return Err(ApiError::bad_request("code exchange failed"));
        }
    };

    let claims = match state
        .verifier
        .verify_id_token(&token_response.id_token, &session.oidc_nonce)
    {
        Ok(claims) => claims,
        Err(_) => {
            let _ = store.mark_failed(oidc_state, &now);
            return Err(ApiError::bad_request("ID token verification failed"));
        }
    };

    store.complete(oidc_state, &claims.subject, &claims.display_name, &now)?;

    Ok(success_html().into_response())
}

async fn poll(
    State(state): State<AppState>,
    Path(polling_handle): Path<String>,
) -> Result<(StatusCode, Json<PollResponse>), ApiError> {
    let conn = state.db.lock().expect("db lock");
    let now = state.clock.now(&conn)?;
    let store = AuthStore::new(&conn);

    match store.poll(&polling_handle, &now) {
        PollStatus::Pending => Ok((StatusCode::OK, Json(PollResponse::Pending))),
        PollStatus::Completed {
            operator_id,
            expires_at,
        } => {
            let operator = store.fetch_operator_by_id(operator_id)?;
            Ok((
                StatusCode::OK,
                Json(PollResponse::Complete {
                    display_name: operator.display_name,
                    expires_at,
                }),
            ))
        }
        PollStatus::Failed => Ok((StatusCode::OK, Json(PollResponse::Failed))),
        PollStatus::Expired => Ok((StatusCode::OK, Json(PollResponse::Expired))),
        PollStatus::NotFound => Err(ApiError::not_found("unknown polling handle")),
    }
}

fn is_session_expired(conn: &Connection, expires_at: &str, now: &str) -> Result<bool, ApiError> {
    conn.query_row(
        "SELECT julianday(?1) <= julianday(?2)",
        rusqlite::params![expires_at, now],
        |row| row.get(0),
    )
    .map_err(|err| ApiError::internal(err.to_string()))
}

fn success_html() -> impl IntoResponse {
    (
        StatusCode::OK,
        [("content-type", "text/html; charset=utf-8")],
        "<html><body><p>Login complete. You may close this window.</p></body></html>",
    )
}

#[derive(Debug)]
struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    fn bad_request(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message: message.into(),
        }
    }

    fn not_found(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            message: message.into(),
        }
    }

    fn gone(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::GONE,
            message: message.into(),
        }
    }

    fn internal(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: message.into(),
        }
    }

    fn from_store(err: AuthStoreError) -> Self {
        match err {
            AuthStoreError::SessionNotFound => Self::not_found("auth session not found"),
            AuthStoreError::SessionExpired => Self::gone("auth session expired"),
            other => Self::internal(other.to_string()),
        }
    }
}

impl From<AuthStoreError> for ApiError {
    fn from(err: AuthStoreError) -> Self {
        Self::from_store(err)
    }
}

impl From<crate::auth::OidcError> for ApiError {
    fn from(err: crate::auth::OidcError) -> Self {
        Self::internal(err.to_string())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(serde_json::json!({ "error": self.message })),
        )
            .into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{IdTokenClaims, OidcError, TokenResponse};
    use crate::testutil::{test_config, TestDb};
    use crate::FixedClock;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    const T0: &str = "2025-06-01T12:00:00.000000Z";
    const T0_PLUS_601: &str = "2025-06-01T12:10:01.000000Z";

    struct SeqTokenGenerator {
        next: std::sync::atomic::AtomicUsize,
        prefix: &'static str,
    }

    impl SeqTokenGenerator {
        fn new(prefix: &'static str) -> Self {
            Self {
                next: std::sync::atomic::AtomicUsize::new(0),
                prefix,
            }
        }
    }

    impl TokenGenerator for SeqTokenGenerator {
        fn generate(&self) -> String {
            let n = self.next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            format!("{}-{}", self.prefix, n)
        }
    }

    struct MockExchanger {
        result: Result<TokenResponse, OidcError>,
    }

    impl CodeExchanger for MockExchanger {
        fn exchange_code(&self, _code: &str) -> Result<TokenResponse, OidcError> {
            self.result.clone()
        }
    }

    struct MockVerifier {
        result: Result<IdTokenClaims, OidcError>,
    }

    impl IdTokenVerifier for MockVerifier {
        fn verify_id_token(
            &self,
            _id_token: &str,
            _expected_nonce: &str,
        ) -> Result<IdTokenClaims, OidcError> {
            self.result.clone()
        }
    }

    fn test_app(
        db: &TestDb,
        clock: FixedClock,
        exchanger: MockExchanger,
        verifier: MockVerifier,
    ) -> Router {
        let config = test_config(db.canonical_path());
        auth_router(AppState {
            config,
            db: Arc::new(Mutex::new(db.open_second_handle())),
            clock: Arc::new(clock),
            exchanger: Arc::new(exchanger),
            verifier: Arc::new(verifier),
            tokens: Arc::new(SeqTokenGenerator::new("tok")),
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

    #[tokio::test]
    async fn start_callback_poll_complete_flow() {
        let db = TestDb::new();
        let app = test_app(
            &db,
            FixedClock::new(T0),
            MockExchanger {
                result: Ok(TokenResponse {
                    id_token: "id-token".into(),
                }),
            },
            MockVerifier {
                result: Ok(IdTokenClaims {
                    subject: "sub-alice".into(),
                    display_name: "Alice Smith".into(),
                    nonce: "tok-2".into(),
                }),
            },
        );

        let start_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/auth/start")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"login_hint":"alice"}"#))
                    .unwrap(),
            )
            .await
            .expect("start");
        assert_eq!(start_resp.status(), StatusCode::OK);
        let start_json = json_body(start_resp).await;
        let polling_handle = start_json["polling_handle"].as_str().unwrap().to_owned();
        let authorization_url = start_json["authorization_url"].as_str().unwrap();
        assert!(authorization_url.contains("state=tok-1"));
        assert!(authorization_url.contains("nonce=tok-2"));
        assert!(authorization_url.contains("login_hint=alice"));
        assert_eq!(start_json["expires_at"], "2025-06-01T12:10:00.000Z");

        let pending = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/auth/poll/{polling_handle}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("poll pending");
        assert_eq!(pending.status(), StatusCode::OK);
        assert_eq!(json_body(pending).await["status"], "pending");

        let callback_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/auth/callback?code=auth-code&state=tok-1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("callback");
        assert_eq!(callback_resp.status(), StatusCode::OK);

        let complete = app
            .oneshot(
                Request::builder()
                    .uri(format!("/auth/poll/{polling_handle}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("poll complete");
        assert_eq!(complete.status(), StatusCode::OK);
        let complete_json = json_body(complete).await;
        assert_eq!(complete_json["status"], "complete");
        assert_eq!(complete_json["display_name"], "Alice Smith");
        assert_eq!(complete_json["expires_at"], "2025-06-01T12:10:00.000Z");
    }

    #[tokio::test]
    async fn callback_unknown_state_returns_400_without_mutation() {
        let db = TestDb::new();
        let app = test_app(
            &db,
            FixedClock::new(T0),
            MockExchanger {
                result: Ok(TokenResponse {
                    id_token: "id-token".into(),
                }),
            },
            MockVerifier {
                result: Ok(IdTokenClaims {
                    subject: "sub".into(),
                    display_name: "Name".into(),
                    nonce: "n".into(),
                }),
            },
        );

        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/auth/callback?code=auth-code&state=unknown")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("callback");
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

        let store = AuthStore::new(db.connection());
        assert_eq!(store.poll("tok-0", T0), PollStatus::NotFound);
    }

    #[tokio::test]
    async fn callback_oidc_error_marks_failed() {
        let db = TestDb::new();
        let app = test_app(
            &db,
            FixedClock::new(T0),
            MockExchanger {
                result: Ok(TokenResponse {
                    id_token: "id-token".into(),
                }),
            },
            MockVerifier {
                result: Ok(IdTokenClaims {
                    subject: "sub".into(),
                    display_name: "Name".into(),
                    nonce: "tok-2".into(),
                }),
            },
        );

        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/auth/start")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"login_hint":"alice"}"#))
                    .unwrap(),
            )
            .await
            .expect("start");

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/auth/callback?state=tok-1&error=access_denied")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("callback");
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

        let poll_resp = app
            .oneshot(
                Request::builder()
                    .uri("/auth/poll/tok-0")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("poll");
        assert_eq!(json_body(poll_resp).await["status"], "failed");
    }

    #[tokio::test]
    async fn callback_exchange_failure_marks_failed() {
        let db = TestDb::new();
        let app = test_app(
            &db,
            FixedClock::new(T0),
            MockExchanger {
                result: Err(OidcError::ExchangeFailed("upstream".into())),
            },
            MockVerifier {
                result: Ok(IdTokenClaims {
                    subject: "sub".into(),
                    display_name: "Name".into(),
                    nonce: "tok-2".into(),
                }),
            },
        );

        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/auth/start")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"login_hint":"alice"}"#))
                    .unwrap(),
            )
            .await
            .expect("start");

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/auth/callback?code=bad&state=tok-1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("callback");
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            json_body(
                app.oneshot(
                    Request::builder()
                        .uri("/auth/poll/tok-0")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap()
            )
            .await["status"],
            "failed"
        );
    }

    #[tokio::test]
    async fn callback_nonce_mismatch_marks_failed() {
        let db = TestDb::new();
        let app = test_app(
            &db,
            FixedClock::new(T0),
            MockExchanger {
                result: Ok(TokenResponse {
                    id_token: "id-token".into(),
                }),
            },
            MockVerifier {
                result: Err(OidcError::VerifyFailed("nonce mismatch".into())),
            },
        );

        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/auth/start")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"login_hint":"alice"}"#))
                    .unwrap(),
            )
            .await
            .expect("start");

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/auth/callback?code=auth-code&state=tok-1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("callback");
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            json_body(
                app.oneshot(
                    Request::builder()
                        .uri("/auth/poll/tok-0")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap()
            )
            .await["status"],
            "failed"
        );
    }

    #[tokio::test]
    async fn expired_callback_returns_410_and_poll_expired() {
        let db = TestDb::new();
        let start_app = test_app(
            &db,
            FixedClock::new(T0),
            MockExchanger {
                result: Ok(TokenResponse {
                    id_token: "id-token".into(),
                }),
            },
            MockVerifier {
                result: Ok(IdTokenClaims {
                    subject: "sub".into(),
                    display_name: "Name".into(),
                    nonce: "tok-2".into(),
                }),
            },
        );

        start_app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/auth/start")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"login_hint":"alice"}"#))
                    .unwrap(),
            )
            .await
            .expect("start at T0");

        let app = test_app(
            &db,
            FixedClock::new(T0_PLUS_601),
            MockExchanger {
                result: Ok(TokenResponse {
                    id_token: "id-token".into(),
                }),
            },
            MockVerifier {
                result: Ok(IdTokenClaims {
                    subject: "sub".into(),
                    display_name: "Name".into(),
                    nonce: "tok-2".into(),
                }),
            },
        );

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/auth/callback?code=auth-code&state=tok-1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("callback");
        assert_eq!(resp.status(), StatusCode::GONE);

        let poll_resp = app
            .oneshot(
                Request::builder()
                    .uri("/auth/poll/tok-0")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("poll");
        assert_eq!(json_body(poll_resp).await["status"], "expired");
    }

    #[tokio::test]
    async fn poll_unknown_handle_returns_404() {
        let db = TestDb::new();
        let app = test_app(
            &db,
            FixedClock::new(T0),
            MockExchanger {
                result: Ok(TokenResponse {
                    id_token: "id-token".into(),
                }),
            },
            MockVerifier {
                result: Ok(IdTokenClaims {
                    subject: "sub".into(),
                    display_name: "Name".into(),
                    nonce: "n".into(),
                }),
            },
        );

        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/auth/poll/missing")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("poll");
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }
}
