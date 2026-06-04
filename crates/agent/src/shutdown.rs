//! Graceful shutdown (PRD-004 IM-9).

use std::sync::LazyLock;
use std::time::Duration;

use common::registration::RegistrationPayload;
use tokio::sync::Notify;
use tracing::warn;

use crate::control_plane::ControlPlaneClient;
use crate::mesh::MeshClient;

/// Shared notify for programmatic shutdown (used by tests and the supervisor).
static SHUTDOWN_NOTIFY: LazyLock<Notify> = LazyLock::new(Notify::new);

/// Resolves when SIGINT or SIGTERM is received, or when [`trigger_shutdown`] is called.
pub async fn shutdown_signal() {
    let mut sigint =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt()).expect("bind SIGINT");
    let mut sigterm =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("bind SIGTERM");

    tokio::select! {
        _ = sigint.recv() => {},
        _ = sigterm.recv() => {},
        _ = SHUTDOWN_NOTIFY.notified() => {},
    }
}

/// Trigger shutdown programmatically. Useful for tests and supervisor integration.
pub fn trigger_shutdown() {
    SHUTDOWN_NOTIFY.notify_waiters();
}

/// Best-effort teardown; never panics, bounded by a timeout.
///
/// 1. Sends `PUT /registrations` with an empty `backends` array to deregister this host.
/// 2. Calls `mesh.stop()`.
///
/// If the deregister call errors or times out, it is logged and teardown still proceeds
/// to `mesh.stop()`.
pub async fn graceful_teardown(mesh: &dyn MeshClient, cp: &ControlPlaneClient, host: &str) {
    let deregister_result = tokio::time::timeout(
        Duration::from_secs(5),
        cp.put_registrations(&RegistrationPayload {
            host: host.to_string(),
            backends: vec![],
        }),
    )
    .await;

    match deregister_result {
        Ok(Ok(())) => {}
        Ok(Err(e)) => warn!("deregister failed: {e}"),
        Err(_) => warn!("deregister timed out"),
    }

    if let Err(e) = mesh.stop().await {
        warn!("mesh.stop failed: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    use axum::routing::put;
    use axum::{extract::Request, Router};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    use crate::mesh::FakeMeshClient;

    struct CaptureState {
        received: Mutex<Option<RegistrationPayload>>,
        call_count: AtomicUsize,
        mode: String,
    }

    async fn mock_registrations(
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

        match state.mode.as_str() {
            "ok" => StatusCode::OK.into_response(),
            "500" => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
            "hang" => {
                tokio::time::sleep(Duration::from_secs(60)).await;
                StatusCode::OK.into_response()
            }
            _ => unreachable!(),
        }
    }

    async fn cp_capture(mode: &str) -> (ControlPlaneClient, std::sync::Arc<CaptureState>) {
        let state = std::sync::Arc::new(CaptureState {
            received: Mutex::new(None),
            call_count: AtomicUsize::new(0),
            mode: mode.to_string(),
        });
        let app = Router::new()
            .route("/registrations", put(mock_registrations))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let cp = ControlPlaneClient::new(format!("http://{}", addr), "test-token");
        (cp, state)
    }

    #[tokio::test]
    async fn teardown_sends_empty_backends_and_stops_mesh() {
        let mesh = FakeMeshClient::new();
        let (cp, state) = cp_capture("ok").await;

        graceful_teardown(&mesh, &cp, "test-host").await;

        let payload = state.received.lock().unwrap().clone().expect("should have received payload");
        assert_eq!(payload.host, "test-host");
        assert!(payload.backends.is_empty());
        assert!(mesh.stop_called());
    }

    #[tokio::test]
    async fn teardown_mesh_stopped_when_deregister_errors() {
        let mesh = FakeMeshClient::new();
        let (cp, _state) = cp_capture("500").await;

        graceful_teardown(&mesh, &cp, "test-host").await;

        assert!(mesh.stop_called());
    }

    #[tokio::test]
    async fn teardown_mesh_stopped_when_deregister_hangs() {
        let mesh = FakeMeshClient::new();
        let (cp, _state) = cp_capture("hang").await;

        graceful_teardown(&mesh, &cp, "test-host").await;

        assert!(mesh.stop_called());
    }

    #[tokio::test]
    async fn shutdown_signal_resolves_on_trigger() {
        let handle = tokio::spawn(shutdown_signal());
        tokio::time::sleep(Duration::from_millis(50)).await;
        trigger_shutdown();
        tokio::time::timeout(Duration::from_secs(5), handle)
            .await
            .expect("shutdown_signal should resolve on trigger")
            .expect("spawned task should complete");
    }
}
