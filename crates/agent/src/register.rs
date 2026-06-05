//! Host registration — reverse-proxy backends + full-state registration (PRD-004 IM-7).

use std::net::IpAddr;

use common::registration::{Backend as RegBackend, RegistrationPayload};
use thiserror::Error;

use crate::config::Backend as BackendConfig;
use crate::control_plane::{CpError, ControlPlaneClient};
use crate::mesh::{MeshClient, MeshError};

/// Errors from the proxy-and-register step.
#[derive(Error, Debug)]
pub enum RegisterError {
    #[error("mesh error: {0}")]
    Mesh(MeshError),

    #[error("duplicate backend: {0:?}")]
    DuplicateBackend(Option<String>),

    #[error("invalid payload: {0:?}")]
    Invalid(Option<String>),

    #[error("service unavailable: {0:?}")]
    ServiceUnavailable(Option<String>),

    #[error("request failed: {0}")]
    Request(#[from] reqwest::Error),

    #[error("unexpected status {status}: {body:?}")]
    Unexpected { status: u16, body: Option<String> },
}

impl RegisterError {
    /// Returns `true` when the error is transient and the caller may retry.
    pub fn retryable(&self) -> bool {
        matches!(
            self,
            RegisterError::Mesh(_)
                | RegisterError::ServiceUnavailable(_)
                | RegisterError::Request(_)
        )
    }
}

/// Start a reverse proxy for each backend, build a full-state registration payload,
/// and send it to the control plane.
///
/// Flow:
/// 1. For each backend, call `mesh.start_reverse_proxy(loopback_port)` and capture the
///    OS-assigned `mesh_port`.
/// 2. Build a `RegistrationPayload` with `{ host, backends: [{ name, type, model, mesh_ip, mesh_port }] }`.
/// 3. Call `cp.put_registrations(&payload)` once.
pub async fn proxy_and_register(
    mesh: &dyn MeshClient,
    cp: &ControlPlaneClient,
    host: &str,
    mesh_ip: IpAddr,
    backends: &[BackendConfig],
) -> Result<(), RegisterError> {
    let mut reg_backends = Vec::with_capacity(backends.len());

    for backend in backends {
        let mesh_port = mesh
            .start_reverse_proxy(backend.port)
            .await
            .map_err(RegisterError::Mesh)?;

        reg_backends.push(RegBackend {
            name: backend.name.clone(),
            backend_type: backend.backend_type.clone(),
            model: backend.model.clone(),
            mesh_ip: mesh_ip.to_string(),
            mesh_port,
        });
    }

    let payload = RegistrationPayload {
        host: host.to_string(),
        backends: reg_backends,
    };

    cp.put_registrations(&payload)
        .await
        .map_err(|e| match e {
            CpError::DuplicateBackend(body) => RegisterError::DuplicateBackend(body),
            CpError::Invalid(body) => RegisterError::Invalid(body),
            CpError::ServiceUnavailable(body) => RegisterError::ServiceUnavailable(body),
            CpError::Request(err) => RegisterError::Request(err),
            CpError::Unexpected { status, body } => RegisterError::Unexpected { status, body },
            CpError::Unauthorized(body) => RegisterError::Unexpected {
                status: 401,
                body,
            },
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::FakeMeshClient;
    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    use axum::routing::put;
    use axum::{extract::Request, Json, Router};
    use common::registration::BackendType;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    #[derive(Clone)]
    struct RegisterTestState {
        mode: String,
    }

    async fn mock_registrations(
        axum::extract::State(state): axum::extract::State<RegisterTestState>,
        req: Request,
    ) -> impl IntoResponse {
        let _body = axum::body::to_bytes(req.into_body(), usize::MAX)
            .await
            .expect("read body");

        match state.mode.as_str() {
            "ok" => StatusCode::OK.into_response(),
            "409" => (
                StatusCode::CONFLICT,
                Json(serde_json::json!({"error": "duplicate backend name: test-backend"})),
            )
                .into_response(),
            "422" => (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(serde_json::json!({"error": "invalid payload"})),
            )
                .into_response(),
            _ => unreachable!(),
        }
    }

    async fn cp_for(mode: &str) -> ControlPlaneClient {
        let app = Router::new()
            .route("/registrations", put(mock_registrations))
            .with_state(RegisterTestState {
                mode: mode.to_string(),
            });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        ControlPlaneClient::new(format!("http://{}", addr), "test-token")
    }

    fn make_backends() -> Vec<BackendConfig> {
        vec![
            BackendConfig {
                name: "llamacpp-7b".to_string(),
                backend_type: BackendType::Llamacpp,
                port: 8081,
                model: "qwen2.5-7b".to_string(),
            },
            BackendConfig {
                name: "vllm-70b".to_string(),
                backend_type: BackendType::Vllm,
                port: 8082,
                model: "llama3-70b".to_string(),
            },
        ]
    }

    fn make_mesh() -> FakeMeshClient {
        FakeMeshClient::new()
            .with_mesh_ip("100.64.0.10".parse().unwrap())
            .with_starting_mesh_port(10_000)
    }

    // -- Payload-capturing server for content verification --

    struct CaptureState {
        received: Mutex<Option<RegistrationPayload>>,
        call_count: AtomicUsize,
    }

    async fn capture_registrations(
        axum::extract::State(state): axum::extract::State<std::sync::Arc<CaptureState>>,
        req: Request,
    ) -> impl IntoResponse {
        state.call_count.fetch_add(1, Ordering::Relaxed);
        let body_bytes = axum::body::to_bytes(req.into_body(), usize::MAX)
            .await
            .expect("read body");
        let payload: RegistrationPayload =
            serde_json::from_slice(&body_bytes).expect("valid registration payload");
        *state.received.lock().unwrap() = Some(payload);
        StatusCode::OK.into_response()
    }

    async fn capture_cp() -> (ControlPlaneClient, std::sync::Arc<CaptureState>) {
        let state = std::sync::Arc::new(CaptureState {
            received: Mutex::new(None),
            call_count: AtomicUsize::new(0),
        });
        let app = Router::new()
            .route("/registrations", put(capture_registrations))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let cp = ControlPlaneClient::new(format!("http://{}", addr), "test-token");
        (cp, state)
    }

    // -- Tests --

    #[tokio::test]
    async fn calls_start_reverse_proxy_n_times() {
        let mesh = make_mesh();
        let (cp, state) = capture_cp().await;

        assert!(mesh.connect(None).await.is_ok());

        let backends = make_backends();
        let result = proxy_and_register(&mesh, &cp, "test-host", "100.64.0.10".parse().unwrap(), &backends).await;

        assert!(result.is_ok());
        assert_eq!(mesh.reverse_proxy_loopback_ports(), vec![8081, 8082]);
        assert_eq!(state.call_count.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn payload_carries_mesh_ports_not_loopback_ports() {
        let mesh = make_mesh();
        let (cp, state) = capture_cp().await;

        assert!(mesh.connect(None).await.is_ok());

        let backends = make_backends();
        let result = proxy_and_register(&mesh, &cp, "test-host", "100.64.0.10".parse().unwrap(), &backends).await;

        assert!(result.is_ok());

        let payload = state.received.lock().unwrap().clone().expect("payload should be received");
        assert_eq!(payload.host, "test-host");
        assert_eq!(payload.backends.len(), 2);

        assert_eq!(payload.backends[0].name, "llamacpp-7b");
        assert_eq!(payload.backends[0].backend_type, BackendType::Llamacpp);
        assert_eq!(payload.backends[0].model, "qwen2.5-7b");
        assert_eq!(payload.backends[0].mesh_ip, "100.64.0.10");
        assert_eq!(payload.backends[0].mesh_port, 10_000);
        assert_ne!(payload.backends[0].mesh_port, 8081);

        assert_eq!(payload.backends[1].name, "vllm-70b");
        assert_eq!(payload.backends[1].backend_type, BackendType::Vllm);
        assert_eq!(payload.backends[1].model, "llama3-70b");
        assert_eq!(payload.backends[1].mesh_ip, "100.64.0.10");
        assert_eq!(payload.backends[1].mesh_port, 10_001);
        assert_ne!(payload.backends[1].mesh_port, 8082);
    }

    #[tokio::test]
    async fn put_registrations_called_once() {
        let mesh = make_mesh();
        let (cp, state) = capture_cp().await;

        assert!(mesh.connect(None).await.is_ok());

        let backends = make_backends();
        proxy_and_register(&mesh, &cp, "test-host", "100.64.0.10".parse().unwrap(), &backends).await.unwrap();

        assert_eq!(state.call_count.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn mesh_port_flows_through_not_loopback() {
        let mesh = FakeMeshClient::new()
            .with_mesh_ip("100.64.0.1".parse().unwrap())
            .with_starting_mesh_port(50_000);

        let (cp, state) = capture_cp().await;

        assert!(mesh.connect(None).await.is_ok());

        let backends = vec![BackendConfig {
            name: "single".to_string(),
            backend_type: BackendType::Llamacpp,
            port: 3000,
            model: "m".to_string(),
        }];

        proxy_and_register(&mesh, &cp, "h", "100.64.0.1".parse().unwrap(), &backends).await.unwrap();

        let payload = state.received.lock().unwrap().clone().unwrap();
        assert_eq!(payload.backends[0].mesh_port, 50_000);
        assert_ne!(payload.backends[0].mesh_port, 3000);
    }

    #[tokio::test]
    async fn conflict_409_is_fatal() {
        let mesh = make_mesh();
        let cp = cp_for("409").await;

        assert!(mesh.connect(None).await.is_ok());

        let backends = make_backends();
        let err = proxy_and_register(&mesh, &cp, "test-host", "100.64.0.10".parse().unwrap(), &backends)
            .await
            .expect_err("should fail");

        assert!(!err.retryable());
        assert!(matches!(err, RegisterError::DuplicateBackend(_)));
    }

    #[tokio::test]
    async fn unprocessable_422_is_fatal() {
        let mesh = make_mesh();
        let cp = cp_for("422").await;

        assert!(mesh.connect(None).await.is_ok());

        let backends = make_backends();
        let err = proxy_and_register(&mesh, &cp, "test-host", "100.64.0.10".parse().unwrap(), &backends)
            .await
            .expect_err("should fail");

        assert!(!err.retryable());
        assert!(matches!(err, RegisterError::Invalid(_)));
    }

    #[tokio::test]
    async fn empty_backends_registers_empty_list() {
        let mesh = make_mesh();
        let (cp, state) = capture_cp().await;

        assert!(mesh.connect(None).await.is_ok());

        proxy_and_register(&mesh, &cp, "test-host", "100.64.0.10".parse().unwrap(), &[])
            .await
            .unwrap();

        let payload = state.received.lock().unwrap().clone().unwrap();
        assert_eq!(payload.host, "test-host");
        assert!(payload.backends.is_empty());
        assert_eq!(state.call_count.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn error_retryable_mesh() {
        let err = RegisterError::Mesh(MeshError::NotConnected);
        assert!(err.retryable());
    }

    #[test]
    fn error_retryable_service_unavailable() {
        let err = RegisterError::ServiceUnavailable(None);
        assert!(err.retryable());
    }

    #[test]
    fn error_fatal_duplicate_backend() {
        let err = RegisterError::DuplicateBackend(None);
        assert!(!err.retryable());
    }

    #[test]
    fn error_fatal_invalid() {
        let err = RegisterError::Invalid(None);
        assert!(!err.retryable());
    }
}
