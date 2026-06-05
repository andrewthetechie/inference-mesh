//! Heartbeat loop (PRD-004 IM-8).

use std::future::Future;
use std::time::Duration;

use async_trait::async_trait;
use common::registration::{BackendHealth, HeartbeatPayload};

use crate::control_plane::{CpError, ControlPlaneClient};

/// Minimal control-plane surface the heartbeat loop needs.
#[async_trait]
trait ControlPlaneHeartbeat: Send + Sync {
    async fn post_heartbeat(&self, payload: &HeartbeatPayload) -> Result<(), CpError>;
}

#[async_trait]
impl ControlPlaneHeartbeat for ControlPlaneClient {
    async fn post_heartbeat(&self, payload: &HeartbeatPayload) -> Result<(), CpError> {
        ControlPlaneClient::post_heartbeat(self, payload).await
    }
}

/// Probe all backends and return their health.
#[async_trait]
trait HealthProbe: Send + Sync {
    async fn probe_all(
        &self,
        backends: &[(String, u16)],
    ) -> Vec<BackendHealth>;
}

#[async_trait]
impl HealthProbe for crate::health::HealthProber {
    async fn probe_all(
        &self,
        backends: &[(String, u16)],
    ) -> Vec<BackendHealth> {
        crate::health::HealthProber::probe_all(self, backends).await
    }
}

/// A future that never resolves — used as a placeholder select! branch.
#[allow(dead_code)]
fn never() -> impl Future<Output = ()> + Send + Sync + 'static {
    std::future::pending()
}

