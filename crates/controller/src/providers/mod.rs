//! Provider desired-state persistence and mesh port allocation.

mod health;
mod ports;
mod registration;
mod repo;
mod service;

pub use health::{
    reconcile_provider_health, ProviderHealthError, ProviderHealthLiteLlm,
    ProviderHealthOutcome, ProviderHealthTransition,
};
pub use ports::{
    PortAllocator, PortAllocatorError, ProviderPlanAllocation, ProviderPlanProviderAllocation,
    ProviderPortPlan, ProviderPortPlanRejection,
};
pub use registration::{
    persist_litellm_model, persist_registration, PerProviderRegistrationError,
    ProviderRegistrationError, ProviderRegistrationService, RegisteredProviderModelRef,
    RegisteredProviderState, RegistrationPlanMismatch,
};
pub use repo::{
    DesiredProviderUpsertOutcome, ProviderLitellmModel, ProviderRepo, ProviderRepoError,
    StoredProvider, StoredProviderStatus,
};
pub use service::{ProviderService, ProviderServiceError};
