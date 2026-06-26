//! Domain DTOs describing a provider and its health/status.

use std::fmt;

use crate::naming::{
    validate_model_name, validate_slug, validate_unique_models, NamingError,
};
use crate::redact::REDACTED;
use serde::{Deserialize, Serialize};

/// Desired provider configuration submitted by an agent or operator.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProviderDesiredConfig {
    pub provider_name: String,
    pub base_url: String,
    pub litellm_adapter: String,
    pub models: Vec<String>,
    pub health_url: Option<String>,
    pub api_key: Option<String>,
    pub mesh_port: Option<u16>,
}

impl fmt::Debug for ProviderDesiredConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderDesiredConfig")
            .field("provider_name", &self.provider_name)
            .field("base_url", &self.base_url)
            .field("litellm_adapter", &self.litellm_adapter)
            .field("models", &self.models)
            .field("health_url", &self.health_url)
            .field(
                "api_key",
                &self.api_key.as_ref().map(|_| REDACTED),
            )
            .field("mesh_port", &self.mesh_port)
            .finish()
    }
}

impl ProviderDesiredConfig {
    /// Builds a desired config after validating `provider_name` and `models`.
    pub fn try_new(
        provider_name: String,
        base_url: String,
        litellm_adapter: String,
        models: Vec<String>,
        health_url: Option<String>,
        api_key: Option<String>,
        mesh_port: Option<u16>,
    ) -> Result<Self, NamingError> {
        validate_slug("provider_name", &provider_name)?;
        for model in &models {
            validate_model_name(model)?;
        }
        validate_unique_models(&models)?;

        Ok(Self {
            provider_name,
            base_url,
            litellm_adapter,
            models,
            health_url,
            api_key,
            mesh_port,
        })
    }
}

/// Per-provider health snapshot.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProviderHealth {
    pub healthy: bool,
    pub status_message: Option<String>,
}

/// Activation lifecycle state for a provider on an agent.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum ProviderActivationStatus {
    Active,
    Inactive,
    ActivationFailed,
}

/// A provider that has been activated on an agent with an assigned mesh port.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ActivatedProvider {
    pub provider_name: String,
    pub mesh_port: u16,
    pub litellm_adapter: String,
    pub models: Vec<String>,
    pub health: ProviderHealth,
    pub activation_status: ProviderActivationStatus,
}

impl ActivatedProvider {
    /// Builds an activated provider after validating `provider_name` and `models`.
    pub fn try_new(
        provider_name: String,
        mesh_port: u16,
        litellm_adapter: String,
        models: Vec<String>,
        health: ProviderHealth,
        activation_status: ProviderActivationStatus,
    ) -> Result<Self, NamingError> {
        validate_slug("provider_name", &provider_name)?;
        for model in &models {
            validate_model_name(model)?;
        }
        validate_unique_models(&models)?;

        Ok(Self {
            provider_name,
            mesh_port,
            litellm_adapter,
            models,
            health,
            activation_status,
        })
    }
}