/// Run the periodic heartbeat loop.
///
/// On each 10-second tick the loop probes every backend, builds a
/// [`HeartbeatPayload`], and posts it to the control plane.
///
/// Transient failures are logged at `warn`; fatal errors (e.g. 422) are
/// logged at `error`.  The loop exits when `shutdown` is signalled or its
/// sender is dropped.
#[allow(private_bounds)]
pub async fn run_heartbeat_loop<P, C>(
    prober: P,
    cp: C,
    host: &str,
    backends: Vec<(String, u16)>,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) where
    P: HealthProbe,
    C: ControlPlaneHeartbeat,
{
    let mut interval = tokio::time::interval(Duration::from_secs(10));
    // Skip the initial instant tick so the first real tick fires at 10 s.
    interval.tick().await;

    loop {
        tokio::select! {
            _ = interval.tick() => {
                let health = prober.probe_all(&backends).await;
                let payload = HeartbeatPayload {
                    host: host.to_string(),
                    backends: health,
                };

                match cp.post_heartbeat(&payload).await {
                    Ok(()) => {
                        tracing::debug!(host = %host, "heartbeat sent");
                    }
                    Err(e) if !e.retryable() => {
                        tracing::error!(host = %host, error = %e, "fatal heartbeat error");
                    }
                    Err(e) => {
                        tracing::warn!(host = %host, error = %e, "heartbeat failed (will retry)");
                    }
                }
            }
            _ = shutdown.changed() => {
                break;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    };

    use crate::health::HealthProber;
    use axum::{routing::get, Router};
    use tokio::sync::mpsc;

    // -- Mocks ----------------------------------------------------------------

    struct MockCpInner {
        calls: Arc<AtomicUsize>,
        fail: Arc<AtomicBool>,
        tx: mpsc::Sender<HeartbeatPayload>,
    }

    struct MockCp {
        inner: Arc<MockCpInner>,
    }

    impl Clone for MockCp {
        fn clone(&self) -> Self {
            Self {
                inner: self.inner.clone(),
            }
        }
    }

    impl MockCp {
        fn new() -> (Self, mpsc::Receiver<HeartbeatPayload>) {
            let (tx, rx) = mpsc::channel(16);
            let cp = Self {
                inner: Arc::new(MockCpInner {
                    calls: Arc::new(AtomicUsize::new(0)),
                    fail: Arc::new(AtomicBool::new(false)),
                    tx,
                }),
            };
            (cp, rx)
        }

        fn set_fail(&self, v: bool) {
            self.inner.fail.store(v, Ordering::SeqCst);
        }
    }

    #[async_trait]
    impl ControlPlaneHeartbeat for MockCp {
        async fn post_heartbeat(&self, payload: &HeartbeatPayload) -> Result<(), CpError> {
            self.inner.calls.fetch_add(1, Ordering::SeqCst);
            if self.inner.fail.load(Ordering::SeqCst) {
                return Err(CpError::ServiceUnavailable(None));
            }
            self.inner.tx.send(payload.clone()).await.ok();
            Ok(())
        }
    }

    struct MockProber {
        results: Arc<Vec<BackendHealth>>,
    }

    impl Clone for MockProber {
        fn clone(&self) -> Self {
            Self {
                results: self.results.clone(),
            }
        }
    }

    #[async_trait]
    impl HealthProbe for MockProber {
        async fn probe_all(&self, _backends: &[(String, u16)]) -> Vec<BackendHealth> {
            self.results.as_slice().to_vec()
        }
    }

    // -- Helpers --------------------------------------------------------------

    async fn spawn_health_server(healthy: bool) -> u16 {
        let app = if healthy {
            Router::new().route(
                "/health",
                get(|| async { axum::http::StatusCode::OK }),
            )
        } else {
            Router::new().route(
                "/health",
                get(|| async { axum::http::StatusCode::SERVICE_UNAVAILABLE }),
            )
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        port
    }

   // -- Tests ----------------------------------------------------------------

    /// The loop posts a heartbeat roughly every 10 s (paused-time).
    #[tokio::test(start_paused = true)]
    async fn test_posts_heartbeat_every_10s() {
        let (cp, mut rx) = MockCp::new();
        let prober = MockProber {
            results: Arc::new(vec![BackendHealth {
                name: "be".to_string(),
                healthy: true,
            }]),
        };

        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        let backends = Vec::new();

        let handle = tokio::spawn(run_heartbeat_loop(
            prober, cp, "test-host", backends, shutdown_rx,
        ));

        // Warmup: let the spawned task start
        tokio::select! {
            _ = rx.recv() => {},
            _ = tokio::time::sleep(Duration::from_secs(1)) => {},
        }

        // First tick at 10 s
        tokio::time::advance(Duration::from_secs(10)).await;
        let p1 = tokio::select! {
            r = rx.recv() => r.expect("heartbeat 1"),
            _ = tokio::time::sleep(Duration::from_secs(1)) => {
                panic!("heartbeat 1 not received");
            }
        };
        assert_eq!(p1.host, "test-host");
        assert_eq!(p1.backends.len(), 1);
        assert_eq!(p1.backends[0].name, "be");
        assert!(p1.backends[0].healthy);

        // Second tick at 20 s
        tokio::time::advance(Duration::from_secs(10)).await;
        let p2 = tokio::select! {
            r = rx.recv() => r.expect("heartbeat 2"),
            _ = tokio::time::sleep(Duration::from_secs(1)) => {
                panic!("heartbeat 2 not received");
            }
        };
        assert_eq!(p2.host, "test-host");

        // No third heartbeat yet
        assert!(rx.try_recv().is_err());

        shutdown_tx.send(true).ok();
        handle.await.unwrap();
    }

    /// A transient heartbeat failure (503) is logged and the loop continues.
    #[tokio::test(start_paused = true)]
    async fn test_transient_failure_loop_continues() {
        let (cp, mut rx) = MockCp::new();
        let cp_clone = cp.clone();
        cp.set_fail(true); // fail first tick

        let prober = MockProber {
            results: Arc::new(vec![BackendHealth {
                name: "be".to_string(),
                healthy: true,
            }]),
        };

        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        let backends = Vec::new();

        let handle = tokio::spawn(run_heartbeat_loop(
            prober, cp, "test-host", backends, shutdown_rx,
        ));

        // Tick 1 — fails with 503
        tokio::time::advance(Duration::from_secs(10)).await;
        tokio::select! {
            _ = rx.recv() => panic!("should not receive on failed tick"),
            _ = tokio::time::sleep(Duration::from_secs(1)) => {},
        }

        // Unfail for tick 2
        cp_clone.set_fail(false);

        // Tick 2 — succeeds
        tokio::time::advance(Duration::from_secs(10)).await;
        let payload = tokio::select! {
            r = rx.recv() => r.expect("heartbeat after recovery"),
            _ = tokio::time::sleep(Duration::from_secs(1)) => {
                panic!("heartbeat after recovery not received");
            }
        };
        assert_eq!(payload.host, "test-host");

        shutdown_tx.send(true).ok();
        handle.await.unwrap();
    }

    /// Signalling shutdown stops the loop promptly.
    #[tokio::test(start_paused = true)]
    async fn test_shutdown_stops_loop() {
        let (cp, mut rx) = MockCp::new();
        let prober = MockProber {
            results: Arc::new(vec![]),
        };

        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        let backends = Vec::new();

        let handle = tokio::spawn(run_heartbeat_loop(
            prober, cp, "test-host", backends, shutdown_rx,
        ));

        // Warmup: let the spawned task start
        tokio::select! {
            _ = rx.recv() => {},
            _ = tokio::time::sleep(Duration::from_secs(1)) => {},
        }

        // Let one heartbeat fire
        tokio::time::advance(Duration::from_secs(10)).await;
        tokio::select! {
            _ = rx.recv() => {},
            _ = tokio::time::sleep(Duration::from_secs(1)) => {
                panic!("heartbeat not received");
            }
        }

        // Signal shutdown and wait for the task to exit
        shutdown_tx.send(true).ok();
        handle.await.unwrap();

        // Task has exited; channel sender is dropped
        assert!(rx.try_recv().is_err());
    }

    /// The posted HeartbeatPayload carries correct health flags from the
    /// real HealthProber.
    #[tokio::test]
    async fn test_payload_health_flags() {
        let healthy_port = spawn_health_server(true).await;
        let unhealthy_port = spawn_health_server(false).await;

        let (cp, mut rx) = MockCp::new();
        let prober = HealthProber::new();

        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        let backends = vec![
            ("ok-backend".to_string(), healthy_port),
            ("bad-backend".to_string(), unhealthy_port),
        ];

        let handle = tokio::spawn(run_heartbeat_loop(
            prober, cp, "flag-host", backends, shutdown_rx,
        ));

        tokio::time::sleep(Duration::from_secs(11)).await;
        shutdown_tx.send(true).ok();
        handle.await.unwrap();

        let payload = rx.try_recv().expect("heartbeat");
        assert_eq!(payload.host, "flag-host");
        assert_eq!(payload.backends.len(), 2);
        assert_eq!(payload.backends[0].name, "ok-backend");
        assert!(payload.backends[0].healthy);
        assert_eq!(payload.backends[1].name, "bad-backend");
        assert!(!payload.backends[1].healthy);
    }
}
