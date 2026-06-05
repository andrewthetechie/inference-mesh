//! Mesh connectivity abstraction, real NetBird client, and test double.

mod fake;

#[cfg(feature = "netbird")]
mod netbird;

pub use fake::FakeMeshClient;

#[cfg(feature = "netbird")]
pub use netbird::NetbirdMeshClient;

use async_trait::async_trait;
use thiserror::Error;

/// Errors from mesh operations.
#[derive(Error, Debug, Clone)]
pub enum MeshError {
    #[error("mesh requires enrollment (no/rejected stored identity)")]
    NeedsEnrollment,
    #[error("not connected")]
    NotConnected,
    #[error("mesh error: {0}")]
    Other(String),
}

/// Semantics the agent needs from a mesh client, independent of the
/// underlying NetBird implementation.
#[async_trait]
pub trait MeshClient: Send + Sync {
    /// Connect to the mesh. `setup_key = None` means reconnect with stored identity.
    /// Returns `Err(MeshError::NeedsEnrollment)` when there is no/rejected stored identity
    /// and a setup key is required.
    async fn connect(&self, setup_key: Option<&str>) -> Result<(), MeshError>;

    /// This host's mesh (overlay) IP, valid after a successful connect.
    fn mesh_ip(&self) -> Result<std::net::IpAddr, MeshError>;

    /// Expose a loopback service on the mesh; returns the OS-assigned bound mesh port.
    async fn start_reverse_proxy(&self, loopback_port: u16) -> Result<u16, MeshError>;

    /// Best-effort teardown.
    async fn stop(&self) -> Result<(), MeshError>;
}
