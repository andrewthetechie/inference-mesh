use std::net::IpAddr;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;

use super::{MeshClient, MeshError};

/// Internal mutable state shared across clones and async calls.
struct FakeState {
    /// When `true`, the first `connect(None)` returns `NeedsEnrollment`.
    require_enrollment: bool,
    /// Becomes `true` after a successful `connect(Some(key))`.
    enrolled: bool,
    /// Whether the client is considered connected.
    connected: bool,
    /// Configured mesh overlay IP.
    mesh_ip: Option<IpAddr>,
    /// Loopback ports recorded from `start_reverse_proxy` calls.
    reverse_proxy_loopback_ports: Vec<u16>,
    /// Whether `stop()` has been called.
    stop_called: bool,
    /// Override error for `connect`. When `Some`, the next `connect` returns this error.
    next_connect_error: Option<MeshError>,
    /// Number of `connect` calls that must fail before succeeding.
    connect_failures_remaining: usize,
    /// Error to return during injected `connect` failures.
    connect_failure_error: MeshError,
    /// Persistent error for all `connect` calls. Takes priority over everything except one-shot.
    persistent_connect_error: Option<MeshError>,
    /// Base port for deterministic reverse-proxy mesh port assignment.
    next_mesh_port: u16,
    /// Total number of `connect` calls made.
    connect_count: usize,
}

/// Configurable fake implementation of [`MeshClient`] for unit tests.
///
/// Clones share the same internal state via `Arc<Mutex<>>`.
pub struct FakeMeshClient {
    state: Arc<Mutex<FakeState>>,
}

impl FakeMeshClient {
    /// Create a new `FakeMeshClient` with default settings:
    /// - No enrollment required
    /// - No mesh IP (returns `NotConnected` until connected)
    /// - No injected failures
    /// - Mesh ports start at 10_000
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(FakeState {
                require_enrollment: false,
                enrolled: false,
                connected: false,
                mesh_ip: None,
                reverse_proxy_loopback_ports: Vec::new(),
                stop_called: false,
                next_connect_error: None,
                connect_failures_remaining: 0,
                connect_failure_error: MeshError::Other("injected failure".into()),
                persistent_connect_error: None,
                next_mesh_port: 10_000,
                connect_count: 0,
            })),
        }
    }

    /// Require enrollment: first `connect(None)` will return `NeedsEnrollment`;
    /// `connect(Some(key))` will succeed and mark the client enrolled.
    pub fn require_enrollment(self) -> Self {
        self.state.lock().unwrap().require_enrollment = true;
        self
    }

    /// Set the mesh IP returned by `mesh_ip()` after a successful connect.
    pub fn with_mesh_ip(self, ip: IpAddr) -> Self {
        self.state.lock().unwrap().mesh_ip = Some(ip);
        self
    }

    /// Set the starting mesh port for `start_reverse_proxy`. Each call increments by 1.
    pub fn with_starting_mesh_port(self, port: u16) -> Self {
        self.state.lock().unwrap().next_mesh_port = port;
        self
    }

    /// Inject `n` consecutive `connect` failures before allowing success.
    pub fn inject_connect_failures(&self, n: usize, error: MeshError) {
        let mut state = self.state.lock().unwrap();
        state.connect_failures_remaining = n;
        state.connect_failure_error = error;
    }

    /// Set an override error for the very next `connect` call.
    pub fn set_next_connect_error(&self, error: MeshError) {
        self.state.lock().unwrap().next_connect_error = Some(error);
    }

    /// Set a persistent error for all `connect` calls until cleared.
    /// Takes priority over enrollment checks and counter-based failures.
    pub fn set_persistent_connect_error(&self, error: MeshError) {
        self.state.lock().unwrap().persistent_connect_error = Some(error);
    }

    /// Clear the persistent connect error.
    pub fn clear_persistent_connect_error(&self) {
        self.state.lock().unwrap().persistent_connect_error = None;
    }

    // -- Observers --

    /// Number of times `connect()` has been called.
    pub fn connect_count(&self) -> usize {
        self.state.lock().unwrap().connect_count
    }

    /// Whether `stop()` has been called.
    pub fn stop_called(&self) -> bool {
        self.state.lock().unwrap().stop_called
    }

    /// Loopback ports passed to `start_reverse_proxy`, in call order.
    pub fn reverse_proxy_loopback_ports(&self) -> Vec<u16> {
        self.state.lock().unwrap().reverse_proxy_loopback_ports.clone()
    }

    /// Whether the fake considers itself connected.
    pub fn is_connected(&self) -> bool {
        self.state.lock().unwrap().connected
    }
}

impl Clone for FakeMeshClient {
    fn clone(&self) -> Self {
        Self {
            state: self.state.clone(),
        }
    }
}

impl Default for FakeMeshClient {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl MeshClient for FakeMeshClient {
    async fn connect(&self, setup_key: Option<&str>) -> Result<(), MeshError> {
        let mut state = self.state.lock().unwrap();
        state.connect_count += 1;

        // Check one-shot override error first
        if let Some(err) = state.next_connect_error.take() {
            return Err(err);
        }

        // Check persistent error (takes priority over counter-based failures)
        if let Some(ref err) = state.persistent_connect_error {
            return Err(err.clone());
        }

        // Check injected failure counter
        if state.connect_failures_remaining > 0 {
            state.connect_failures_remaining -= 1;
            return Err(state.connect_failure_error.clone());
        }

        // Enrollment check: if enrollment is required and no setup key provided,
        // and we haven't been enrolled yet, return NeedsEnrollment.
        if state.require_enrollment && setup_key.is_none() && !state.enrolled {
            return Err(MeshError::NeedsEnrollment);
        }

        // If a setup key is provided and enrollment is required, mark as enrolled.
        if state.require_enrollment && setup_key.is_some() {
            state.enrolled = true;
        }

        state.connected = true;
        Ok(())
    }

