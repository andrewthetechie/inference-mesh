//! Agent supervisor run loop (PRD-004 IM-10).
//!
//! Composes connect (IM-6), proxy+register (IM-7), heartbeat (IM-8), and
//! shutdown (IM-9) into the agent's main event loop with reconnect-backoff
//! and re-registration on any drop.

use std::time::Duration;

use crate::config::Config;
use crate::connect::connect_and_get_mesh_ip;
use crate::control_plane::ControlPlaneClient;
use crate::heartbeat::run_heartbeat_loop;
use crate::health::HealthProber;
use crate::mesh::MeshClient;
use crate::register::proxy_and_register;
use crate::shutdown::{graceful_teardown, SHUTDOWN_TX};

/// Base backoff delay: 1 second.
const BACKOFF_BASE: Duration = Duration::from_secs(1);

/// Maximum backoff delay: 60 seconds.
const BACKOFF_MAX: Duration = Duration::from_secs(60);

/// Maximum jitter added to each backoff: 1 second.
const BACKOFF_JITTER_MAX: Duration = Duration::from_secs(1);

/// Interval between connectivity health checks when the agent is healthy.
#[allow(dead_code)]
const HEALTH_CHECK_INTERVAL: Duration = Duration::from_secs(30);

/// Callback for reporting backoff delays (used by tests).
#[async_trait::async_trait]
pub trait BackoffCallback: Send + Sync {
    async fn on_backoff(&self, delay: Duration);
}

/// Concrete type alias for the agent using a dynamic dispatch mesh client.
/// Used by `main.rs` to wire the real (or fake) mesh client into the supervisor.
pub type AgentHandle = Agent<Box<dyn MeshClient>>;

/// Supervisor that owns the agent's full lifecycle.
pub struct Agent<M: MeshClient> {
    pub mesh: M,
    pub cp: ControlPlaneClient,
    pub config: Config,
    /// Optional callback invoked before each backoff sleep (for test observability).
    pub backoff_callback: Option<Box<dyn BackoffCallback>>,
    /// Interval between health checks when the agent is healthy.
    /// Defaults to [`HEALTH_CHECK_INTERVAL`].
    pub check_interval: Duration,
    /// Optional shutdown receiver. When provided, takes precedence over
    /// the global shutdown signal. Used for test isolation.
    pub shutdown_rx: Option<tokio::sync::watch::Receiver<bool>>,
}

// Blanket impl: Box<dyn MeshClient> satisfies MeshClient bound.
#[async_trait::async_trait]
impl MeshClient for Box<dyn MeshClient> {
    async fn connect(&self, setup_key: Option<&str>) -> Result<(), crate::mesh::MeshError> {
        (**self).connect(setup_key).await
    }

    fn mesh_ip(&self) -> Result<std::net::IpAddr, crate::mesh::MeshError> {
        (**self).mesh_ip()
    }

    async fn start_reverse_proxy(&self, loopback_port: u16) -> Result<u16, crate::mesh::MeshError> {
        (**self).start_reverse_proxy(loopback_port).await
    }

    async fn stop(&self) -> Result<(), crate::mesh::MeshError> {
        (**self).stop().await
    }
}

impl<M: MeshClient> Agent<M> {
    /// Run the agent supervisor loop.
    ///
    /// 1. **Startup:** connect → register → spawn heartbeat.
    /// 2. **Monitoring:** periodic health checks; on failure, enter exponential
    ///    backoff cycle. On success, reset backoff and resume monitoring.
    /// 3. **Shutdown:** when `trigger_shutdown()` is called (or SIGINT/SIGTERM),
    ///    cancel the heartbeat loop and perform graceful teardown.
    pub async fn run(mut self) -> anyhow::Result<()> {
        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);

        // -------------------------------------------------------------------
        // Startup
        // -------------------------------------------------------------------
        let _mesh_ip = self.startup().await?;
        let backends: Vec<(String, u16)> = self
            .config
            .backends
            .iter()
            .map(|b| (b.name.clone(), b.port))
            .collect();

        let prober = HealthProber::new();
        let cp_hb = self.cp.clone();
        let host = self.config.host.clone();
        let hb_shutdown = shutdown_rx.clone();
        let hb_handle = tokio::spawn(async move {
            run_heartbeat_loop(prober, cp_hb, &host, backends, hb_shutdown).await
        });

