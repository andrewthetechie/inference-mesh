//! Graceful shutdown: stop heartbeat loop and best-effort controller deregistration.

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use common::DeregisterAgentRequest;
use tracing::warn;

use crate::controller::{AgentController, AgentControllerError};
use crate::heartbeat::{
    run_heartbeat_loop, HeartbeatLoopError, HeartbeatLoopExit, ProviderHealthChecker,
    ShutdownSignal,
};
use crate::register::RegisteredStartupState;
use crate::token::AgentToken;

/// Default client-side timeout for the single deregister HTTP call.
pub const DEFAULT_DEREGISTER_TIMEOUT_SECS: u64 = 5;

/// Outcome of graceful shutdown cleanup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShutdownExit {
    pub deregistration: DeregistrationOutcome,
}

/// Whether deregistration succeeded, failed best-effort, or was skipped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeregistrationOutcome {
    Succeeded,
    FailedBestEffort {
        error: AgentControllerError,
    },
    SkippedNotRegistered,
}

/// Errors that prevent completing the shutdown sequence itself.
#[derive(Debug)]
pub enum ShutdownError {
    RequestBuild(String),
    Heartbeat(HeartbeatLoopError),
}

impl fmt::Display for ShutdownError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RequestBuild(message) => {
                write!(f, "failed to build deregister request: {message}")
            }
            Self::Heartbeat(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for ShutdownError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::RequestBuild(_) => None,
            Self::Heartbeat(err) => Some(err),
        }
    }
}

impl From<HeartbeatLoopError> for ShutdownError {
    fn from(err: HeartbeatLoopError) -> Self {
        Self::Heartbeat(err)
    }
}

/// Cooperative shutdown signal backed by an atomic flag.
#[derive(Debug, Default)]
pub struct ShutdownFlag {
    requested: AtomicBool,
}

impl ShutdownFlag {
    pub fn request(&self) {
        self.requested.store(true, Ordering::SeqCst);
    }
}

impl ShutdownSignal for ShutdownFlag {
    fn is_shutdown_requested(&self) -> bool {
        self.requested.load(Ordering::SeqCst)
    }
}

/// Handle to a heartbeat loop that may be running on a background thread.
pub trait HeartbeatHandle: Send {
    /// Request cooperative shutdown of the heartbeat loop.
    fn request_shutdown(&self);

    /// Wait for the heartbeat loop to exit after shutdown was requested.
    fn wait_for_exit(&mut self) -> Result<HeartbeatLoopExit, HeartbeatLoopError>;
}

/// Heartbeat loop already stopped before shutdown (sync path).
#[derive(Debug, Default, Clone, Copy)]
pub struct CompletedHeartbeatHandle;

impl HeartbeatHandle for CompletedHeartbeatHandle {
    fn request_shutdown(&self) {}

    fn wait_for_exit(&mut self) -> Result<HeartbeatLoopExit, HeartbeatLoopError> {
        Err(HeartbeatLoopError::RequestBuild(
            "heartbeat already completed".into(),
        ))
    }
}

/// Heartbeat loop already stopped (or never started) with a captured exit.
#[derive(Debug)]
#[derive(Default)]
pub struct IdleHeartbeatHandle {
    exit: Option<HeartbeatLoopExit>,
}

impl IdleHeartbeatHandle {
    pub fn already_stopped(exit: HeartbeatLoopExit) -> Self {
        Self { exit: Some(exit) }
    }
}


impl HeartbeatHandle for IdleHeartbeatHandle {
    fn request_shutdown(&self) {}

    fn wait_for_exit(&mut self) -> Result<HeartbeatLoopExit, HeartbeatLoopError> {
        self.exit
            .take()
            .ok_or_else(|| HeartbeatLoopError::RequestBuild("heartbeat was not running".into()))
    }
}

/// Heartbeat loop running on a background thread.
pub struct ThreadHeartbeatHandle {
    shutdown: Arc<ShutdownFlag>,
    join: Mutex<Option<JoinHandle<Result<HeartbeatLoopExit, HeartbeatLoopError>>>>,
}

impl ThreadHeartbeatHandle {
    pub fn spawn(
        registered_state: RegisteredStartupState,
        controller: Arc<dyn AgentController>,
        health_checker: Arc<dyn ProviderHealthChecker>,
        cadence: Duration,
    ) -> Self {
        let shutdown = Arc::new(ShutdownFlag::default());
        let shutdown_for_thread = Arc::clone(&shutdown);
        let join = thread::spawn(move || {
            run_heartbeat_loop(
                registered_state,
                controller.as_ref(),
                health_checker.as_ref(),
                cadence,
                shutdown_for_thread.as_ref(),
            )
        });

        Self {
            shutdown,
            join: Mutex::new(Some(join)),
        }
    }
}

impl HeartbeatHandle for ThreadHeartbeatHandle {
    fn request_shutdown(&self) {
        self.shutdown.request();
    }

    fn wait_for_exit(&mut self) -> Result<HeartbeatLoopExit, HeartbeatLoopError> {
        let join = self
            .join
            .get_mut()
            .expect("lock")
            .take()
            .ok_or_else(|| HeartbeatLoopError::RequestBuild("heartbeat already joined".into()))?;
        join.join()
            .map_err(|_| HeartbeatLoopError::RequestBuild("heartbeat thread panicked".into()))?
    }
}

