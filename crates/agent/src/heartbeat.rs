//! Recurring heartbeat loop after successful provider registration.

use std::fmt;
use std::time::Duration;

use common::{HeartbeatRequest, ProviderHeartbeat, ProviderPlanResponse};
use tracing::warn;

use crate::controller::{AgentController, AgentControllerError};
use crate::health::{
    refresh_provider_health, HealthHttpClient, ProviderHealthError, ProviderHealthResult,
    ReqwestHealthClient,
};
use crate::proxy::ProxyStartupState;
use crate::register::RegisteredStartupState;

/// Default heartbeat cadence when the runtime does not override it.
pub const DEFAULT_HEARTBEAT_CADENCE_SECS: u64 = 60;

/// Heartbeat cadence from a controller provider plan (falls back to the default).
pub fn heartbeat_cadence_from_plan(plan: &ProviderPlanResponse) -> Duration {
    let secs = plan.heartbeat_interval_secs.max(1);
    Duration::from_secs(secs)
}

/// Normal exit from the heartbeat loop (shutdown requested).
#[derive(Debug)]
pub struct HeartbeatLoopExit {
    pub registered_state: RegisteredStartupState,
}

/// Errors that stop the heartbeat loop.
#[derive(Debug)]
pub enum HeartbeatLoopError {
    RequestBuild(String),
    Health(ProviderHealthError),
    Controller(AgentControllerError),
}

impl fmt::Display for HeartbeatLoopError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RequestBuild(message) => {
                write!(f, "failed to build heartbeat request: {message}")
            }
            Self::Health(err) => write!(f, "{err}"),
            Self::Controller(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for HeartbeatLoopError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::RequestBuild(_) => None,
            Self::Health(err) => Some(err),
            Self::Controller(err) => Some(err),
        }
    }
}

/// Injectable boundary for recurring provider health refresh.
pub trait ProviderHealthChecker: Send + Sync {
    fn refresh(
        &self,
        proxy_state: &ProxyStartupState,
    ) -> Result<Vec<ProviderHealthResult>, ProviderHealthError>;
}

/// Production health checker using the default reqwest HTTP client.
#[derive(Debug, Default, Clone, Copy)]
pub struct DefaultProviderHealthChecker;

impl ProviderHealthChecker for DefaultProviderHealthChecker {
    fn refresh(
        &self,
        proxy_state: &ProxyStartupState,
    ) -> Result<Vec<ProviderHealthResult>, ProviderHealthError> {
        refresh_provider_health(proxy_state, &ReqwestHealthClient)
    }
}

/// Health checker backed by an injectable HTTP client (tests).
pub struct ClientProviderHealthChecker<'a> {
    client: &'a dyn HealthHttpClient,
}

impl<'a> ClientProviderHealthChecker<'a> {
    pub fn new(client: &'a dyn HealthHttpClient) -> Self {
        Self { client }
    }
}

impl ProviderHealthChecker for ClientProviderHealthChecker<'_> {
    fn refresh(
        &self,
        proxy_state: &ProxyStartupState,
    ) -> Result<Vec<ProviderHealthResult>, ProviderHealthError> {
        refresh_provider_health(proxy_state, self.client)
    }
}

/// Cooperative shutdown signal for the heartbeat loop.
pub trait ShutdownSignal: Send + Sync {
    fn is_shutdown_requested(&self) -> bool;
}

/// Injectable sleep boundary for heartbeat cadence (tests).
pub trait HeartbeatSleeper: Send + Sync {
    /// Sleep for `duration` or until shutdown is requested.
    ///
    /// Returns `true` when shutdown interrupted the sleep.
    fn sleep(&self, duration: Duration, shutdown: &dyn ShutdownSignal) -> bool;
}

/// Production sleeper using chunked `thread::sleep` so shutdown can interrupt promptly.
#[derive(Debug, Default, Clone, Copy)]
pub struct StdHeartbeatSleeper;

impl HeartbeatSleeper for StdHeartbeatSleeper {
    fn sleep(&self, duration: Duration, shutdown: &dyn ShutdownSignal) -> bool {
        const SLICE: Duration = Duration::from_millis(50);

        let mut remaining = duration;
        while remaining > Duration::ZERO {
            if shutdown.is_shutdown_requested() {
                return true;
            }
            let step = remaining.min(SLICE);
            std::thread::sleep(step);
            remaining = remaining.saturating_sub(step);
        }

        shutdown.is_shutdown_requested()
    }
}

/// Run the heartbeat loop until shutdown or a fatal controller error.
pub fn run_heartbeat_loop(
    registered_state: RegisteredStartupState,
    controller: &dyn AgentController,
    health_checker: &dyn ProviderHealthChecker,
    cadence: Duration,
    shutdown_signal: &dyn ShutdownSignal,
) -> Result<HeartbeatLoopExit, HeartbeatLoopError> {
    run_heartbeat_loop_with_sleeper(
        registered_state,
        controller,
        health_checker,
        cadence,
        shutdown_signal,
        &StdHeartbeatSleeper,
    )
}

/// Same as [`run_heartbeat_loop`] with an injectable sleeper (tests).
pub fn run_heartbeat_loop_with_sleeper(
    mut registered_state: RegisteredStartupState,
    controller: &dyn AgentController,
    health_checker: &dyn ProviderHealthChecker,
    cadence: Duration,
    shutdown_signal: &dyn ShutdownSignal,
    sleeper: &dyn HeartbeatSleeper,
) -> Result<HeartbeatLoopExit, HeartbeatLoopError> {
    let token = registered_state
        .health
        .proxy
        .planned
        .token
        .expose_plaintext()
        .to_owned();
    let agent_name = registered_state
        .health
        .proxy
        .planned
        .config
        .inner()
        .agent_name
        .clone();

    loop {
        if sleeper.sleep(cadence, shutdown_signal) {
            return Ok(HeartbeatLoopExit { registered_state });
        }

        if shutdown_signal.is_shutdown_requested() {
            return Ok(HeartbeatLoopExit { registered_state });
        }

        let health_results = health_checker
            .refresh(&registered_state.health.proxy)
            .map_err(HeartbeatLoopError::Health)?;
        registered_state.health.health_results = health_results;

        let request = build_heartbeat_request(&agent_name, &registered_state.health.health_results)
            .map_err(|err| HeartbeatLoopError::RequestBuild(err.to_string()))?;

        match controller.heartbeat(&token, &request) {
            Ok(()) => {}
            Err(err) if is_retriable_heartbeat_error(&err) => {
                warn!(error = %err, "heartbeat failed; will retry next tick");
            }
            Err(err) => return Err(HeartbeatLoopError::Controller(err)),
        }
    }
}

fn build_heartbeat_request(
    agent_name: &str,
    health_results: &[ProviderHealthResult],
) -> Result<HeartbeatRequest, common::NamingError> {
    let providers = health_results
        .iter()
        .map(|result| {
            ProviderHeartbeat::try_new(result.provider_name.clone(), result.health.clone())
        })
        .collect::<Result<Vec<_>, _>>()?;

    HeartbeatRequest::try_new(agent_name.to_owned(), providers)
}

fn is_retriable_heartbeat_error(err: &AgentControllerError) -> bool {
    matches!(
        err,
        AgentControllerError::TransportError | AgentControllerError::ServerError { .. }
    )
}


#[cfg(test)]
mod tests;
