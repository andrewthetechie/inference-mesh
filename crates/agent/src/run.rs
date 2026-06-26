//! Agent startup orchestration through provider plan retrieval.

use std::collections::HashSet;
use std::fmt;
use std::path::Path;
use std::time::Duration;

use common::{
    ProviderDesiredConfig, ProviderPlanRejection, ProviderPlanRequest, ProviderPlanResponse,
};

use crate::config::{
    load_config, validate_config, ConfigLoadError, ConfigValidationError, ProviderConfig,
    ValidatedAgentConfig,
};
use crate::controller::{default_controller_client, AgentController, AgentControllerError};
use crate::netbird::{
    connect_or_enroll, connect_or_enroll_with_runtime, NetbirdAdapterError, NetbirdRuntime,
    NetbirdSession,
};
use crate::health::{
    check_provider_health, HealthCheckedStartupState, ProviderHealthError,
};
use crate::heartbeat::{
    heartbeat_cadence_from_plan, run_heartbeat_loop, DefaultProviderHealthChecker,
    HeartbeatLoopError, HeartbeatLoopExit, ShutdownSignal,
};
use crate::proxy::{start_proxies, ProxyStartupError, ProxyStartupState};
use crate::register::{
    register_activated_providers, RegisteredStartupState, RegistrationError,
};
use crate::shutdown::{
    graceful_shutdown, CompletedHeartbeatHandle, ShutdownError, ShutdownExit, ShutdownFlag,
    DEFAULT_DEREGISTER_TIMEOUT_SECS,
};
use crate::token::{
    run_startup_token_checks, AgentControllerClient, AgentToken, AgentTokenError,
};

use std::sync::Arc;

/// Injectable entrypoint for `agent start` runtime handoff (production or test doubles).
pub trait AgentStartRunner {
    fn start(
        &self,
        config_path: &Path,
    ) -> Result<ShutdownExit, StartupThroughShutdownError>;
}

/// Production `agent start` runner: cooperative shutdown via [`ShutdownFlag`] and
/// [`startup_until_shutdown`].
#[derive(Debug, Default, Clone, Copy)]
pub struct ProductionAgentStartRunner;

impl AgentStartRunner for ProductionAgentStartRunner {
    fn start(
        &self,
        config_path: &Path,
    ) -> Result<ShutdownExit, StartupThroughShutdownError> {
        let shutdown_flag = Arc::new(ShutdownFlag::default());
        install_shutdown_handler(Arc::clone(&shutdown_flag));
        startup_until_shutdown(config_path, shutdown_flag.as_ref())
    }
}

/// Wire SIGINT (and on Unix, SIGTERM via the `ctrlc` crate) to request cooperative shutdown.
fn install_shutdown_handler(shutdown_flag: Arc<ShutdownFlag>) {
    // `ctrlc::set_handler` registers a process-wide handler; failure is unrecoverable for `agent start`.
    ctrlc::set_handler(move || {
        shutdown_flag.request();
    })
    .expect("failed to install shutdown signal handler");
}

#[cfg(feature = "embed-netbird")]
use crate::netbird::EmbedNetbirdRuntime;

/// Successful startup state after config, token, mesh join, and provider plan.
pub use crate::proxy::PlannedStartupState;

/// Errors during agent startup before reverse proxies or registration.
#[derive(Debug)]
pub enum StartupError {
    ConfigLoad(ConfigLoadError),
    ConfigValidation(ConfigValidationError),
    Token(AgentTokenError),
    Netbird(NetbirdAdapterError),
    Controller(AgentControllerError),
    PlanRequestBuild(String),
    PlanRejected {
        rejections: Vec<ProviderPlanRejection>,
    },
}

