use serde::{Deserialize, Serialize};
use thiserror::Error;

const MAX_BACKEND_NAME_LEN: usize = 128;

/// Errors returned by payload validation.
#[derive(Error, Debug)]
pub enum ValidationError {
    #[error("host must not be empty")]
    EmptyHost,

    #[error("backend name must not be empty")]
    EmptyBackendName,

    #[error("backend name exceeds {MAX_BACKEND_NAME_LEN} characters")]
    BackendNameTooLong,

    #[error("invalid mesh_ip: {0}")]
    InvalidMeshIp(String),

    #[error("mesh_port must be between 1 and 65535, got {0}")]
    InvalidMeshPort(u16),
}

/// Validates a registration payload. Returns `Ok(())` or the first validation error.
pub fn validate_registration(payload: &RegistrationPayload) -> Result<(), ValidationError> {
    if payload.host.is_empty() {
        return Err(ValidationError::EmptyHost);
    }

    for b in &payload.backends {
        if b.name.is_empty() {
            return Err(ValidationError::EmptyBackendName);
        }
        if b.name.len() > MAX_BACKEND_NAME_LEN {
            return Err(ValidationError::BackendNameTooLong);
        }
        if b.mesh_ip.parse::<std::net::IpAddr>().is_err() {
            return Err(ValidationError::InvalidMeshIp(b.mesh_ip.clone()));
        }
        if b.mesh_port == 0 {
            return Err(ValidationError::InvalidMeshPort(b.mesh_port));
        }
    }

    Ok(())
}

/// Validates a heartbeat payload. Returns `Ok(())` or the first validation error.
pub fn validate_heartbeat(payload: &HeartbeatPayload) -> Result<(), ValidationError> {
    if payload.host.is_empty() {
        return Err(ValidationError::EmptyHost);
    }

    for b in &payload.backends {
        if b.name.is_empty() {
            return Err(ValidationError::EmptyBackendName);
        }
        if b.name.len() > MAX_BACKEND_NAME_LEN {
            return Err(ValidationError::BackendNameTooLong);
        }
    }

    Ok(())
}

/// Which inference software a Backend runs. MVP supports llamacpp and vllm only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BackendType {
    Llamacpp,
    Vllm,
}

/// A single backend instance running on a Host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Backend {
    pub name: String,
    #[serde(rename = "type")]
    pub backend_type: BackendType,
    pub model: String,
    pub mesh_ip: String,
    pub mesh_port: u16,
}

/// Payload sent by a Worker agent when registering its backends with the Registry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistrationPayload {
    pub host: String,
    pub backends: Vec<Backend>,
}

/// Health status for a single backend.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackendHealth {
    pub name: String,
    pub healthy: bool,
}

