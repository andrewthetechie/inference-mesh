//! Shared contracts for the llm-router workspace.

pub mod api;
pub mod logging;
pub mod naming;
pub mod provider;
pub mod redact;

pub use logging::init_structured_logging;

pub use api::{
    DeregisterAgentRequest, EnrollRequest, EnrollResponse, HeartbeatRequest, ProviderHeartbeat,
    ProviderPlanAssignment, ProviderPlanRejection, ProviderPlanRequest, ProviderPlanResponse,
    ProviderStatusResponse, RegisterProvidersRequest,
};
pub use naming::{
    published_model_name, validate_model_name, validate_slug, validate_unique_models, NamingError,
};
pub use provider::{
    ActivatedProvider, ProviderActivationStatus, ProviderDesiredConfig, ProviderHealth,
};
