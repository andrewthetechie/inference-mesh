//! Agent library for the LLM Router mesh agent.

#[cfg(any(test, debug_assertions))]
pub mod testing;

pub mod auth;
pub mod cli;
pub mod config;
pub mod controller;
pub mod health;
pub mod heartbeat;
pub mod netbird;
pub mod proxy;
pub mod register;
pub mod run;
pub mod shutdown;
pub mod token;

pub const CRATE_NAME: &str = "agent";

pub use auth::{
    load_operator_session, load_validated_operator_session, run_create_agent_token,
    run_operator_auth, run_revoke_agent_token, save_operator_session, AgentAuthClient,
    AgentAuthError, AgentTokenClient, AuthPollResponse, AuthStartResponse, BrowserOpener,
    ConfigLoader, CreatedAgentToken, DefaultConfigLoader, StoredOperatorSession,
    SystemBrowserOpener, StdTokenPresenter, DEFAULT_AUTH_POLL_INTERVAL, OPERATOR_SESSION_FILENAME,
};
pub use cli::{
    run, run_from, AgentError, AuthArgs, AuthSubcommand, Cli, Command, ExitCode, StartArgs,
    TokenCommand, DEFAULT_CONFIG_PATH,
};
pub use config::{
    load_config, validate_config, AgentConfig, ConfigLoadError, ConfigValidationError,
    ControllerConfig, NetbirdConfig, ProviderConfig, ValidatedAgentConfig,
};
pub use controller::{
    default_controller_client, AgentController, AgentControllerError, HttpAgentController,
};
pub use netbird::{
    connect_or_enroll, connect_or_enroll_with_runtime, has_usable_state, netbird_state_dir,
    netbird_state_paths, EmbedNetbirdRuntime, NetbirdAdapterError, NetbirdRuntime,
    NetbirdRuntimeError, NetbirdSession, NetbirdSessionHandle,
};
pub use health::{
    check_provider_health, check_provider_health_with_client, refresh_provider_health,
    HealthCheckedStartupState, HealthHttpClient, HealthHttpResult, ProviderHealthError,
    ProviderHealthResult, ReqwestHealthClient, DEFAULT_HEALTH_TIMEOUT_MS,
};
pub use heartbeat::{
    run_heartbeat_loop, run_heartbeat_loop_with_sleeper, ClientProviderHealthChecker,
    DefaultProviderHealthChecker, HeartbeatLoopError, HeartbeatLoopExit, HeartbeatSleeper,
    ProviderHealthChecker, ShutdownSignal, StdHeartbeatSleeper, DEFAULT_HEARTBEAT_CADENCE_SECS,
};
pub use proxy::{
    start_proxies, PlannedStartupState, ProviderActivationResult, ProxyActivationStatus,
    ProxyStartupError, ProxyStartupState,
};
pub use register::{
    register_activated_providers, RegisteredStartupState, RegistrationError,
};
pub use run::{
    startup_until_health_checks, startup_until_heartbeat, startup_until_heartbeat_with_deps,
    startup_until_proxies, startup_until_provider_plan, startup_until_provider_plan_with_deps,
    startup_until_registration, startup_until_shutdown, startup_until_shutdown_with_deps,
    AgentStartRunner, ProductionAgentStartRunner, StartupError, StartupOrProxyError,
    StartupOrProxyOrHealthError, StartupThroughHeartbeatError, StartupThroughRegistrationError,
    StartupThroughShutdownError,
};
pub use shutdown::{
    graceful_shutdown, graceful_shutdown_with_boundary, CompletedHeartbeatHandle,
    DeregisterBoundary, DeregistrationOutcome, HeartbeatHandle, IdleHeartbeatHandle, ShutdownError,
    ShutdownExit, ShutdownFlag, StdDeregisterBoundary, ThreadHeartbeatHandle,
    DEFAULT_DEREGISTER_TIMEOUT_SECS,
};
pub use token::{
    load_agent_token, run_startup_token_checks, verify_agent_name_binding, AgentControllerClient,
    AgentToken, AgentTokenError, ControllerBindingError, TOKEN_PREFIX,
};