/// Sent by a Worker agent to keep registrations alive and report health.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeartbeatPayload {
    pub host: String,
    pub backends: Vec<BackendHealth>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_registration_deserializes_with_type_key() {
        let json = r#"{"host":"strix","backends":[{"name":"llamacpp-7b","type":"llamacpp","model":"qwen2.5-7b","mesh_ip":"100.64.0.2","mesh_port":8081}]}"#;
        let payload: RegistrationPayload = serde_json::from_str(json).expect("should deserialize");

        assert_eq!(payload.host, "strix");
        assert_eq!(payload.backends.len(), 1);
        assert_eq!(payload.backends[0].name, "llamacpp-7b");
        assert_eq!(payload.backends[0].backend_type, BackendType::Llamacpp);
        assert_eq!(payload.backends[0].model, "qwen2.5-7b");
        assert_eq!(payload.backends[0].mesh_ip, "100.64.0.2");
        assert_eq!(payload.backends[0].mesh_port, 8081);
    }

    #[test]
    fn test_heartbeat_deserializes() {
        let json = r#"{"host":"strix","backends":[{"name":"llamacpp-7b","healthy":true}]}"#;
        let payload: HeartbeatPayload = serde_json::from_str(json).expect("should deserialize");

        assert_eq!(payload.host, "strix");
        assert_eq!(payload.backends.len(), 1);
        assert_eq!(payload.backends[0].name, "llamacpp-7b");
        assert!(payload.backends[0].healthy);
    }

    #[test]
    fn test_registration_roundtrip() {
        let original = RegistrationPayload {
            host: "strix".to_string(),
            backends: vec![Backend {
                name: "llamacpp-7b".to_string(),
                backend_type: BackendType::Llamacpp,
                model: "qwen2.5-7b".to_string(),
                mesh_ip: "100.64.0.2".to_string(),
                mesh_port: 8081,
            }],
        };

        let json = serde_json::to_string(&original).expect("should serialize");
        let deserialized: RegistrationPayload =
            serde_json::from_str(&json).expect("should deserialize");

        assert_eq!(original, deserialized);
    }

    #[test]
    fn test_heartbeat_roundtrip() {
        let original = HeartbeatPayload {
            host: "strix".to_string(),
            backends: vec![BackendHealth {
                name: "llamacpp-7b".to_string(),
                healthy: true,
            }],
        };

        let json = serde_json::to_string(&original).expect("should serialize");
        let deserialized: HeartbeatPayload =
            serde_json::from_str(&json).expect("should deserialize");

        assert_eq!(original, deserialized);
    }

    #[test]
    fn test_backend_type_serializes_lowercase() {
        let backend = Backend {
            name: "test".to_string(),
            backend_type: BackendType::Llamacpp,
            model: "test".to_string(),
            mesh_ip: "127.0.0.1".to_string(),
            mesh_port: 8080,
        };

        let json = serde_json::to_string(&backend).expect("should serialize");
        assert!(json.contains(r#""type":"llamacpp""#));
    }

    // -- Validation tests --

    #[test]
    fn test_registration_valid_passes() {
        let payload = RegistrationPayload {
            host: "strix".to_string(),
            backends: vec![Backend {
                name: "llamacpp-7b".to_string(),
                backend_type: BackendType::Llamacpp,
                model: "qwen2.5-7b".to_string(),
                mesh_ip: "100.64.0.2".to_string(),
                mesh_port: 8081,
            }],
        };
        assert!(validate_registration(&payload).is_ok());
    }

    #[test]
    fn test_registration_empty_host_fails() {
        let payload = RegistrationPayload {
            host: "".to_string(),
            backends: vec![Backend {
                name: "backend-a".to_string(),
                backend_type: BackendType::Llamacpp,
                model: "m".to_string(),
                mesh_ip: "100.64.0.2".to_string(),
                mesh_port: 8081,
            }],
        };
        let err = validate_registration(&payload).expect_err("should fail");
        assert!(matches!(err, ValidationError::EmptyHost));
    }

    #[test]
    fn test_registration_empty_backend_name_fails() {
        let payload = RegistrationPayload {
            host: "strix".to_string(),
            backends: vec![Backend {
                name: "".to_string(),
                backend_type: BackendType::Llamacpp,
                model: "m".to_string(),
                mesh_ip: "100.64.0.2".to_string(),
                mesh_port: 8081,
            }],
        };
        let err = validate_registration(&payload).expect_err("should fail");
        assert!(matches!(err, ValidationError::EmptyBackendName));
    }

    #[test]
    fn test_registration_backend_name_too_long_fails() {
        let long_name = "a".repeat(129);
        let payload = RegistrationPayload {
            host: "strix".to_string(),
            backends: vec![Backend {
                name: long_name,
                backend_type: BackendType::Llamacpp,
                model: "m".to_string(),
                mesh_ip: "100.64.0.2".to_string(),
                mesh_port: 8081,
            }],
        };
        let err = validate_registration(&payload).expect_err("should fail");
        assert!(matches!(err, ValidationError::BackendNameTooLong));
    }

    #[test]
    fn test_registration_backend_name_exactly_128_passes() {
        let exact_name = "a".repeat(128);
        let payload = RegistrationPayload {
            host: "strix".to_string(),
            backends: vec![Backend {
                name: exact_name,
                backend_type: BackendType::Llamacpp,
                model: "m".to_string(),
                mesh_ip: "100.64.0.2".to_string(),
                mesh_port: 8081,
            }],
        };
        assert!(validate_registration(&payload).is_ok());
    }

    #[test]
    fn test_registration_malformed_ip_fails() {
        let payload = RegistrationPayload {
            host: "strix".to_string(),
            backends: vec![Backend {
                name: "backend-a".to_string(),
                backend_type: BackendType::Llamacpp,
                model: "m".to_string(),
                mesh_ip: "not-an-ip".to_string(),
                mesh_port: 8081,
            }],
        };
        let err = validate_registration(&payload).expect_err("should fail");
        assert!(matches!(err, ValidationError::InvalidMeshIp(_)));
    }

    #[test]
    fn test_registration_port_zero_fails() {
        let payload = RegistrationPayload {
            host: "strix".to_string(),
            backends: vec![Backend {
                name: "backend-a".to_string(),
                backend_type: BackendType::Llamacpp,
                model: "m".to_string(),
                mesh_ip: "100.64.0.2".to_string(),
                mesh_port: 0,
            }],
        };
        let err = validate_registration(&payload).expect_err("should fail");
        assert!(matches!(err, ValidationError::InvalidMeshPort(0)));
    }

    #[test]
    fn test_registration_valid_ipv6_passes() {
        let payload = RegistrationPayload {
            host: "strix".to_string(),
            backends: vec![Backend {
                name: "backend-a".to_string(),
                backend_type: BackendType::Llamacpp,
                model: "m".to_string(),
                mesh_ip: "::1".to_string(),
                mesh_port: 8081,
            }],
        };
        assert!(validate_registration(&payload).is_ok());
    }

    #[test]
    fn test_heartbeat_valid_passes() {
        let payload = HeartbeatPayload {
            host: "strix".to_string(),
            backends: vec![BackendHealth {
                name: "backend-a".to_string(),
                healthy: true,
            }],
        };
        assert!(validate_heartbeat(&payload).is_ok());
    }

    #[test]
    fn test_heartbeat_empty_host_fails() {
        let payload = HeartbeatPayload {
            host: "".to_string(),
            backends: vec![BackendHealth {
                name: "backend-a".to_string(),
                healthy: true,
            }],
        };
        let err = validate_heartbeat(&payload).expect_err("should fail");
        assert!(matches!(err, ValidationError::EmptyHost));
    }

    #[test]
    fn test_heartbeat_empty_backend_name_fails() {
        let payload = HeartbeatPayload {
            host: "strix".to_string(),
            backends: vec![BackendHealth {
                name: "".to_string(),
                healthy: true,
            }],
        };
        let err = validate_heartbeat(&payload).expect_err("should fail");
        assert!(matches!(err, ValidationError::EmptyBackendName));
    }

    #[test]
    fn test_heartbeat_backend_name_too_long_fails() {
        let long_name = "a".repeat(129);
        let payload = HeartbeatPayload {
            host: "strix".to_string(),
            backends: vec![BackendHealth {
                name: long_name,
                healthy: true,
            }],
        };
        let err = validate_heartbeat(&payload).expect_err("should fail");
        assert!(matches!(err, ValidationError::BackendNameTooLong));
    }
}
