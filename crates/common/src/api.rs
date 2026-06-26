//! Request and response DTOs exchanged between Agent and Controller.

use std::fmt;

use crate::naming::{validate_slug, NamingError};
use crate::provider::{
    ActivatedProvider, ProviderActivationStatus, ProviderDesiredConfig, ProviderHealth,
};
use crate::redact::REDACTED;
use serde::{Deserialize, Serialize};

/// Response from agent enrollment containing the setup key.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EnrollResponse {
    pub setup_key: String,
}

impl fmt::Debug for EnrollResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EnrollResponse")
            .field("setup_key", &REDACTED)
            .finish()
    }
}

/// Request to enroll an agent and receive a NetBird setup key.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EnrollRequest {
    pub agent_name: String,
}

impl EnrollRequest {
    /// Builds an enroll request after validating `agent_name`.
    pub fn try_new(agent_name: String) -> Result<Self, NamingError> {
        validate_slug("agent_name", &agent_name)?;
        Ok(Self { agent_name })
    }
}

/// Request to obtain mesh port assignments for desired providers.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProviderPlanRequest {
    pub agent_name: String,
    pub providers: Vec<ProviderDesiredConfig>,
}

impl ProviderPlanRequest {
    /// Builds a plan request after validating `agent_name`.
    ///
    /// Callers should construct `providers` via [`ProviderDesiredConfig::try_new`] so that
    /// provider names and models are validated.
    pub fn try_new(
        agent_name: String,
        providers: Vec<ProviderDesiredConfig>,
    ) -> Result<Self, NamingError> {
        validate_slug("agent_name", &agent_name)?;
        Ok(Self {
            agent_name,
            providers,
        })
    }
}

/// Successful mesh port assignment for one provider.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProviderPlanAssignment {
    pub provider_name: String,
    pub mesh_port: u16,
}

/// Per-provider rejection from a plan request.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProviderPlanRejection {
    pub provider_name: String,
    pub error: String,
}

/// Plan response separating successful assignments from rejections.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProviderPlanResponse {
    pub assignments: Vec<ProviderPlanAssignment>,
    pub rejections: Vec<ProviderPlanRejection>,
    /// Agent heartbeat cadence in seconds (Controller-owned lifecycle default).
    #[serde(default = "default_heartbeat_interval_secs")]
    pub heartbeat_interval_secs: u64,
}

fn default_heartbeat_interval_secs() -> u64 {
    60
}

impl Default for ProviderPlanResponse {
    fn default() -> Self {
        Self {
            assignments: Vec::new(),
            rejections: Vec::new(),
            heartbeat_interval_secs: default_heartbeat_interval_secs(),
        }
    }
}

/// Request to register activated providers with the controller.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RegisterProvidersRequest {
    pub agent_name: String,
    pub mesh_ip: String,
    pub providers: Vec<ActivatedProvider>,
}

impl RegisterProvidersRequest {
    /// Builds a registration request after validating `agent_name`.
    pub fn try_new(
        agent_name: String,
        mesh_ip: String,
        providers: Vec<ActivatedProvider>,
    ) -> Result<Self, NamingError> {
        validate_slug("agent_name", &agent_name)?;
        Ok(Self {
            agent_name,
            mesh_ip,
            providers,
        })
    }
}

/// Per-provider health reported in a heartbeat.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProviderHeartbeat {
    pub provider_name: String,
    pub health: ProviderHealth,
}

impl ProviderHeartbeat {
    /// Builds a heartbeat entry after validating `provider_name`.
    pub fn try_new(provider_name: String, health: ProviderHealth) -> Result<Self, NamingError> {
        validate_slug("provider_name", &provider_name)?;
        Ok(Self {
            provider_name,
            health,
        })
    }
}

/// Periodic health heartbeat from an agent.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HeartbeatRequest {
    pub agent_name: String,
    pub providers: Vec<ProviderHeartbeat>,
}

impl HeartbeatRequest {
    /// Builds a heartbeat request after validating `agent_name`.
    pub fn try_new(
        agent_name: String,
        providers: Vec<ProviderHeartbeat>,
    ) -> Result<Self, NamingError> {
        validate_slug("agent_name", &agent_name)?;
        Ok(Self {
            agent_name,
            providers,
        })
    }
}

/// Request to deregister an agent from the controller.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeregisterAgentRequest {
    pub agent_name: String,
}

impl DeregisterAgentRequest {
    /// Builds a deregister request after validating `agent_name`.
    pub fn try_new(agent_name: String) -> Result<Self, NamingError> {
        validate_slug("agent_name", &agent_name)?;
        Ok(Self { agent_name })
    }
}

