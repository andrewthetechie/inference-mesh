use serde::{Deserialize, Serialize};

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
}
