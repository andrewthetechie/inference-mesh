use serde::{Deserialize, Serialize};

/// Client-side representation of a servable route, matching the JSON shape
/// returned by `GET /routes` from the control plane.
///
/// JSON keys: `{contributor, host, backend, mesh_ip, mesh_port, type, model}`
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ServableRoute {
    pub contributor: String,
    pub host: String,
    #[serde(rename = "backend")]
    pub name: String,
    pub mesh_ip: String,
    pub mesh_port: i32,
    #[serde(rename = "type")]
    pub backend_type: String,
    pub model: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_route() -> ServableRoute {
        ServableRoute {
            contributor: "alice".to_string(),
            host: "gpu-01".to_string(),
            name: "llamacpp-7b".to_string(),
            mesh_ip: "100.64.0.5".to_string(),
            mesh_port: 8081,
            backend_type: "llamacpp".to_string(),
            model: "qwen2.5-7b".to_string(),
        }
    }

    #[test]
    fn servable_route_round_trips_through_json() {
        let route = sample_route();
        let json = serde_json::to_string(&route).expect("serialize");
        let parsed: ServableRoute = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(route, parsed);
    }

    #[test]
    fn servable_route_serializes_with_backend_and_type_keys() {
        let route = sample_route();
        let json = serde_json::to_value(&route).expect("serialize");

        assert_eq!(json["contributor"], "alice");
        assert_eq!(json["host"], "gpu-01");
        assert_eq!(json["backend"], "llamacpp-7b");
        assert_eq!(json["mesh_ip"], "100.64.0.5");
        assert_eq!(json["mesh_port"], 8081);
        assert_eq!(json["type"], "llamacpp");
        assert_eq!(json["model"], "qwen2.5-7b");

        assert!(json.get("name").is_none(), "should not have 'name' key");
        assert!(
            json.get("backend_type").is_none(),
            "should not have 'backend_type' key"
        );
    }

    #[test]
    fn servable_route_deserializes_from_control_plane_json() {
        let json = r#"{
            "contributor": "bob",
            "host": "gpu-02",
            "backend": "vllm-70b",
            "mesh_ip": "100.64.0.10",
            "mesh_port": 9090,
            "type": "vllm",
            "model": "llama3-70b"
        }"#;

        let route: ServableRoute = serde_json::from_str(json).expect("deserialize");
        assert_eq!(route.contributor, "bob");
        assert_eq!(route.host, "gpu-02");
        assert_eq!(route.name, "vllm-70b");
        assert_eq!(route.mesh_ip, "100.64.0.10");
        assert_eq!(route.mesh_port, 9090);
        assert_eq!(route.backend_type, "vllm");
        assert_eq!(route.model, "llama3-70b");
    }

    #[test]
    fn servable_route_deserializes_from_routes_array() {
        let json = r#"[
            {
                "contributor": "alice",
                "host": "gpu-01",
                "backend": "llamacpp-7b",
                "mesh_ip": "100.64.0.5",
                "mesh_port": 8081,
                "type": "llamacpp",
                "model": "qwen2.5-7b"
            },
            {
                "contributor": "bob",
                "host": "gpu-02",
                "backend": "vllm-70b",
                "mesh_ip": "100.64.0.10",
                "mesh_port": 9090,
                "type": "vllm",
                "model": "llama3-70b"
            }
        ]"#;

        let routes: Vec<ServableRoute> =
            serde_json::from_str(json).expect("deserialize array");
        assert_eq!(routes.len(), 2);
        assert_eq!(routes[0].contributor, "alice");
        assert_eq!(routes[1].contributor, "bob");
    }
}
