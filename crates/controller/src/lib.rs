//! Controller library.

pub mod agents;
pub mod auth;
pub mod config;
pub mod http;
pub mod litellm;
pub mod monitor;
pub mod netbird;
pub mod providers;
pub mod reconciler;
pub mod runtime;
pub mod state;
pub mod tokens;

#[cfg(any(test, debug_assertions))]
pub mod testutil;

pub use agents::{
    AgentLitellmModel, AgentOwnership, AgentRepo, AgentRepoError, AgentReservation, AgentService,
    AgentServiceError, AGENT_NAME_CONFLICT_MESSAGE,
};
pub use auth::{
    build_authorization_url, AuthSession, AuthStore, AuthStoreError, AuthentikCodeExchanger,
    AuthentikIdTokenVerifier, Clock, CodeExchanger, FixedClock, IdTokenClaims, IdTokenVerifier,
    Operator, OidcError, PollStatus, StoredSessionStatus, SystemClock, SystemTokenGenerator,
    TokenGenerator, TokenResponse, AUTH_SESSION_TTL_SECS,
};
pub use config::{Config, ConfigError};
pub use monitor::{
    record_agent_heartbeat, spawn_periodic_offline_monitor, OfflineMonitor, OfflineMonitorError,
    OfflineScanOutcome,
};
pub use http::{
    agents_router, auth_router, deregister_router, enroll_router, heartbeat_router,
    provider_plan_router, providers_router, register_router, tokens_router, AgentsAppState,
    AppState, DeregisterAppState, EnrollAppState, HeartbeatAppState, LiteLlmModelRegistrar,
    LiteLlmRegistrationBoundary, ProviderPlanAppState, ProvidersAppState, RegisterAppState,
    SetupKeyBroker, TokensAppState,
};
pub use litellm::{
    build_model_payloads, remove_litellm_models_for_agent, remove_litellm_models_for_provider,
    AvailabilityError, AgentModelRemovalScope, CreatedLiteLlmModel, LiteLlmClient,
    LiteLlmClientError, LiteLlmDeleteTarget, LiteLlmDeleter, LiteLlmHealthStatus,
    LiteLlmHttpClient, LiteLlmModelParams, LiteLlmModelPayload, LiteLlmModelPayloadError,
    LiteLlmModelAvailabilityRemover, ModelAvailabilityBoundary, ModelPayloadProvider,
    ModelRemovalError, ModelRemovalOutcome, NoopModelAvailabilityRemover, ProviderRollbackContext,
    ReqwestLiteLlmHttpClient,
    RollbackDeleteFailure, RollbackError, RollbackOutcome, RollbackTrigger,
    SqlitePendingRemovalRecorder, rollback_provider_registration,
};
pub use netbird::{
    CreatedSetupKey, HttpClient, HttpClientError, HttpResponse, NetbirdBroker, NetbirdBrokerError,
    ReqwestHttpClient,
};
pub use providers::{
    persist_litellm_model, persist_registration, PerProviderRegistrationError,
    ProviderLitellmModel, ProviderRegistrationError, ProviderRegistrationService, ProviderRepo,
    ProviderRepoError, ProviderService, ProviderServiceError, RegisteredProviderModelRef,
    RegisteredProviderState, RegistrationPlanMismatch, StoredProvider, StoredProviderStatus,
};
pub use reconciler::{
    is_registration_allowed, registration_degraded_message, run_reconciliation,
    spawn_periodic_reconciliation, ReconciliationError, ReconciliationOutcome, ReconcilerLiteLlm,
};
pub use runtime::{
    bind_controller_listeners, bind_ephemeral_loopback_listeners, build_controller_http_runtime,
    serve_bound_controller_listeners, serve_controller_http, BoundControllerListeners,
    ControllerHttpRuntime, ControllerRuntimeError, ServeControllerError,
};
pub use state::{open_and_migrate, StateError};
pub use tokens::{
    CreatedAgentToken, RevokedAgentToken, TokenService, TokenServiceError, TokenVerifyError,
    VerifiedAgentToken, ACTIVE_TOKEN_EXISTS_MESSAGE, MIN_RANDOM_BYTES, TOKEN_PREFIX,
};

pub const CRATE_NAME: &str = "controller";
