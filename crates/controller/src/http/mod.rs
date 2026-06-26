//! Public HTTPS HTTP handlers for the controller.

mod agents;
mod auth;
mod authn;
mod deregister;
mod enroll;
mod heartbeat;
mod provider_plan;
mod providers;
mod register;
mod tokens;

pub use agents::{agents_router, AgentsAppState};
pub use auth::{auth_router, AppState};
pub use deregister::{deregister_router, DeregisterAppState};
pub use enroll::{enroll_router, EnrollAppState, SetupKeyBroker};
pub use heartbeat::{heartbeat_router, HeartbeatAppState};
pub use provider_plan::{provider_plan_router, ProviderPlanAppState};
pub use providers::{providers_router, ProvidersAppState};
pub use register::{register_router, LiteLlmModelRegistrar, LiteLlmRegistrationBoundary, RegisterAppState};
pub use tokens::{tokens_router, TokensAppState};
