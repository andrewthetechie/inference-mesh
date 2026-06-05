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

/// Semantics the proxy needs from a mesh client.
#[async_trait]
pub trait MeshClient: Send + Sync {
    /// Connect to the mesh. `setup_key = None` means reconnect with stored identity.
    async fn connect(&self, setup_key: Option<&str>) -> Result<(), MeshError>;

    /// This host's mesh (overlay) IP, valid after a successful connect.
    fn mesh_ip(&self) -> Result<std::net::IpAddr, MeshError>;

    /// Best-effort teardown.
    async fn stop(&self) -> Result<(), MeshError>;
}

/// Fake implementation of [`MeshClient`] for builds without the `netbird` feature.
pub struct DummyMeshClient;

impl DummyMeshClient {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl MeshClient for DummyMeshClient {
    async fn connect(&self, _setup_key: Option<&str>) -> Result<(), MeshError> {
        Err(MeshError::Other(
            "netbird feature not enabled; cannot connect".into(),
        ))
    }

    fn mesh_ip(&self) -> Result<std::net::IpAddr, MeshError> {
        Err(MeshError::NotConnected)
    }

    async fn stop(&self) -> Result<(), MeshError> {
        Ok(())
    }
}

#[cfg(feature = "netbird")]
mod netbird_impl;

#[cfg(feature = "netbird")]
pub use netbird_impl::NetbirdMeshClient;
