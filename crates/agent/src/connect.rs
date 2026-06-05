//! Mesh connect / enrollment orchestration (PRD-004 IM-6).
//!
//! Reconnect-first policy: attempt reconnect with stored identity;
//! only enroll when the mesh signals `NeedsEnrollment`.
//!
//! **Device name seam** — the orchestrator does not construct the
//! `MeshClient`; it receives it already configured with `device_name = host`
//! (PRD-004 §Connect). Construction lives in IM-12.

use std::net::IpAddr;

use thiserror::Error;

use crate::control_plane::{CpError, ControlPlane};
use crate::mesh::{MeshClient, MeshError};

/// Errors from the connect+enroll orchestration.
#[derive(Error, Debug)]
pub enum ConnectError {
    #[error("mesh error (retryable): {0}")]
    RetryableMesh(#[from] MeshError),

    #[error("control-plane error (retryable): {0}")]
    RetryableCp(CpError),

    #[error("control-plane error (fatal): {0}")]
    FatalCp(CpError),
}

impl ConnectError {
    /// Returns `true` when the error is transient and the caller may retry.
    pub fn retryable(&self) -> bool {
        matches!(
            self,
            ConnectError::RetryableMesh(_) | ConnectError::RetryableCp(_)
        )
    }
}

/// Connect to the mesh, enrolling only when the stored identity is missing.
///
/// Flow:
/// 1. `mesh.connect(None)` — reconnect with stored identity.
/// 2. If `Err(MeshError::NeedsEnrollment)`, call `cp.enroll()` then
///    `mesh.connect(Some(&setup_key))`.
/// 3. Return `mesh.mesh_ip()` on success.
///
/// Retryable errors are surfaced (not retried here) so the caller
/// (IM-10 supervisor) can apply backoff.
pub async fn connect_and_get_mesh_ip(
    mesh: &dyn MeshClient,
    cp: &dyn ControlPlane,
) -> Result<IpAddr, ConnectError> {
    match mesh.connect(None).await {
        Ok(()) => {}
        Err(MeshError::NeedsEnrollment) => {
            let setup_key = cp
                .enroll()
                .await
                .map_err(|e| {
                    if e.retryable() {
                        ConnectError::RetryableCp(e)
                    } else {
                        ConnectError::FatalCp(e)
                    }
                })?;
            mesh.connect(Some(&setup_key))
                .await
                .map_err(ConnectError::RetryableMesh)?;
        }
        Err(e) => return Err(e.into()),
    }

    mesh.mesh_ip().map_err(ConnectError::RetryableMesh)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    use async_trait::async_trait;

    use super::*;
    use crate::control_plane::CpError;
    use crate::mesh::FakeMeshClient;

    /// Minimal fake control-plane client for connect tests.
    struct FakeCp {
        enroll_factory: Mutex<Box<dyn Fn() -> Result<String, CpError> + Send>>,
        enroll_count: AtomicUsize,
    }

    impl FakeCp {
        fn ok(key: &str) -> Self {
            let key = key.to_string();
            Self {
                enroll_factory: Mutex::new(Box::new(move || Ok(key.clone()))),
                enroll_count: AtomicUsize::new(0),
            }
        }

        fn error(err: impl Fn() -> CpError + Send + 'static) -> Self {
            Self {
                enroll_factory: Mutex::new(Box::new(move || Err(err()))),
                enroll_count: AtomicUsize::new(0),
            }
        }

        fn enroll_count(&self) -> usize {
            self.enroll_count.load(Ordering::Relaxed)
        }
    }

    #[async_trait]
    impl ControlPlane for FakeCp {
        async fn enroll(&self) -> Result<String, CpError> {
            self.enroll_count.fetch_add(1, Ordering::Relaxed);
            (self.enroll_factory.lock().unwrap())()
        }
    }

    #[tokio::test]
    async fn reconnect_cleanly_skips_enroll() {
        let mesh = FakeMeshClient::new()
            .with_mesh_ip("100.64.0.10".parse().unwrap());
        let cp = FakeCp::ok("sk-should-not-be-used");

        let ip = connect_and_get_mesh_ip(&mesh, &cp).await.unwrap();
        assert_eq!(ip, "100.64.0.10".parse::<IpAddr>().unwrap());
        assert_eq!(cp.enroll_count(), 0, "/enroll must not be called on clean reconnect");
        assert_eq!(mesh.connect_count(), 1);
    }

    #[tokio::test]
    async fn needs_enrollment_calls_enroll_then_connect_with_key() {
        let mesh = FakeMeshClient::new()
            .require_enrollment()
            .with_mesh_ip("100.64.0.20".parse().unwrap());
        let cp = FakeCp::ok("sk-from-cp");

        let ip = connect_and_get_mesh_ip(&mesh, &cp).await.unwrap();
        assert_eq!(ip, "100.64.0.20".parse::<IpAddr>().unwrap());
        assert_eq!(cp.enroll_count(), 1, "exactly one enroll call");
        assert_eq!(mesh.connect_count(), 2, "connect(None) + connect(Some(key))");
    }

    #[tokio::test]
    async fn enroll_503_is_retryable() {
        let mesh = FakeMeshClient::new()
            .require_enrollment()
            .with_mesh_ip("100.64.0.30".parse().unwrap());
      let cp = FakeCp::error(|| CpError::ServiceUnavailable(Some(
                "broker unconfigured".into(),
            )));

        let err = connect_and_get_mesh_ip(&mesh, &cp).await.unwrap_err();
        assert!(err.retryable(), "503 enroll must be retryable");
        assert!(
            matches!(err, ConnectError::RetryableCp(CpError::ServiceUnavailable(_))),
            "should wrap the CpError::ServiceUnavailable"
        );
        assert_eq!(cp.enroll_count(), 1);
    }

    #[tokio::test]
    async fn enroll_fatal_error_is_not_retryable() {
        let mesh = FakeMeshClient::new()
            .require_enrollment()
            .with_mesh_ip("100.64.0.40".parse().unwrap());
        let cp = FakeCp::error(|| CpError::Unauthorized(Some("bad token".into())));

        let err = connect_and_get_mesh_ip(&mesh, &cp).await.unwrap_err();
        assert!(!err.retryable(), "401 enroll must not be retryable");
        assert!(
            matches!(err, ConnectError::FatalCp(CpError::Unauthorized(_))),
            "should wrap the CpError::Unauthorized"
        );
    }

    #[tokio::test]
    async fn mesh_connect_other_error_is_retryable() {
        let mesh = FakeMeshClient::new()
            .with_mesh_ip("100.64.0.50".parse().unwrap());
        let cp = FakeCp::ok("sk-should-not-be-used");

        mesh.set_next_connect_error(MeshError::Other("timeout".into()));

        let err = connect_and_get_mesh_ip(&mesh, &cp).await.unwrap_err();
        assert!(err.retryable(), "mesh Other error must be retryable");
        assert!(
            matches!(err, ConnectError::RetryableMesh(MeshError::Other(_))),
            "should wrap the MeshError::Other"
        );
        assert_eq!(cp.enroll_count(), 0, "should not call enroll for non-NeedsEnrollment mesh errors");
    }
}
