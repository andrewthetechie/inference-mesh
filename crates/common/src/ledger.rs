use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// One row in the authoritative usage ledger. Written by the Metering proxy per request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LedgerRow {
    pub id: Uuid,
    pub timestamp: DateTime<Utc>,

    // Consumer attribution
    pub consumer: String,
    pub project: String,

    // Contributor / Backend attribution (from the route key)
    pub contributor: String,
    pub host: String,
    pub backend: String,
    pub model: String,

    // Usage
    pub prompt_tokens: Option<i64>,
    pub completion_tokens: Option<i64>,
    pub latency_ms: i64,
    pub success: bool,
    pub streamed: bool,
}
