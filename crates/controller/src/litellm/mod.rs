//! LiteLLM integration boundaries.

mod availability;
mod client;
mod deleter;
mod model;
mod removal;
mod rollback;

pub use availability::{
    AvailabilityError, LiteLlmModelAvailabilityRemover, ModelAvailabilityBoundary,
    NoopModelAvailabilityRemover, SqlitePendingRemovalRecorder,
};
pub use client::{
    CreatedLiteLlmModel, LiteLlmClient, LiteLlmClientError, LiteLlmDeleteTarget,
    LiteLlmHealthStatus, LiteLlmHttpClient, ReqwestLiteLlmHttpClient,
};
pub use deleter::LiteLlmDeleter;
pub use model::{
    build_model_payloads, LiteLlmModelParams, LiteLlmModelPayload, LiteLlmModelPayloadError,
    ModelPayloadProvider,
};
pub use removal::{
    remove_litellm_models_for_agent, remove_litellm_models_for_provider, AgentModelRemovalScope,
    ModelRemovalError, ModelRemovalOutcome,
};
pub use rollback::{
    rollback_provider_registration, ProviderRollbackContext, RollbackDeleteFailure, RollbackError,
    RollbackOutcome, RollbackTrigger,
};