impl fmt::Display for StartupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ConfigLoad(err) => write!(f, "{err}"),
            Self::ConfigValidation(err) => write!(f, "{err}"),
            Self::Token(err) => write!(f, "{err}"),
            Self::Netbird(err) => write!(f, "{err}"),
            Self::Controller(err) => write!(f, "{err}"),
            Self::PlanRequestBuild(message) => {
                write!(f, "failed to build provider plan request: {message}")
            }
            Self::PlanRejected { rejections } => {
                write!(f, "provider plan rejected all configured providers:")?;
                for rejection in rejections {
                    write!(
                        f,
                        " {}: {}",
                        rejection.provider_name, rejection.error
                    )?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for StartupError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::ConfigLoad(err) => Some(err),
            Self::ConfigValidation(err) => Some(err),
            Self::Token(err) => Some(err),
            Self::Netbird(err) => Some(err),
            Self::Controller(err) => Some(err),
            Self::PlanRequestBuild(_) | Self::PlanRejected { .. } => None,
        }
    }
}

/// Run startup through provider plan retrieval using production dependencies.
pub fn startup_until_provider_plan(
    config_path: &Path,
) -> Result<PlannedStartupState, StartupError> {
    let config = load_config(config_path).map_err(StartupError::ConfigLoad)?;
    let validated = validate_config(config).map_err(StartupError::ConfigValidation)?;
    let controller = default_controller_client(&validated.inner().controller);

    execute_startup_from_validated(
        validated,
        &controller,
        &controller,
        |cfg, ctrl, token| {
            #[cfg(feature = "embed-netbird")]
            {
                connect_or_enroll_with_runtime(cfg, ctrl, token, &EmbedNetbirdRuntime)
            }
            #[cfg(not(feature = "embed-netbird"))]
            {
                connect_or_enroll(cfg, ctrl, token)
            }
        },
    )
}

/// Run startup through reverse proxy activation using production dependencies.
pub fn startup_until_proxies(config_path: &Path) -> Result<ProxyStartupState, StartupOrProxyError> {
    let planned = startup_until_provider_plan(config_path)?;
    start_proxies(planned).map_err(StartupOrProxyError::Proxy)
}

/// Run startup through provider registration using production dependencies.
pub fn startup_until_registration(
    config_path: &Path,
) -> Result<RegisteredStartupState, StartupThroughRegistrationError> {
    let health_state = startup_until_health_checks(config_path)?;
    let controller = default_controller_client(&health_state.proxy.planned.config.inner().controller);
    let token = health_state.proxy.planned.token.clone();
    register_activated_providers(health_state, &controller, &token)
        .map_err(StartupThroughRegistrationError::Registration)
}

/// Run startup through registration and the heartbeat loop using production dependencies.
pub fn startup_until_heartbeat(
    config_path: &Path,
    shutdown_signal: &dyn ShutdownSignal,
) -> Result<HeartbeatLoopExit, StartupThroughHeartbeatError> {
    let registered = startup_until_registration(config_path)?;
    let controller =
        default_controller_client(&registered.health.proxy.planned.config.inner().controller);
    let health_checker = DefaultProviderHealthChecker;
    let cadence = heartbeat_cadence_from_plan(&registered.health.proxy.planned.provider_plan);
    run_heartbeat_loop(
        registered,
        &controller,
        &health_checker,
        cadence,
        shutdown_signal,
    )
    .map_err(StartupThroughHeartbeatError::Heartbeat)
}

/// Run startup through registration and heartbeat with injectable dependencies (tests).
pub fn startup_until_heartbeat_with_deps(
    registered_state: RegisteredStartupState,
    controller: &dyn AgentController,
    health_checker: &dyn crate::heartbeat::ProviderHealthChecker,
    cadence: Duration,
    shutdown_signal: &dyn ShutdownSignal,
) -> Result<HeartbeatLoopExit, HeartbeatLoopError> {
    run_heartbeat_loop(
        registered_state,
        controller,
        health_checker,
        cadence,
        shutdown_signal,
    )
}

