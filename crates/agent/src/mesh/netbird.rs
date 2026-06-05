//! Real NetBird mesh client backed by `netbird-embed`.
//!
//! Implements [`MeshClient`] by wrapping `netbird_embed::Client`.
//!
//! # Manual integration test
//!
//! A real mesh round-trip cannot run in normal CI (requires a self-hosted NetBird
//! stack). The `#[ignore]`d test below documents the manual procedure.
//!
//! ## Manual round-trip procedure
//!
//! 1. Provision a self-hosted NetBird stack (management, signal, relay, coturn) — see
//!    Phase S spike runbook (`docs/prd/007-netbird-embed-spike.md`).
//! 2. On node A, create a setup key via the management API and start the agent:
//!    ```bash
//!    # Generate a one-time setup key from the NetBird management API
//!    SETUP_KEY=$(curl -s -X POST https://netbird.example.com/api/v1/setup-keys \
//!      -H "Authorization: Bearer <admin-token>" \
//!      -d '{"name":"agent-a","expires_in":"24h","multi_use":false}' | jq -r .key)
//!
//!    AGENT_CONFIG=$(mktemp)/agent.toml
//!    cat > "$AGENT_CONFIG" <<EOF
//!    control_plane_url = "https://cp.example.com"
//!    control_plane_token = "ri_live_test123"
//!    netbird_management_url = "https://netbird.example.com"
//!    host = "node-a"
//!
//!    [[backends]]
//!    name = "echo"
//!    type = "llamacpp"
//!    port = 18080
//!    model = "test"
//!    EOF
//!
//!    # Start a simple echo server on loopback
//!    python3 -m http.server 18080 &
//!
//!    cargo run --package agent -- --config "$AGENT_CONFIG"
//!    ```
//! 3. On node B, repeat with a different host name and setup key.
//! 4. From node B, verify reachability:
//!    ```bash
//!    curl http://<node-a-mesh-ip>:<mesh-port>/health
//!    ```
//!    A `200` response confirms the full data path: node B → NetBird overlay →
//!    node A reverse proxy → loopback backend.
//! 5. Verify reconnect: stop node A's agent, wait 5s, restart it. The second start
//!    should reconnect using the stored identity at `~/.netbird/config.json` without
//!    needing a new setup key.

use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::Mutex;

use async_trait::async_trait;
use netbird_embed::{Client, ClientOptions};

use super::{MeshClient, MeshError};

/// Default path where netbird-embed persists the node identity.
const NETBIRD_CONFIG_PATH: &str = ".netbird/config.json";

/// Real mesh client backed by `netbird-embed` (ADR-0002).
///
/// Construct with [`NetbirdMeshClient::new`], passing the management URL and
/// device name (typically the configured `host`).
pub struct NetbirdMeshClient {
    management_url: String,
    host: String,
    inner: Mutex<Option<Client>>,
}

impl NetbirdMeshClient {
    /// Create a new `NetbirdMeshClient`.
    ///
    /// `management_url` is the NetBird management server URL.
    /// `host` is used as the device name on the mesh.
    pub fn new(management_url: impl Into<String>, host: impl Into<String>) -> Self {
        Self {
            management_url: management_url.into(),
            host: host.into(),
            inner: Mutex::new(None),
        }
    }

    /// Check whether a stored NetBird identity exists at the default path.
    fn has_stored_identity() -> bool {
        let mut path = PathBuf::from(std::env::var("HOME").unwrap_or_default());
        path.push(NETBIRD_CONFIG_PATH);
        path.exists()
    }

    /// Build `ClientOptions` for the enroll path (with a setup key).
    fn enroll_opts(&self, setup_key: &str) -> ClientOptions {
        ClientOptions {
            setup_key: Some(setup_key.to_string()),
            management_url: Some(self.management_url.clone()),
            device_name: Some(self.host.clone()),
            ..Default::default()
        }
    }

    /// Build `ClientOptions` for the reconnect path (stored identity, no setup key).
    fn reconnect_opts(&self) -> ClientOptions {
        ClientOptions {
            setup_key: None,
            management_url: Some(self.management_url.clone()),
            device_name: Some(self.host.clone()),
            ..Default::default()
        }
    }

    /// Find an available ephemeral port by binding a UDP socket to port 0.
    fn find_available_port() -> u16 {
        std::net::UdpSocket::bind("127.0.0.1:0")
            .and_then(|s| s.local_addr())
            .map(|a| a.port())
            .unwrap_or(0)
    }
}

