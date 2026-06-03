pub mod broker;

use serde::Deserialize;
use thiserror::Error;

#[allow(unused_imports)] // consumed by IM-19 handler
pub use broker::{build_setup_key_request, FakeBroker, NetbirdBroker};

#[derive(Debug, Clone, Deserialize)]
pub struct SetupKey {
    pub key: String,
}

#[derive(Error, Debug)]
pub enum BrokerError {
    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),

    #[error("unexpected: {0}")]
    Unexpected(String),
}

impl Clone for BrokerError {
    fn clone(&self) -> Self {
        match self {
            BrokerError::Http(e) => BrokerError::Unexpected(e.to_string()),
            BrokerError::Unexpected(s) => BrokerError::Unexpected(s.clone()),
        }
    }
}

#[async_trait::async_trait]
pub trait SetupKeyBroker: Send + Sync {
    async fn mint_setup_key(&self, contributor: &str) -> Result<SetupKey, BrokerError>;
}