/// Run startup through registration, heartbeat, and graceful shutdown using production dependencies.
pub fn startup_until_shutdown(
    config_path: &Path,
    shutdown_signal: &dyn ShutdownSignal,
) -> Result<ShutdownExit, StartupThroughShutdownError> {
    let registered = startup_until_registration(config_path)?;
    startup_until_shutdown_from_registered(registered, shutdown_signal)
}

/// Run graceful shutdown after registration and heartbeat with injectable dependencies (tests).
pub fn startup_until_shutdown_with_deps(
    registered_state: RegisteredStartupState,
    controller: &dyn AgentController,
    health_checker: &dyn crate::heartbeat::ProviderHealthChecker,
    cadence: Duration,
    shutdown_signal: &dyn ShutdownSignal,
) -> Result<ShutdownExit, StartupThroughShutdownError> {
    let token = registered_state.health.proxy.planned.token.clone();
    let heartbeat_exit = run_heartbeat_loop(
        registered_state,
        controller,
        health_checker,
        cadence,
        shutdown_signal,
    )
    .map_err(StartupThroughShutdownError::Heartbeat)?;

    let registered_for_deregister = heartbeat_exit.registered_state;
    let mut heartbeat_handle = CompletedHeartbeatHandle;
    graceful_shutdown(
        Some(registered_for_deregister),
        controller,
        &token,
        &mut heartbeat_handle,
        Duration::from_secs(DEFAULT_DEREGISTER_TIMEOUT_SECS),
    )
    .map_err(StartupThroughShutdownError::Shutdown)
}

fn startup_until_shutdown_from_registered(
    registered: RegisteredStartupState,
    shutdown_signal: &dyn ShutdownSignal,
) -> Result<ShutdownExit, StartupThroughShutdownError> {
    let controller =
        default_controller_client(&registered.health.proxy.planned.config.inner().controller);
    let health_checker = DefaultProviderHealthChecker;
    let cadence = heartbeat_cadence_from_plan(&registered.health.proxy.planned.provider_plan);
    startup_until_shutdown_with_deps(
        registered,
        &controller,
        &health_checker,
        cadence,
        shutdown_signal,
    )
}

/// Run startup through provider health checks using production dependencies.
pub fn startup_until_health_checks(
    config_path: &Path,
) -> Result<HealthCheckedStartupState, StartupOrProxyOrHealthError> {
    let proxy_state = startup_until_proxies(config_path)?;
    check_provider_health(proxy_state).map_err(StartupOrProxyOrHealthError::Health)
}

/// Errors from startup or reverse proxy activation.
#[derive(Debug)]
pub enum StartupOrProxyError {
    Startup(StartupError),
    Proxy(ProxyStartupError),
}

impl fmt::Display for StartupOrProxyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Startup(err) => write!(f, "{err}"),
            Self::Proxy(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for StartupOrProxyError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Startup(err) => Some(err),
            Self::Proxy(err) => Some(err),
        }
    }
}

impl From<StartupError> for StartupOrProxyError {
    fn from(err: StartupError) -> Self {
        Self::Startup(err)
    }
}

/// Errors from startup, reverse proxy activation, or health checks.
#[derive(Debug)]
pub enum StartupOrProxyOrHealthError {
    Startup(StartupError),
    Proxy(ProxyStartupError),
    Health(ProviderHealthError),
}

impl fmt::Display for StartupOrProxyOrHealthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Startup(err) => write!(f, "{err}"),
            Self::Proxy(err) => write!(f, "{err}"),
            Self::Health(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for StartupOrProxyOrHealthError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Startup(err) => Some(err),
            Self::Proxy(err) => Some(err),
            Self::Health(err) => Some(err),
        }
    }
}

impl From<StartupError> for StartupOrProxyOrHealthError {
    fn from(err: StartupError) -> Self {
        Self::Startup(err)
    }
}

