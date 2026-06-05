//! Control-plane client (PRD-004 IM-2).

use std::sync::Arc;

use axum::http::StatusCode;
use common::registration::{HeartbeatPayload, RegistrationPayload};
use reqwest::Client as HttpClient;
use serde::Deserialize;
use thiserror::Error;

/// Errors from control-plane requests, distinguishing retryable from fatal.
#[derive(Error, Debug)]
pub enum CpError {
    #[error("unauthorized: {0:?}")]
    Unauthorized(Option<String>),

    #[error("duplicate backend: {0:?}")]
    DuplicateBackend(Option<String>),

    #[error("invalid payload: {0:?}")]
    Invalid(Option<String>),

    #[error("service unavailable: {0:?}")]
    ServiceUnavailable(Option<String>),

    #[error("unexpected status {status}: {body:?}")]
    Unexpected { status: u16, body: Option<String> },

    #[error("request failed: {0}")]
    Request(#[from] reqwest::Error),
}

impl CpError {
    /// Returns `true` for transient errors that may succeed on retry.
    pub fn retryable(&self) -> bool {
        matches!(self, CpError::ServiceUnavailable(_) | CpError::Request(_))
    }
}

/// Minimal control-plane semantics the connect orchestrator needs.
#[async_trait::async_trait]
pub trait ControlPlane: Send + Sync {
    /// Request a one-time setup key from the control plane.
    async fn enroll(&self) -> Result<String, CpError>;
}

#[async_trait::async_trait]
impl ControlPlane for ControlPlaneClient {
    async fn enroll(&self) -> Result<String, CpError> {
        ControlPlaneClient::enroll(self).await
    }
}

/// Enroll response from the control plane.
#[derive(Debug, Deserialize)]
struct EnrollResponse {
    setup_key: String,
}

/// Generic error response from the control plane.
#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct ErrorResponse {
    #[allow(dead_code)]
    error: Option<String>,
}

/// Thin HTTP client for the control-plane API.
#[derive(Clone)]
pub struct ControlPlaneClient {
    base_url: String,
    token: String,
    http: Arc<HttpClient>,
}