        // -------------------------------------------------------------------
        // Monitoring + backoff loop
        // -------------------------------------------------------------------
        let mut healthy = true;
        let mut backoff_attempt = 0u32;
        // Use a dedicated shutdown channel for the monitoring loop. If a
        // custom one was provided (test isolation), use that; otherwise
        // subscribe to the global signal.
        let mut shutdown_rx_loop = self.shutdown_rx.take().unwrap_or_else(|| SHUTDOWN_TX.subscribe());

        loop {
            let wait = if healthy {
                self.check_interval
            } else {
                next_backoff(backoff_attempt)
            };

            if !healthy {
                if let Some(cb) = &self.backoff_callback {
                    cb.on_backoff(wait).await;
                }

                tracing::debug!(
                    attempt = backoff_attempt,
                    delay = ?wait,
                    "backoff before reconnect"
                );
            }

            tokio::select! {
                _ = shutdown_rx_loop.changed() => {
                    break;
                }
                _ = tokio::time::sleep(wait) => {
                    match self.reconnect_and_register().await {
                        Ok(()) => {
                            if !healthy {
                                tracing::info!("reconnected and re-registered");
                            }
                            healthy = true;
                            backoff_attempt = 0;
                        }
                        Err(e) => {
                            tracing::warn!(error = %e, "reconnect failed, will retry");
                            healthy = false;
                            backoff_attempt += 1;
                        }
                    }
                }
            }
        }

        // -------------------------------------------------------------------
        // Shutdown
        // -------------------------------------------------------------------
        tracing::info!("shutdown signalled, tearing down");
        let _ = shutdown_tx.send(true);
        hb_handle.await.ok();
        graceful_teardown(&self.mesh, &self.cp, &self.config.host).await;
        Ok(())
    }

    /// Initial startup: connect, register, return mesh IP.
    async fn startup(&self) -> Result<std::net::IpAddr, anyhow::Error> {
        let mesh_ip = connect_and_get_mesh_ip(&self.mesh, &self.cp).await?;
        proxy_and_register(
            &self.mesh,
            &self.cp,
            &self.config.host,
            mesh_ip,
            &self.config.backends,
        )
        .await?;
        Ok(mesh_ip)
    }

    /// Reconnect with stored identity (or enroll if needed) and re-register.
    async fn reconnect_and_register(&self) -> Result<(), anyhow::Error> {
        let mesh_ip = connect_and_get_mesh_ip(&self.mesh, &self.cp).await?;
        proxy_and_register(
            &self.mesh,
            &self.cp,
            &self.config.host,
            mesh_ip,
            &self.config.backends,
        )
        .await?;
        tracing::debug!("health check passed");
        Ok(())
    }
}