    fn mesh_ip(&self) -> Result<IpAddr, MeshError> {
        let state = self.state.lock().unwrap();
        if !state.connected {
            return Err(MeshError::NotConnected);
        }
        state.mesh_ip.ok_or(MeshError::NotConnected)
    }

    async fn start_reverse_proxy(&self, loopback_port: u16) -> Result<u16, MeshError> {
        let mut state = self.state.lock().unwrap();
        if !state.connected {
            return Err(MeshError::NotConnected);
        }
        let port = state.next_mesh_port;
        state.next_mesh_port += 1;
        state.reverse_proxy_loopback_ports.push(loopback_port);
        Ok(port)
    }

    async fn stop(&self) -> Result<(), MeshError> {
        let mut state = self.state.lock().unwrap();
        state.connected = false;
        state.stop_called = true;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn connect_succeeds_by_default() {
        let client = FakeMeshClient::new();
        assert!(client.connect(None).await.is_ok());
        assert!(client.is_connected());
        assert_eq!(client.connect_count(), 1);
    }

    #[tokio::test]
    async fn enrollment_needs_setup_key() {
        let client = FakeMeshClient::new().require_enrollment();

        // First connect without key fails
        let err = client.connect(None).await.unwrap_err();
        assert!(matches!(err, MeshError::NeedsEnrollment));

        // Connect with a setup key succeeds
        assert!(client.connect(Some("sk-test-123")).await.is_ok());
        assert!(client.is_connected());
        assert_eq!(client.connect_count(), 2);
    }

    #[tokio::test]
    async fn enrollment_reconnect_without_key_succeeds_after_enrolled() {
        let client = FakeMeshClient::new().require_enrollment();

        // Enroll with a key
        assert!(client.connect(Some("sk-test")).await.is_ok());

        // Now connect(None) should succeed (reconnect with stored identity)
        assert!(client.connect(None).await.is_ok());
    }

    #[tokio::test]
    async fn mesh_ip_returns_configured_ip() {
        let ip = "100.64.0.1".parse::<IpAddr>().unwrap();
        let client = FakeMeshClient::new().with_mesh_ip(ip);

        assert!(client.connect(None).await.is_ok());
        assert_eq!(client.mesh_ip().unwrap(), ip);
    }

    #[tokio::test]
    async fn mesh_ip_not_connected_error() {
        let client = FakeMeshClient::new();
        let err = client.mesh_ip().unwrap_err();
        assert!(matches!(err, MeshError::NotConnected));
    }

    #[tokio::test]
    async fn reverse_proxy_assigns_ports_and_records_loopback() {
        let client = FakeMeshClient::new()
            .with_mesh_ip("100.64.0.1".parse().unwrap())
            .with_starting_mesh_port(20_000);

        assert!(client.connect(None).await.is_ok());

        let port1 = client.start_reverse_proxy(8080).await.unwrap();
        let port2 = client.start_reverse_proxy(9090).await.unwrap();

        assert_eq!(port1, 20_000);
        assert_eq!(port2, 20_001);
        assert_eq!(client.reverse_proxy_loopback_ports(), vec![8080, 9090]);
    }

    #[tokio::test]
    async fn reverse_proxy_not_connected_error() {
        let client = FakeMeshClient::new();
        let err = client.start_reverse_proxy(8080).await.unwrap_err();
        assert!(matches!(err, MeshError::NotConnected));
    }

    #[tokio::test]
    async fn stop_flips_flag() {
        let client = FakeMeshClient::new();
        assert!(client.connect(None).await.is_ok());
        assert!(!client.stop_called());

        assert!(client.stop().await.is_ok());
        assert!(client.stop_called());
        assert!(!client.is_connected());
    }

    #[tokio::test]
    async fn connect_failure_injection() {
        let client = FakeMeshClient::new();
        client.inject_connect_failures(2, MeshError::Other("timeout".into()));

        // First two calls fail
        let err1 = client.connect(None).await.unwrap_err();
        let err2 = client.connect(None).await.unwrap_err();
        assert_eq!(err1.to_string(), "mesh error: timeout");
        assert_eq!(err2.to_string(), "mesh error: timeout");

        // Third call succeeds
        assert!(client.connect(None).await.is_ok());
        assert_eq!(client.connect_count(), 3);
    }

    #[tokio::test]
    async fn next_connect_error_one_shot() {
        let client = FakeMeshClient::new();
        client.set_next_connect_error(MeshError::Other("one-shot".into()));

        let err = client.connect(None).await.unwrap_err();
        assert_eq!(err.to_string(), "mesh error: one-shot");

        // Next call succeeds (override was consumed)
        assert!(client.connect(None).await.is_ok());
    }

    #[tokio::test]
    async fn default_mesh_port_starts_at_10000() {
        let client = FakeMeshClient::new()
            .with_mesh_ip("100.64.0.1".parse().unwrap());

        assert!(client.connect(None).await.is_ok());
        let port = client.start_reverse_proxy(8080).await.unwrap();
        assert_eq!(port, 10_000);
    }
}
