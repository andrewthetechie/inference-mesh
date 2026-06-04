pub mod broker;

use serde::Deserialize;
use std::sync::Arc;
use thiserror::Error;

#[allow(unused_imports)] // consumed by IM-19 handler
pub use broker::{build_setup_key_request, FakeBroker, NetbirdBroker};

#[derive(Debug, Clone, Deserialize)]
pub struct SetupKey {
    pub key: String,
}

#[derive(Error, Debug, Clone)]
pub enum BrokerError {
    #[error("HTTP error: {0}")]
    Http(Arc<reqwest::Error>),

    #[error("unexpected: {0}")]
    Unexpected(String),
}

impl From<reqwest::Error> for BrokerError {
    fn from(e: reqwest::Error) -> Self {
        Self::Http(Arc::new(e))
    }
}

#[async_trait::async_trait]
pub trait SetupKeyBroker: Send + Sync {
    async fn mint_setup_key(&self, contributor: &str) -> Result<SetupKey, BrokerError>;
}