impl ControlPlaneClient {
    pub fn new(base_url: impl Into<String>, token: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into(),
            token: token.into(),
            http: Arc::new(HttpClient::new()),
        }
    }

    /// POST {base}/enroll → returns `setup_key`.
    pub async fn enroll(&self) -> Result<String, CpError> {
        let url = format!("{}/enroll", self.base_url);
        let resp = self
            .http
            .post(&url)
            .bearer_auth(&self.token)
            .send()
            .await?;

        let status = resp.status();
        let body = self.extract_body(resp).await;

        match status {
            StatusCode::OK => {
                let enr: EnrollResponse =
                    serde_json::from_str(body.as_deref().unwrap_or("{}")).map_err(|_| CpError::Unexpected { status: status.as_u16(), body })?;
                Ok(enr.setup_key)
            }
            StatusCode::SERVICE_UNAVAILABLE => Err(CpError::ServiceUnavailable(body)),
            StatusCode::UNAUTHORIZED => Err(CpError::Unauthorized(body)),
            _ => Err(CpError::Unexpected { status: status.as_u16(), body }),
        }
    }

    /// PUT {base}/registrations → registers backends.
    pub async fn put_registrations(&self, payload: &RegistrationPayload) -> Result<(), CpError> {
        let url = format!("{}/registrations", self.base_url);
        let resp = self
            .http
            .put(&url)
            .bearer_auth(&self.token)
            .json(payload)
            .send()
            .await?;

        let status = resp.status();
        let body = self.extract_body(resp).await;

        match status {
            StatusCode::OK => Ok(()),
            StatusCode::CONFLICT => Err(CpError::DuplicateBackend(body)),
            StatusCode::UNPROCESSABLE_ENTITY => Err(CpError::Invalid(body)),
            StatusCode::UNAUTHORIZED => Err(CpError::Unauthorized(body)),
            _ => Err(CpError::Unexpected { status: status.as_u16(), body }),
        }
    }

    /// POST {base}/heartbeat → reports health.
    pub async fn post_heartbeat(&self, payload: &HeartbeatPayload) -> Result<(), CpError> {
        let url = format!("{}/heartbeat", self.base_url);
        let resp = self
            .http
            .post(&url)
            .bearer_auth(&self.token)
            .json(payload)
            .send()
            .await?;

        let status = resp.status();
        let body = self.extract_body(resp).await;

        match status {
            StatusCode::OK => Ok(()),
            StatusCode::UNPROCESSABLE_ENTITY => Err(CpError::Invalid(body)),
            StatusCode::UNAUTHORIZED => Err(CpError::Unauthorized(body)),
            _ => Err(CpError::Unexpected { status: status.as_u16(), body }),
        }
    }

    async fn extract_body(&self, resp: reqwest::Response) -> Option<String> {
        resp.text().await.ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        extract::{Request, State},
        http::StatusCode as AxumStatus,
        response::IntoResponse,
        routing::{post, put},
        Json, Router,
    };
    use common::registration::{BackendHealth, ValidationError};

    #[derive(Clone)]
    struct TestState {
        mode: String,
    }

    // -- enroll handler --
    async fn mock_enroll(
        State(state): State<TestState>,
        req: Request,
    ) -> impl IntoResponse {
        let auth = req
            .headers()
            .get(axum::http::header::AUTHORIZATION)
            .expect("missing Authorization header")
            .to_str()
            .unwrap();
        assert_eq!(auth, "Bearer test-token");

        match state.mode.as_str() {
            "ok" => Json(serde_json::json!({"setup_key": "sk-test-abc123"})).into_response(),
            "503" => AxumStatus::SERVICE_UNAVAILABLE.into_response(),
            "401" => AxumStatus::UNAUTHORIZED.into_response(),
            _ => unreachable!(),
        }
    }

    // -- registrations handler --
    async fn mock_registrations(
        State(state): State<TestState>,
        req: Request,
    ) -> impl IntoResponse {
        let auth = req
            .headers()
            .get(axum::http::header::AUTHORIZATION)
            .expect("missing Authorization header")
            .to_str()
            .unwrap();
        assert_eq!(auth, "Bearer test-token");

        let body_bytes = axum::body::to_bytes(req.into_body(), usize::MAX)
            .await
            .expect("read body");
        let payload: RegistrationPayload =
            serde_json::from_slice(&body_bytes).expect("valid registration payload");
        let _ = common::registration::validate_registration(&payload);

        match state.mode.as_str() {
            "ok" => Json(serde_json::json!({"ok": true})).into_response(),
            "409" => (
                AxumStatus::CONFLICT,
                Json(serde_json::json!({"error": "duplicate backend name: my-backend"})),
            )
                .into_response(),
            "422" => {
                let err = ValidationError::EmptyHost;
                (
                    AxumStatus::UNPROCESSABLE_ENTITY,
                    Json(serde_json::json!({"error": err.to_string()})),
                )
                    .into_response()
            }
            "401" => AxumStatus::UNAUTHORIZED.into_response(),
            _ => unreachable!(),
        }
    }

    // -- heartbeat handler --
    async fn mock_heartbeat(
        State(state): State<TestState>,
        req: Request,
    ) -> impl IntoResponse {
        let auth = req
            .headers()
            .get(axum::http::header::AUTHORIZATION)
            .expect("missing Authorization header")
            .to_str()
            .unwrap();
        assert_eq!(auth, "Bearer test-token");

        let body_bytes = axum::body::to_bytes(req.into_body(), usize::MAX)
            .await
            .expect("read body");
        let payload: HeartbeatPayload =
            serde_json::from_slice(&body_bytes).expect("valid heartbeat payload");
        let _ = common::registration::validate_heartbeat(&payload);

        match state.mode.as_str() {
            "ok" => AxumStatus::OK.into_response(),
            "422" => {
                let err = ValidationError::EmptyHost;
                (
                    AxumStatus::UNPROCESSABLE_ENTITY,
                    Json(serde_json::json!({"error": err.to_string()})),
                )
                    .into_response()
            }
            "401" => AxumStatus::UNAUTHORIZED.into_response(),
            _ => unreachable!(),
        }
    }

    fn make_server(mode: &str) -> Router {
        Router::new()
            .route("/enroll", post(mock_enroll))
            .route("/registrations", put(mock_registrations))
            .route("/heartbeat", post(mock_heartbeat))
            .with_state(TestState {
                mode: mode.to_string(),
            })
    }

    async fn client_for(mode: &str) -> (ControlPlaneClient, std::net::SocketAddr) {
        let app = make_server(mode);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = ControlPlaneClient::new(format!("http://{}", addr), "test-token");
        (client, addr)
    }

    // -- enroll tests --

    #[tokio::test]
    async fn enroll_200_returns_setup_key() {
        let (client, _) = client_for("ok").await;
        let key = client.enroll().await.expect("enroll should succeed");
        assert_eq!(key, "sk-test-abc123");
    }

    #[tokio::test]
    async fn enroll_503_is_retryable() {
        let (client, _) = client_for("503").await;
        let err = client.enroll().await.expect_err("should fail");
        assert!(err.retryable());
        assert!(matches!(err, CpError::ServiceUnavailable(_)));
    }

    #[tokio::test]
    async fn enroll_401_is_unauthorized() {
        let (client, _) = client_for("401").await;
        let err = client.enroll().await.expect_err("should fail");
        assert!(!err.retryable());
        assert!(matches!(err, CpError::Unauthorized(_)));
    }

    // -- put_registrations tests --

    fn make_registration_payload() -> RegistrationPayload {
        RegistrationPayload {
            host: "test-host".to_string(),
            backends: vec![common::registration::Backend {
                name: "my-backend".to_string(),
                backend_type: common::registration::BackendType::Llamacpp,
                model: "qwen2.5-7b".to_string(),
                mesh_ip: "100.64.0.2".to_string(),
                mesh_port: 8081,
            }],
        }
    }

    #[tokio::test]
    async fn put_registrations_200_succeeds() {
        let (client, _) = client_for("ok").await;
        let payload = make_registration_payload();
        client
            .put_registrations(&payload)
            .await
            .expect("registration should succeed");
    }

    #[tokio::test]
    async fn put_registrations_409_is_duplicate_backend() {
        let (client, _) = client_for("409").await;
        let payload = make_registration_payload();
        let err = client
            .put_registrations(&payload)
            .await
            .expect_err("should fail");
        assert!(!err.retryable());
        assert!(matches!(err, CpError::DuplicateBackend(_)));
    }

    #[tokio::test]
    async fn put_registrations_422_is_invalid() {
        let (client, _) = client_for("422").await;
        let payload = make_registration_payload();
        let err = client
            .put_registrations(&payload)
            .await
            .expect_err("should fail");
        assert!(!err.retryable());
        assert!(matches!(err, CpError::Invalid(_)));
    }

    #[tokio::test]
    async fn put_registrations_sends_bearer() {
        let (client, _) = client_for("ok").await;
        let payload = make_registration_payload();
        client
            .put_registrations(&payload)
            .await
            .expect("registration should succeed");
    }

    // -- post_heartbeat tests --

    fn make_heartbeat_payload() -> HeartbeatPayload {
        HeartbeatPayload {
            host: "test-host".to_string(),
            backends: vec![BackendHealth {
                name: "my-backend".to_string(),
                healthy: true,
            }],
        }
    }

    #[tokio::test]
    async fn post_heartbeat_200_succeeds() {
        let (client, _) = client_for("ok").await;
        let payload = make_heartbeat_payload();
        client
            .post_heartbeat(&payload)
            .await
            .expect("heartbeat should succeed");
    }

    #[tokio::test]
    async fn post_heartbeat_422_is_invalid() {
        let (client, _) = client_for("422").await;
        let payload = make_heartbeat_payload();
        let err = client
            .post_heartbeat(&payload)
            .await
            .expect_err("should fail");
        assert!(!err.retryable());
        assert!(matches!(err, CpError::Invalid(_)));
    }

    #[tokio::test]
    async fn post_heartbeat_sends_bearer() {
        let (client, _) = client_for("ok").await;
        let payload = make_heartbeat_payload();
        client
            .post_heartbeat(&payload)
            .await
            .expect("heartbeat should succeed");
    }

    // -- body deserialization verification --

    #[tokio::test]
    async fn registration_request_body_roundtrips() {
        let (client, _) = client_for("ok").await;
        let payload = make_registration_payload();
        client
            .put_registrations(&payload)
            .await
            .expect("registration should succeed");
    }

    #[tokio::test]
    async fn heartbeat_request_body_roundtrips() {
        let (client, _) = client_for("ok").await;
        let payload = make_heartbeat_payload();
        client
            .post_heartbeat(&payload)
            .await
            .expect("heartbeat should succeed");
    }

    // -- CpError retryable --

    #[test]
    fn error_retryable_service_unavailable() {
        let err = CpError::ServiceUnavailable(None);
        assert!(err.retryable());
    }

    #[tokio::test]
    async fn error_retryable_request() {
        let http = HttpClient::new();
        let err = http
            .get("http://127.0.0.1:1")
            .send()
            .await
            .expect_err("should fail to connect");
        let cp_err = CpError::Request(err);
        assert!(cp_err.retryable());
    }

    #[test]
    fn error_fatal_duplicate_backend() {
        let err = CpError::DuplicateBackend(None);
        assert!(!err.retryable());
    }

    #[test]
    fn error_fatal_invalid() {
        let err = CpError::Invalid(None);
        assert!(!err.retryable());
    }

    #[test]
    fn error_fatal_unauthorized() {
        let err = CpError::Unauthorized(None);
        assert!(!err.retryable());
    }
}
