use serde::{Deserialize, Serialize};

/// Which inference software a Backend runs. MVP supports llamacpp and vllm only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BackendType {
    Llamacpp,
    Vllm,
}

/// Payload sent by a Worker agent when registering a Backend with the Registry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegistrationPayload {
    /// The Backend's name, unique within the Host (e.g. "llamacpp-7b").
    pub backend_name: String,
    /// Which inference software this Backend runs.
    pub backend_type: BackendType,
    /// The model this Backend currently serves (contributor-declared, not scraped).
    pub model: String,
    /// The port on loopback where this Backend listens.
    pub local_port: u16,
}

/// Sent by a Worker agent to keep a registration alive.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HeartbeatPayload {
    pub backend_name: String,
    /// Whether the agent's local health probe of this backend passed.
    pub healthy: bool,
}