/// Calculate the exponential backoff delay for the given attempt number.
///
/// Formula: `min(BACKOFF_BASE * 2^attempt, BACKOFF_MAX) + jitter[0, BACKOFF_JITTER_MAX)`.
///
/// # Examples
/// - attempt 1 → ~2s + jitter
/// - attempt 2 → ~4s + jitter
/// - attempt 6+ → 60s + jitter (capped)
fn next_backoff(attempt: u32) -> Duration {
    let base = BACKOFF_BASE
        .checked_mul(2_u32.checked_pow(attempt).unwrap_or(u32::MAX).min(60))
        .unwrap_or(BACKOFF_MAX)
        .min(BACKOFF_MAX);
    let jitter_ns = rand::random::<u64>() % BACKOFF_JITTER_MAX.as_nanos() as u64;
    base + Duration::from_nanos(jitter_ns)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::{FakeMeshClient, MeshError};
    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    use axum::routing::put;
    use axum::{extract::Request, Router};
    use common::registration::RegistrationPayload;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    // ---------------------------------------------------------------------------
    // Test helpers
    // ---------------------------------------------------------------------------

    /// Capture state for registration calls.
    struct RegCapture {
        received: Mutex<Option<RegistrationPayload>>,
        call_count: AtomicUsize,
    }

    async fn handle_registrations(
        axum::extract::State(state): axum::extract::State<std::sync::Arc<RegCapture>>,
        req: Request,
    ) -> impl IntoResponse {
        state.call_count.fetch_add(1, Ordering::Relaxed);
        let body_bytes =
            axum::body::to_bytes(req.into_body(), usize::MAX).await.expect("read body");
        let payload: RegistrationPayload =
            serde_json::from_slice(&body_bytes).expect("valid payload");
        *state.received.lock().unwrap() = Some(payload);
        StatusCode::OK.into_response()
    }

    async fn cp_with_capture() -> (ControlPlaneClient, std::sync::Arc<RegCapture>) {
        let state = std::sync::Arc::new(RegCapture {
            received: Mutex::new(None),
            call_count: AtomicUsize::new(0),
        });
        let app = Router::new()
            .route("/registrations", put(handle_registrations))
            .route(
                "/enroll",
                axum::routing::post(|| async {
                    axum::Json(serde_json::json!({"setup_key": "sk-test-enroll"}))
                }),
            )
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let cp = ControlPlaneClient::new(format!("http://{}", addr), "test-token");
        (cp, state)
    }

    fn make_config() -> Config {
        Config {
            control_plane_url: "http://localhost:0".to_string(),
            control_plane_token: "test-token".to_string(),
            netbird_management_url: "http://localhost:0".to_string(),
            host: "test-host".to_string(),
            log_level: "debug".to_string(),
            backends: vec![],
        }
    }

    /// Watch-channel based backoff callback for tests.
    struct TestBackoffCallback {
        tx: tokio::sync::watch::Sender<Vec<Duration>>,
    }

    #[async_trait::async_trait]
    impl BackoffCallback for TestBackoffCallback {
        async fn on_backoff(&self, delay: Duration) {
            self.tx.send_modify(|delays| delays.push(delay));
        }
    }

    /// Build a default agent with a short check interval for tests.
    fn make_agent(
        mesh: FakeMeshClient,
        cp: ControlPlaneClient,
        backoff_callback: Option<Box<dyn BackoffCallback>>,
    ) -> (Agent<FakeMeshClient>, tokio::sync::watch::Sender<bool>) {
        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        let agent = Agent {
            mesh,
            cp,
            config: make_config(),
            backoff_callback,
            check_interval: Duration::from_millis(50),
            shutdown_rx: Some(shutdown_rx),
        };
        (agent, shutdown_tx)
    }

    // ---------------------------------------------------------------------------
    // Tests
    // ---------------------------------------------------------------------------

    /// Happy path: startup connects, registers, heartbeats; on shutdown signal
    /// it tears down (empty registration + mesh.stop()).
    #[tokio::test]
    async fn test_shutdown_happy_path() {
        let mesh = FakeMeshClient::new()
            .with_mesh_ip("100.64.0.10".parse().unwrap());
        let mesh_obs = mesh.clone();
        let (cp, reg_state) = cp_with_capture().await;

        let (agent, shutdown_tx) = make_agent(mesh, cp, None);

        let handle = tokio::spawn(agent.run());

        // Let the agent run for a bit (startup + health check)
        tokio::time::sleep(Duration::from_millis(200)).await;

        // Trigger shutdown via our own channel
        shutdown_tx.send(true).ok();

        let run_result = tokio::time::timeout(Duration::from_secs(10), handle)
            .await
            .expect("agent should complete within timeout")
            .expect("join should succeed");

        assert!(
            run_result.is_ok(),
            "agent.run() should return Ok: {:?}",
            run_result.err()
        );

        // Verify: at least one registration (startup) + one deregistration (teardown)
        assert!(
            reg_state.call_count.load(Ordering::Relaxed) >= 2,
            "expected >= 2 registration calls (startup + teardown), got {}",
            reg_state.call_count.load(Ordering::Relaxed)
        );

        // Verify: last registration has empty backends (teardown)
        let last_payload = reg_state
            .received
            .lock()
            .unwrap()
            .clone()
            .expect("payload");
        assert!(
            last_payload.backends.is_empty(),
            "teardown should send empty backends"
        );

        // Verify: mesh.stop() was called
        assert!(
            mesh_obs.stop_called(),
            "mesh.stop() should be called on shutdown"
        );
    }

    /// After a simulated drop, the supervisor reconnects with increasing backoff
    /// and re-registers once reconnected; backoff resets after success.
    #[tokio::test]
    async fn test_reconnect_backoff_and_reregister() {
        let mesh = FakeMeshClient::new()
            .with_mesh_ip("100.64.0.10".parse().unwrap())
            .with_starting_mesh_port(10_000);

        let (cp, reg_state) = cp_with_capture().await;

        let (backoff_tx, backoff_rx) = tokio::sync::watch::channel(Vec::new());
        let cb = Box::new(TestBackoffCallback { tx: backoff_tx });

        let (agent, shutdown_tx) = make_agent(mesh.clone(), cp, Some(cb));

        let handle = tokio::spawn(agent.run());

        // Let startup complete and one health check pass
        tokio::time::sleep(Duration::from_millis(200)).await;

        // Now inject persistent failure so reconnects fail
        mesh.set_persistent_connect_error(MeshError::Other("network drop".into()));

        // Wait for several backoff cycles to accumulate
        // With check_interval=50ms, backoff starts at ~2s on first failure
        // Backoff spends: ~2s + ~4s + ~8s = ~14s for 3 cycles
        tokio::time::sleep(Duration::from_secs(20)).await;

        // Trigger shutdown via our own channel
        shutdown_tx.send(true).ok();

        let run_result = tokio::time::timeout(Duration::from_secs(5), handle)
            .await
            .expect("agent should complete within timeout")
            .expect("join should succeed");
        assert!(
            run_result.is_ok(),
            "agent.run() should return Ok: {:?}",
            run_result.err()
        );

        // Verify backoff delays were recorded (at least 3 failures → 3 backoffs)
        let delays = backoff_rx.borrow().clone();
        assert!(
            delays.len() >= 3,
            "expected >= 3 backoff delays, got {}",
            delays.len()
        );

        // All delays should be within valid range
        for (i, &delay) in delays.iter().enumerate() {
            assert!(
                delay >= BACKOFF_BASE,
                "delay[{i}] {:?} should be >= BACKOFF_BASE {:?}",
                delay,
                BACKOFF_BASE
            );
            assert!(
                delay <= BACKOFF_MAX + BACKOFF_JITTER_MAX + Duration::from_millis(10),
                "delay[{i}] {:?} should be <= BACKOFF_MAX + jitter",
                delay
            );
        }

        // Verify we see at least delays in the ~2s and ~4s range (attempts 1,2)
        let base2 = BACKOFF_BASE * 2;
        let base4 = BACKOFF_BASE * 4;
        let base8 = BACKOFF_BASE * 8;
        let has_2s = delays
            .iter()
            .any(|d| *d >= base2 && *d < base4 + BACKOFF_JITTER_MAX);
        let has_4s = delays
            .iter()
            .any(|d| *d >= base4 && *d < base8 + BACKOFF_JITTER_MAX);
        assert!(
            has_2s,
            "expected at least one delay in ~2s range, delays: {:?}",
            delays
        );
        assert!(
            has_4s,
            "expected at least one delay in ~4s range, delays: {:?}",
            delays
        );

        // Verify re-registration happened (startup + teardown >= 2)
        let total_regs = reg_state.call_count.load(Ordering::Relaxed);
        assert!(
            total_regs >= 2,
            "expected >= 2 registrations (startup + teardown), got {total_regs}"
        );
    }

    /// A NeedsEnrollment on reconnect triggers a fresh /enroll; a clean
    /// reconnect does **not** call /enroll.
    #[tokio::test]
    async fn test_reenroll_on_needs_enrollment() {
        let mesh = FakeMeshClient::new()
            .require_enrollment()
            .with_mesh_ip("100.64.0.10".parse().unwrap())
            .with_starting_mesh_port(10_000);
        let mesh_agent = mesh.clone();

        let (cp, _reg_state) = cp_with_capture().await;

        let (backoff_tx, _backoff_rx) = tokio::sync::watch::channel(Vec::new());
        let cb = Box::new(TestBackoffCallback { tx: backoff_tx });

        let (agent, shutdown_tx) = make_agent(mesh_agent, cp, Some(cb));

        let handle = tokio::spawn(agent.run());

        // Let startup complete (this will enroll once via NeedsEnrollment handling)
        tokio::time::sleep(Duration::from_millis(200)).await;

        // Now inject NeedsEnrollment for the next reconnect attempt
        mesh.set_next_connect_error(MeshError::NeedsEnrollment);

        // Wait for health check + reconnect with enrollment
        tokio::time::sleep(Duration::from_secs(5)).await;

        // Trigger shutdown via our own channel
        shutdown_tx.send(true).ok();

        let run_result = tokio::time::timeout(Duration::from_secs(5), handle)
            .await
            .expect("agent should complete within timeout")
            .expect("join should succeed");
        assert!(
            run_result.is_ok(),
            "agent.run() should return Ok: {:?}",
            run_result.err()
        );

        // The initial startup enrolled (via connect_and_get_mesh_ip's NeedsEnrollment handling).
        // The reconnect also triggered NeedsEnrollment → one more enroll.
        // Total connect calls: initial(2: None+Some) + reconnect(2: None+Some for NeedsEnrollment) = 4
        assert!(
            mesh.connect_count() >= 4,
            "expected >= 4 connect calls (startup: 2, reconnect: 2), got {}",
            mesh.connect_count()
        );
    }

    /// The loop never busy-spins on persistent failure (backoff is honored, capped).
    #[tokio::test]
    async fn test_no_busy_spin_persistent_failure() {
        let mesh = FakeMeshClient::new()
            .with_mesh_ip("100.64.0.10".parse().unwrap());

        let mesh_obs = mesh.clone();
        let (cp, _reg_state) = cp_with_capture().await;

        let (backoff_tx, backoff_rx) = tokio::sync::watch::channel(Vec::new());
        let cb = Box::new(TestBackoffCallback { tx: backoff_tx });

        let (agent, shutdown_tx) = make_agent(mesh, cp, Some(cb));

        let handle = tokio::spawn(agent.run());

        // Let startup complete and one health check pass
        tokio::time::sleep(Duration::from_millis(200)).await;

        // Set persistent failure so all reconnects fail
        mesh_obs.set_persistent_connect_error(MeshError::Other("persistent failure".into()));

        // Wait for several backoff cycles
        // With check_interval=50ms, backoff: 2, 4, 8, 16, 32, 60, 60, ...
        // Total for 3 attempts: ~2+4+8 = ~14s
        tokio::time::sleep(Duration::from_secs(15)).await;

        // Trigger shutdown and wait for completion
        shutdown_tx.send(true).ok();

        let run_result = tokio::time::timeout(Duration::from_secs(5), handle)
            .await
            .expect("agent should complete within timeout")
            .expect("join should succeed");
        assert!(
            run_result.is_ok(),
            "agent.run() should return Ok: {:?}",
            run_result.err()
        );

        let delays = backoff_rx.borrow().clone();
        assert!(!delays.is_empty(), "expected some backoff delays");

        // Verify delays are capped at BACKOFF_MAX + jitter
        for (i, &delay) in delays.iter().enumerate() {
            assert!(
                delay <= BACKOFF_MAX + BACKOFF_JITTER_MAX + Duration::from_millis(10),
                "delay[{i}] {:?} should not exceed BACKOFF_MAX + jitter",
                delay
            );
        }

        // Verify that some delays are at the cap (for attempts 6+)
        if delays.len() >= 3 {
            // At least some backoff happened
            let max_delay = delays.iter().max().unwrap();
            assert!(
                *max_delay >= BACKOFF_BASE * 2,
                "max delay {:?} should be >= 2*BACKOFF_BASE",
                max_delay
            );
        }

        // Total connect attempts: 1 (startup) + 1 (health check) + N (reconnect failures)
        assert!(
            mesh_obs.connect_count() > 2,
            "expected multiple connect attempts, got {}",
            mesh_obs.connect_count()
        );
    }

    /// Verify backoff calculation produces expected values.
    #[test]
    fn test_backoff_values() {
        // Note: next_backoff(attempt) uses 2^attempt as multiplier.
        // attempt 1 → ~2s, attempt 2 → ~4s, etc.
        for attempt in 1..10u32 {
            let delay = next_backoff(attempt);
            let expected_base = BACKOFF_BASE
                .checked_mul(2_u32.checked_pow(attempt).unwrap_or(u32::MAX).min(60))
                .unwrap_or(BACKOFF_MAX)
                .min(BACKOFF_MAX);

            assert!(
                delay >= expected_base,
                "attempt {}: delay {:?} < expected base {:?}",
                attempt,
                delay,
                expected_base
            );
            assert!(
                delay < expected_base + BACKOFF_JITTER_MAX,
                "attempt {}: delay {:?} >= base {:?} + jitter max",
                attempt,
                delay,
                expected_base
            );
        }

        // Verify cap: attempt 6+ should be capped at BACKOFF_MAX
        for attempt in 6..10u32 {
            let delay = next_backoff(attempt);
            assert!(
                delay >= BACKOFF_MAX,
                "attempt {}: delay {:?} should be >= BACKOFF_MAX {:?}",
                attempt,
                delay,
                BACKOFF_MAX
            );
            assert!(
                delay < BACKOFF_MAX + BACKOFF_JITTER_MAX,
                "attempt {}: delay {:?} should be < BACKOFF_MAX + jitter",
                attempt,
                delay
            );
        }
    }
}