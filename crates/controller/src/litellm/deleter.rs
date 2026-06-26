//! Injectable boundary for LiteLLM model deletion (used by agent lifecycle).

use super::client::{LiteLlmClient, LiteLlmClientError, LiteLlmDeleteTarget};

/// Deletes models from LiteLLM admin API. Implemented by [`LiteLlmClient`] in production.
pub trait LiteLlmDeleter: Send + Sync {
    /// Delete one model by published name or LiteLLM model id.
    fn delete_model(&self, target: LiteLlmDeleteTarget) -> Result<(), LiteLlmClientError>;
}

impl LiteLlmDeleter for LiteLlmClient {
    fn delete_model(&self, target: LiteLlmDeleteTarget) -> Result<(), LiteLlmClientError> {
        LiteLlmClient::delete_model(self, target)
    }
}