impl From<StartupOrProxyError> for StartupOrProxyOrHealthError {
    fn from(err: StartupOrProxyError) -> Self {
        match err {
            StartupOrProxyError::Startup(startup) => Self::Startup(startup),
            StartupOrProxyError::Proxy(proxy) => Self::Proxy(proxy),
        }
    }
}

/// Errors from startup through provider registration.
#[derive(Debug)]
pub enum StartupThroughRegistrationError {
    Startup(StartupError),
    Proxy(ProxyStartupError),
    Health(ProviderHealthError),
    Registration(RegistrationError),
}

impl fmt::Display for StartupThroughRegistrationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Startup(err) => write!(f, "{err}"),
            Self::Proxy(err) => write!(f, "{err}"),
            Self::Health(err) => write!(f, "{err}"),
            Self::Registration(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for StartupThroughRegistrationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Startup(err) => Some(err),
            Self::Proxy(err) => Some(err),
            Self::Health(err) => Some(err),
            Self::Registration(err) => Some(err),
        }
    }
}

impl From<StartupError> for StartupThroughRegistrationError {
    fn from(err: StartupError) -> Self {
        Self::Startup(err)
    }
}

impl From<StartupOrProxyError> for StartupThroughRegistrationError {
    fn from(err: StartupOrProxyError) -> Self {
        match err {
            StartupOrProxyError::Startup(startup) => Self::Startup(startup),
            StartupOrProxyError::Proxy(proxy) => Self::Proxy(proxy),
        }
    }
}

impl From<StartupOrProxyOrHealthError> for StartupThroughRegistrationError {
    fn from(err: StartupOrProxyOrHealthError) -> Self {
        match err {
            StartupOrProxyOrHealthError::Startup(startup) => Self::Startup(startup),
            StartupOrProxyOrHealthError::Proxy(proxy) => Self::Proxy(proxy),
            StartupOrProxyOrHealthError::Health(health) => Self::Health(health),
        }
    }
}

/// Errors from startup through the heartbeat loop.
#[derive(Debug)]
pub enum StartupThroughHeartbeatError {
    Startup(StartupError),
    Proxy(ProxyStartupError),
    Health(ProviderHealthError),
    Registration(RegistrationError),
    Heartbeat(HeartbeatLoopError),
}

impl fmt::Display for StartupThroughHeartbeatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Startup(err) => write!(f, "{err}"),
            Self::Proxy(err) => write!(f, "{err}"),
            Self::Health(err) => write!(f, "{err}"),
            Self::Registration(err) => write!(f, "{err}"),
            Self::Heartbeat(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for StartupThroughHeartbeatError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Startup(err) => Some(err),
            Self::Proxy(err) => Some(err),
            Self::Health(err) => Some(err),
            Self::Registration(err) => Some(err),
            Self::Heartbeat(err) => Some(err),
        }
    }
}

impl From<StartupError> for StartupThroughHeartbeatError {
    fn from(err: StartupError) -> Self {
        Self::Startup(err)
    }
}

impl From<StartupOrProxyError> for StartupThroughHeartbeatError {
    fn from(err: StartupOrProxyError) -> Self {
        match err {
            StartupOrProxyError::Startup(startup) => Self::Startup(startup),
            StartupOrProxyError::Proxy(proxy) => Self::Proxy(proxy),
        }
    }
}

impl From<StartupOrProxyOrHealthError> for StartupThroughHeartbeatError {
    fn from(err: StartupOrProxyOrHealthError) -> Self {
        match err {
            StartupOrProxyOrHealthError::Startup(startup) => Self::Startup(startup),
            StartupOrProxyOrHealthError::Proxy(proxy) => Self::Proxy(proxy),
            StartupOrProxyOrHealthError::Health(health) => Self::Health(health),
        }
    }
}