/// Token-facing provider status without exposing raw API keys.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProviderStatusResponse {
    pub agent_name: String,
    pub provider_name: String,
    pub base_url: String,
    pub litellm_adapter: String,
    pub models: Vec<String>,
    pub health_url: Option<String>,
    pub mesh_port: Option<u16>,
    pub mesh_ip: Option<String>,
    pub health: ProviderHealth,
    pub activation_status: ProviderActivationStatus,
    pub api_key_masked: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::ProviderActivationStatus;
    use crate::redact::REDACTED;

    #[test]
    fn provider_plan_response_round_trip() {
        let response = ProviderPlanResponse {
            assignments: vec![ProviderPlanAssignment {
                provider_name: "ollama".into(),
                mesh_port: 18080,
            }],
            rejections: vec![ProviderPlanRejection {
                provider_name: "vllm".into(),
                error: "no free mesh ports".into(),
            }],
            heartbeat_interval_secs: 60,
        };

        let json = serde_json::to_string(&response).expect("serialize");
        let decoded: ProviderPlanResponse =
            serde_json::from_str(&json).expect("deserialize");

        assert_eq!(response, decoded);
        assert_eq!(decoded.assignments.len(), 1);
        assert_eq!(decoded.rejections.len(), 1);
        assert_eq!(decoded.assignments[0].provider_name, "ollama");
        assert_eq!(decoded.rejections[0].provider_name, "vllm");
    }

    #[test]
    fn heartbeat_request_round_trip_with_distinct_health() {
        let request = HeartbeatRequest {
            agent_name: "alice-workstation".into(),
            providers: vec![
                ProviderHeartbeat {
                    provider_name: "ollama".into(),
                    health: ProviderHealth {
                        healthy: true,
                        status_message: None,
                    },
                },
                ProviderHeartbeat {
                    provider_name: "vllm".into(),
                    health: ProviderHealth {
                        healthy: false,
                        status_message: Some("connection refused".into()),
                    },
                },
            ],
        };

        let json = serde_json::to_string(&request).expect("serialize");
        let decoded: HeartbeatRequest = serde_json::from_str(&json).expect("deserialize");

        assert_eq!(request, decoded);
        assert!(decoded.providers[0].health.healthy);
        assert!(!decoded.providers[1].health.healthy);
        assert_ne!(
            decoded.providers[0].health,
            decoded.providers[1].health
        );
    }

    #[test]
    fn provider_status_response_has_no_raw_api_key_field() {
        let status = ProviderStatusResponse {
            agent_name: "alice-workstation".into(),
            provider_name: "ollama".into(),
            base_url: "http://127.0.0.1:11434".into(),
            litellm_adapter: "ollama".into(),
            models: vec!["llama3".into()],
            health_url: None,
            mesh_port: Some(18080),
            mesh_ip: Some("10.0.0.5".into()),
            health: ProviderHealth {
                healthy: true,
                status_message: None,
            },
            activation_status: ProviderActivationStatus::Active,
            api_key_masked: true,
        };

        let json = serde_json::to_string(&status).expect("serialize");
        assert!(
            !json.contains("\"api_key\""),
            "serialized status must not contain raw api_key field: {json}"
        );

        let value: serde_json::Value = serde_json::from_str(&json).expect("parse json");
        let obj = value.as_object().expect("object");
        assert!(!obj.contains_key("api_key"));
        assert_eq!(obj.get("api_key_masked"), Some(&serde_json::json!(true)));

        let decoded: ProviderStatusResponse =
            serde_json::from_str(&json).expect("deserialize");
        assert_eq!(status, decoded);
    }

    #[test]
    fn dto_equality() {
        let health_a = ProviderHealth {
            healthy: true,
            status_message: None,
        };
        let health_b = ProviderHealth {
            healthy: false,
            status_message: Some("down".into()),
        };

        assert_eq!(health_a, health_a.clone());
        assert_ne!(health_a, health_b);

        assert_eq!(
            ProviderActivationStatus::Active,
            ProviderActivationStatus::Active
        );
        assert_ne!(
            ProviderActivationStatus::Active,
            ProviderActivationStatus::Inactive
        );

        let assignment = ProviderPlanAssignment {
            provider_name: "ollama".into(),
            mesh_port: 18080,
        };
        assert_eq!(assignment, assignment.clone());
        assert_ne!(
            assignment,
            ProviderPlanAssignment {
                provider_name: "vllm".into(),
                mesh_port: 18080,
            }
        );

        let enroll = EnrollResponse {
            setup_key: "key-123".into(),
        };
        assert_eq!(enroll, enroll.clone());
    }

    #[test]
    fn provider_plan_request_validates_agent_name() {
        let provider = ProviderDesiredConfig::try_new(
            "ollama".into(),
            "http://127.0.0.1:11434".into(),
            "ollama".into(),
            vec!["llama3".into()],
            None,
            None,
            None,
        )
        .expect("valid provider");

        assert!(ProviderPlanRequest::try_new("Bad_Name".into(), vec![provider.clone()]).is_err());
        assert!(
            ProviderPlanRequest::try_new("alice-workstation".into(), vec![provider]).is_ok()
        );
    }

    #[test]
    fn provider_desired_config_validates_names_and_models() {
        assert!(
            ProviderDesiredConfig::try_new(
                "ollama".into(),
                "http://127.0.0.1:11434".into(),
                "ollama".into(),
                vec!["llama3".into(), "llama3".into()],
                None,
                None,
                None,
            )
            .is_err()
        );
    }

    #[test]
    fn provider_desired_config_debug_redacts_api_key() {
        let config = ProviderDesiredConfig::try_new(
            "ollama".into(),
            "http://127.0.0.1:11434".into(),
            "openai".into(),
            vec!["llama3".into()],
            None,
            Some("secret-key".into()),
            None,
        )
        .expect("valid config");

        let debug = format!("{config:?}");
        assert!(!debug.contains("secret-key"));
        assert!(debug.contains(REDACTED));
    }

    #[test]
    fn enroll_response_debug_redacts_setup_key() {
        let response = EnrollResponse {
            setup_key: "nb-setup-secret".into(),
        };

        let debug = format!("{response:?}");
        assert!(!debug.contains("nb-setup-secret"));
        assert!(debug.contains(REDACTED));
    }
}