#[async_trait]
impl MeshClient for NetbirdMeshClient {
    async fn connect(&self, setup_key: Option<&str>) -> Result<(), MeshError> {
        let opts = match setup_key {
            Some(key) => self.enroll_opts(key),
            None => {
                if !Self::has_stored_identity() {
                    return Err(MeshError::NeedsEnrollment);
                }
                self.reconnect_opts()
            }
        };

        let client = Client::new(opts).map_err(|e| MeshError::Other(e.to_string()))?;
        client.start().map_err(|e| {
            let msg = e.to_string();
            if msg.contains("enroll")
                || msg.contains("identity")
                || msg.contains("rejected")
                || msg.contains("auth")
            {
                MeshError::NeedsEnrollment
            } else {
                MeshError::Other(msg)
            }
        })?;
        *self.inner.lock().unwrap() = Some(client);
        Ok(())
    }

    fn mesh_ip(&self) -> Result<IpAddr, MeshError> {
        let inner = self.inner.lock().unwrap();
        let client = inner.as_ref().ok_or(MeshError::NotConnected)?;
        let status = client.status().map_err(|e| MeshError::Other(e.to_string()))?;
        status
            .ip
            .parse()
            .map_err(|e| MeshError::Other(format!("invalid mesh IP '{}': {}", status.ip, e)))
    }

    async fn start_reverse_proxy(&self, loopback_port: u16) -> Result<u16, MeshError> {
        let inner = self.inner.lock().unwrap();
        let client = inner.as_ref().ok_or(MeshError::NotConnected)?;
        let mesh_port = Self::find_available_port();
        let target = format!("127.0.0.1:{loopback_port}");
        client
            .start_reverse_proxy(mesh_port, &target)
            .map_err(|e| MeshError::Other(e.to_string()))?;
        Ok(mesh_port)
    }

    async fn stop(&self) -> Result<(), MeshError> {
        let mut inner = self.inner.lock().unwrap();
        if let Some(client) = inner.as_mut() {
            client.stop().map_err(|e| MeshError::Other(e.to_string()))?;
        }
        *inner = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constructor_sets_fields() {
        let client = NetbirdMeshClient::new("https://netbird.example.com", "test-host");
        assert_eq!(client.management_url, "https://netbird.example.com");
        assert_eq!(client.host, "test-host");
        assert!(client.inner.lock().unwrap().is_none());
    }

    #[test]
    fn mesh_ip_not_connected_error() {
        let client = NetbirdMeshClient::new("https://netbird.example.com", "test-host");
        let err = client.mesh_ip().unwrap_err();
        assert!(matches!(err, MeshError::NotConnected));
    }

    #[tokio::test]
    async fn stop_without_connect_is_ok() {
        let client = NetbirdMeshClient::new("https://netbird.example.com", "test-host");
        assert!(client.stop().await.is_ok());
    }

    #[test]
    fn find_available_port_returns_nonzero() {
        let port = NetbirdMeshClient::find_available_port();
        assert!(port > 0, "expected a non-zero ephemeral port");
    }

    /// Manual integration test: connect to a real NetBird mesh, verify mesh IP,
    /// start a reverse proxy, and verify connectivity.
    ///
    /// Requires a self-hosted NetBird stack. See module-level documentation for
    /// the full procedure.
    #[tokio::test]
    #[ignore = "requires a self-hosted NetBird stack; see module docs for procedure"]
    async fn manual_round_trip() {
        // This test requires:
        // 1. A running NetBird management server
        // 2. A valid setup key
        // 3. A loopback backend serving on a known port
        //
        // Set environment variables:
        //   NETBIRD_MANAGEMENT_URL=https://netbird.example.com
        //   NETBIRD_SETUP_KEY=sk-xxxxx
        //   LOOPBACK_PORT=18080
        //
        // Then run: cargo test --package agent -- manual_round_trip --ignored --nocapture

        let management_url =
            std::env::var("NETBIRD_MANAGEMENT_URL").unwrap_or_default();
        let setup_key = std::env::var("NETBIRD_SETUP_KEY").unwrap_or_default();
        let loopback_port: u16 = std::env::var("LOOPBACK_PORT")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(18080);

        assert!(!management_url.is_empty(), "NETBIRD_MANAGEMENT_URL not set");
        assert!(!setup_key.is_empty(), "NETBIRD_SETUP_KEY not set");

        let client = NetbirdMeshClient::new(&management_url, "integration-test");

        // Connect with setup key
        client.connect(Some(&setup_key)).await.expect("connect failed");

        // Verify mesh IP
        let ip = client.mesh_ip().expect("mesh_ip failed");
        println!("Mesh IP: {ip}");
        match ip {
            IpAddr::V4(v4) => {
                assert!(v4.is_private(), "expected a private mesh overlay IPv4, got {v4}");
            }
            IpAddr::V6(v6) => {
                assert!(v6.is_unique_local(), "expected a ULA mesh overlay IPv6, got {v6}");
            }
        }

        // Start reverse proxy
        let mesh_port = client
            .start_reverse_proxy(loopback_port)
            .await
            .expect("start_reverse_proxy failed");
        println!("Reverse proxy bound to mesh port: {mesh_port}");
        assert!(mesh_port > 0, "expected a non-zero mesh port");

        // Stop
        client.stop().await.expect("stop failed");
    }
}