impl From<StartupThroughRegistrationError> for StartupThroughHeartbeatError {
    fn from(err: StartupThroughRegistrationError) -> Self {
        match err {
            StartupThroughRegistrationError::Startup(startup) => Self::Startup(startup),
            StartupThroughRegistrationError::Proxy(proxy) => Self::Proxy(proxy),
            StartupThroughRegistrationError::Health(health) => Self::Health(health),
            StartupThroughRegistrationError::Registration(registration) => {
                Self::Registration(registration)
            }
        }
    }
}

/// Errors from startup through graceful shutdown.
#[derive(Debug)]
pub enum StartupThroughShutdownError {
    Startup(StartupError),
    Proxy(ProxyStartupError),
    Health(ProviderHealthError),
    Registration(RegistrationError),
    Heartbeat(HeartbeatLoopError),
    Shutdown(ShutdownError),
}

impl fmt::Display for StartupThroughShutdownError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Startup(err) => write!(f, "{err}"),
            Self::Proxy(err) => write!(f, "{err}"),
            Self::Health(err) => write!(f, "{err}"),
            Self::Registration(err) => write!(f, "{err}"),
            Self::Heartbeat(err) => write!(f, "{err}"),
            Self::Shutdown(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for StartupThroughShutdownError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Startup(err) => Some(err),
            Self::Proxy(err) => Some(err),
            Self::Health(err) => Some(err),
            Self::Registration(err) => Some(err),
            Self::Heartbeat(err) => Some(err),
            Self::Shutdown(err) => Some(err),
        }
    }
}

impl From<StartupError> for StartupThroughShutdownError {
    fn from(err: StartupError) -> Self {
        Self::Startup(err)
    }
}

impl From<StartupOrProxyError> for StartupThroughShutdownError {
    fn from(err: StartupOrProxyError) -> Self {
        match err {
            StartupOrProxyError::Startup(startup) => Self::Startup(startup),
            StartupOrProxyError::Proxy(proxy) => Self::Proxy(proxy),
        }
    }
}

impl From<StartupOrProxyOrHealthError> for StartupThroughShutdownError {
    fn from(err: StartupOrProxyOrHealthError) -> Self {
        match err {
            StartupOrProxyOrHealthError::Startup(startup) => Self::Startup(startup),
            StartupOrProxyOrHealthError::Proxy(proxy) => Self::Proxy(proxy),
            StartupOrProxyOrHealthError::Health(health) => Self::Health(health),
        }
    }
}

impl From<StartupThroughRegistrationError> for StartupThroughShutdownError {
    fn from(err: StartupThroughRegistrationError) -> Self {
        match err {
            StartupThroughRegistrationError::Startup(startup) => Self::Startup(startup),
            StartupThroughRegistrationError::Proxy(proxy) => Self::Proxy(proxy),
            StartupThroughRegistrationError::Health(health) => Self::Health(health),
            StartupThroughRegistrationError::Registration(registration) => {
                Self::Registration(registration)
            }
        }
    }
}

impl From<StartupThroughHeartbeatError> for StartupThroughShutdownError {
    fn from(err: StartupThroughHeartbeatError) -> Self {
        match err {
            StartupThroughHeartbeatError::Startup(startup) => Self::Startup(startup),
            StartupThroughHeartbeatError::Proxy(proxy) => Self::Proxy(proxy),
            StartupThroughHeartbeatError::Health(health) => Self::Health(health),
            StartupThroughHeartbeatError::Registration(registration) => {
                Self::Registration(registration)
            }
            StartupThroughHeartbeatError::Heartbeat(heartbeat) => Self::Heartbeat(heartbeat),
        }
    }
}

/// Same as [`startup_until_provider_plan`] with injectable controller and NetBird runtime (tests).
pub fn startup_until_provider_plan_with_deps(
    config_path: &Path,
    controller: &dyn AgentController,
    controller_verifier: &dyn AgentControllerClient,
    netbird_runtime: &dyn NetbirdRuntime,
) -> Result<PlannedStartupState, StartupError> {
    execute_startup(config_path, controller, controller_verifier, |cfg, ctrl, token| {
        connect_or_enroll_with_runtime(cfg, ctrl, token, netbird_runtime)
    })
}