/// Injectable boundary for bounded deregister calls (tests use fake clocks).
pub trait DeregisterBoundary: Send + Sync {
    fn deregister_with_timeout(
        &self,
        controller: &dyn AgentController,
        token: &str,
        request: &DeregisterAgentRequest,
        timeout: Duration,
    ) -> Result<(), AgentControllerError>;
}

/// Production deregister boundary using a scoped thread and `recv_timeout`.
#[derive(Debug, Default, Clone, Copy)]
pub struct StdDeregisterBoundary;

impl DeregisterBoundary for StdDeregisterBoundary {
    fn deregister_with_timeout(
        &self,
        controller: &dyn AgentController,
        token: &str,
        request: &DeregisterAgentRequest,
        timeout: Duration,
    ) -> Result<(), AgentControllerError> {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        thread::scope(|scope| {
            scope.spawn(|| {
                let result = controller.deregister(token, request);
                let _ = tx.send(result);
            });
            match rx.recv_timeout(timeout) {
                Ok(result) => result,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    Err(AgentControllerError::TransportError)
                }
            }
        })
    }
}

struct ShutdownCoordinator {
    deregister_attempted: AtomicBool,
}

impl ShutdownCoordinator {
    fn new() -> Self {
        Self {
            deregister_attempted: AtomicBool::new(false),
        }
    }

    fn try_begin_deregister(&self) -> bool {
        !self.deregister_attempted.swap(true, Ordering::SeqCst)
    }
}

/// Stop the heartbeat loop and perform one bounded best-effort deregister attempt.
pub fn graceful_shutdown(
    registration: Option<RegisteredStartupState>,
    controller: &dyn AgentController,
    token: &AgentToken,
    heartbeat_handle: &mut dyn HeartbeatHandle,
    timeout: Duration,
) -> Result<ShutdownExit, ShutdownError> {
    graceful_shutdown_with_boundary(
        registration,
        controller,
        token,
        heartbeat_handle,
        timeout,
        &StdDeregisterBoundary,
    )
}

/// Same as [`graceful_shutdown`] with an injectable deregister boundary (tests).
pub fn graceful_shutdown_with_boundary(
    registration: Option<RegisteredStartupState>,
    controller: &dyn AgentController,
    token: &AgentToken,
    heartbeat_handle: &mut dyn HeartbeatHandle,
    timeout: Duration,
    deregister_boundary: &dyn DeregisterBoundary,
) -> Result<ShutdownExit, ShutdownError> {
    let coordinator = ShutdownCoordinator::new();
    graceful_shutdown_inner(
        registration,
        controller,
        token,
        heartbeat_handle,
        timeout,
        deregister_boundary,
        &coordinator,
    )
}

fn graceful_shutdown_inner(
    registration: Option<RegisteredStartupState>,
    controller: &dyn AgentController,
    token: &AgentToken,
    heartbeat_handle: &mut dyn HeartbeatHandle,
    timeout: Duration,
    deregister_boundary: &dyn DeregisterBoundary,
    coordinator: &ShutdownCoordinator,
) -> Result<ShutdownExit, ShutdownError> {
    heartbeat_handle.request_shutdown();
    match heartbeat_handle.wait_for_exit() {
        Ok(_exit) => {}
        Err(HeartbeatLoopError::RequestBuild(_)) => {}
        Err(err) => return Err(err.into()),
    }

    let Some(registered_state) = registration else {
        return Ok(ShutdownExit {
            deregistration: DeregistrationOutcome::SkippedNotRegistered,
        });
    };

    if !coordinator.try_begin_deregister() {
        return Ok(ShutdownExit {
            deregistration: DeregistrationOutcome::SkippedNotRegistered,
        });
    }

    let agent_name = registered_state
        .health
        .proxy
        .planned
        .config
        .inner()
        .agent_name
        .clone();
    let request = DeregisterAgentRequest::try_new(agent_name)
        .map_err(|err| ShutdownError::RequestBuild(err.to_string()))?;
    let token_str = token.expose_plaintext();

    match deregister_boundary.deregister_with_timeout(controller, token_str, &request, timeout) {
        Ok(()) => Ok(ShutdownExit {
            deregistration: DeregistrationOutcome::Succeeded,
        }),
        Err(err) => {
            log_deregister_failure(&err);
            Ok(ShutdownExit {
                deregistration: DeregistrationOutcome::FailedBestEffort { error: err },
            })
        }
    }
}

fn log_deregister_failure(err: &AgentControllerError) {
    if is_protocol_shutdown_error(err) {
        warn!(error = %err, "graceful shutdown deregister failed (protocol/auth/state error)");
    } else {
        warn!(error = %err, "graceful shutdown deregister failed (best-effort)");
    }
}

fn is_protocol_shutdown_error(err: &AgentControllerError) -> bool {
    matches!(
        err,
        AgentControllerError::InvalidRequest { status: 400, .. }
            | AgentControllerError::InvalidAgentToken { .. }
            | AgentControllerError::AgentNameMismatch { .. }
    )
}

#[cfg(test)]
mod tests;