fn execute_startup(
    config_path: &Path,
    controller: &dyn AgentController,
    controller_verifier: &dyn AgentControllerClient,
    connect_netbird: impl FnOnce(
        &ValidatedAgentConfig,
        &dyn AgentController,
        &AgentToken,
    ) -> Result<NetbirdSession, NetbirdAdapterError>,
) -> Result<PlannedStartupState, StartupError> {
    let config = load_config(config_path).map_err(StartupError::ConfigLoad)?;
    let validated = validate_config(config).map_err(StartupError::ConfigValidation)?;
    execute_startup_from_validated(validated, controller, controller_verifier, connect_netbird)
}

fn execute_startup_from_validated(
    validated: ValidatedAgentConfig,
    controller: &dyn AgentController,
    controller_verifier: &dyn AgentControllerClient,
    connect_netbird: impl FnOnce(
        &ValidatedAgentConfig,
        &dyn AgentController,
        &AgentToken,
    ) -> Result<NetbirdSession, NetbirdAdapterError>,
) -> Result<PlannedStartupState, StartupError> {
    let token =
        run_startup_token_checks(&validated, controller_verifier).map_err(StartupError::Token)?;
    let netbird_session =
        connect_netbird(&validated, controller, &token).map_err(StartupError::Netbird)?;

    let plan_request = build_provider_plan_request(&validated)?;
    let provider_plan = controller
        .request_provider_plan(token.expose_plaintext(), &plan_request)
        .map_err(StartupError::Controller)?;
    let provider_plan = validate_plan_response(&plan_request, provider_plan)?;

    Ok(PlannedStartupState {
        config: validated,
        token,
        netbird_session,
        provider_plan,
    })
}

fn build_provider_plan_request(
    config: &ValidatedAgentConfig,
) -> Result<ProviderPlanRequest, StartupError> {
    let inner = config.inner();
    let providers = inner
        .providers
        .iter()
        .map(provider_config_to_desired)
        .collect::<Result<Vec<_>, _>>()?;

    ProviderPlanRequest::try_new(inner.agent_name.clone(), providers)
        .map_err(|err| StartupError::PlanRequestBuild(err.to_string()))
}

fn provider_config_to_desired(
    provider: &ProviderConfig,
) -> Result<ProviderDesiredConfig, StartupError> {
    ProviderDesiredConfig::try_new(
        provider.name.clone(),
        provider.base_url.clone(),
        provider.litellm_adapter.clone(),
        provider.models.clone(),
        provider.health_url.clone(),
        provider.api_key.clone(),
        provider.mesh_port,
    )
    .map_err(|err| StartupError::PlanRequestBuild(err.to_string()))
}

fn validate_plan_response(
    request: &ProviderPlanRequest,
    response: ProviderPlanResponse,
) -> Result<ProviderPlanResponse, StartupError> {
    if is_plan_fully_rejected(request, &response) {
        return Err(StartupError::PlanRejected {
            rejections: response.rejections,
        });
    }
    if response.heartbeat_interval_secs == 0 {
        return Err(StartupError::PlanRequestBuild(
            "controller returned invalid heartbeat_interval_secs".into(),
        ));
    }
    Ok(response)
}

fn is_plan_fully_rejected(
    request: &ProviderPlanRequest,
    response: &ProviderPlanResponse,
) -> bool {
    if !response.assignments.is_empty() || request.providers.is_empty() {
        return false;
    }

    let rejected: HashSet<&str> = response
        .rejections
        .iter()
        .map(|r| r.provider_name.as_str())
        .collect();

    request
        .providers
        .iter()
        .all(|provider| rejected.contains(provider.provider_name.as_str()))
}


#[cfg(test)]
mod tests;
