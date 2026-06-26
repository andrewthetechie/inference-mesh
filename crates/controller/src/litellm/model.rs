//! LiteLLM `/model/new` payload construction.

use std::fmt;

use common::{
    published_model_name, validate_model_name, validate_slug, validate_unique_models, NamingError,
};
use serde::{Deserialize, Serialize};
use url::Url;

/// Provider inputs required to build LiteLLM model payloads.
///
/// Combines activation fields (mesh port, models) with desired configuration
/// (`base_url`, optional `api_key`) that are not present on [`ActivatedProvider`].
#[derive(Clone, PartialEq, Eq)]
pub struct ModelPayloadProvider {
    pub provider_name: String,
    pub base_url: String,
    pub litellm_adapter: String,
    pub mesh_port: u16,
    pub models: Vec<String>,
    pub api_key: Option<String>,
}

/// A single LiteLLM `/model/new` request body.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiteLlmModelPayload {
    pub model_name: String,
    pub litellm_params: LiteLlmModelParams,
}

/// LiteLLM routing parameters for one published model.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiteLlmModelParams {
    pub model: String,
    pub api_base: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
}

impl fmt::Debug for LiteLlmModelParams {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LiteLlmModelParams")
            .field("model", &self.model)
            .field("api_base", &self.api_base)
            .field(
                "api_key",
                &self.api_key.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

impl fmt::Debug for LiteLlmModelPayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LiteLlmModelPayload")
            .field("model_name", &self.model_name)
            .field("litellm_params", &self.litellm_params)
            .finish()
    }
}

impl fmt::Debug for ModelPayloadProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ModelPayloadProvider")
            .field("provider_name", &self.provider_name)
            .field("base_url", &self.base_url)
            .field("litellm_adapter", &self.litellm_adapter)
            .field("mesh_port", &self.mesh_port)
            .field("models", &self.models)
            .field(
                "api_key",
                &self.api_key.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

/// Error building LiteLLM model payloads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiteLlmModelPayloadError {
    Naming(NamingError),
    InvalidBaseUrl { message: String },
}

impl fmt::Display for LiteLlmModelPayloadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LiteLlmModelPayloadError::Naming(err) => write!(f, "{err}"),
            LiteLlmModelPayloadError::InvalidBaseUrl { message } => {
                write!(f, "base_url: {message}")
            }
        }
    }
}

impl std::error::Error for LiteLlmModelPayloadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            LiteLlmModelPayloadError::Naming(err) => Some(err),
            LiteLlmModelPayloadError::InvalidBaseUrl { .. } => None,
        }
    }
}

impl From<NamingError> for LiteLlmModelPayloadError {
    fn from(err: NamingError) -> Self {
        LiteLlmModelPayloadError::Naming(err)
    }
}

/// Builds one `/model/new` payload per declared model, preserving model order.
pub fn build_model_payloads(
    agent_name: &str,
    mesh_ip: &str,
    provider: &ModelPayloadProvider,
) -> Result<Vec<LiteLlmModelPayload>, LiteLlmModelPayloadError> {
    validate_slug("agent_name", agent_name)?;
    validate_slug("provider_name", &provider.provider_name)?;
    for model in &provider.models {
        validate_model_name(model)?;
    }
    validate_unique_models(&provider.models)?;

    let api_base = mesh_api_base(&provider.base_url, mesh_ip, provider.mesh_port)?;

    provider
        .models
        .iter()
        .map(|model| {
            Ok(LiteLlmModelPayload {
                model_name: published_model_name(agent_name, &provider.provider_name, model),
                litellm_params: LiteLlmModelParams {
                    model: format!("{}/{}", provider.litellm_adapter, model),
                    api_base: api_base.clone(),
                    api_key: provider.api_key.clone(),
                },
            })
        })
        .collect()
}

fn mesh_api_base(
    base_url: &str,
    mesh_ip: &str,
    mesh_port: u16,
) -> Result<String, LiteLlmModelPayloadError> {
    let url = Url::parse(base_url).map_err(|_| LiteLlmModelPayloadError::InvalidBaseUrl {
        message: "must be a valid absolute URL".into(),
    })?;

    if url.scheme().is_empty() || url.host().is_none() {
        return Err(LiteLlmModelPayloadError::InvalidBaseUrl {
            message: "must include scheme and host".into(),
        });
    }

    if url.scheme() != "http" && url.scheme() != "https" {
        return Err(LiteLlmModelPayloadError::InvalidBaseUrl {
            message: "scheme must be http or https".into(),
        });
    }

    // Preserve the provider's scheme and path prefix; the mesh reverse proxy is a raw
    // L4 forward, so an HTTPS provider's TLS stream must terminate at the provider, not
    // the mesh listener. TLS/SNI compatibility is the operator's responsibility (PRD).
    let scheme = url.scheme();
    let path = url.path();
    let api_base = if path.is_empty() || path == "/" {
        format!("{scheme}://{mesh_ip}:{mesh_port}")
    } else {
        format!("{scheme}://{mesh_ip}:{mesh_port}{path}")
    };

    Ok(api_base)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET_KEY: &str = "provider-secret-for-mvp";
    const MESH_IP: &str = "100.64.0.1";
    const MESH_PORT: u16 = 18_080;

    fn ollama_provider(base_url: &str, api_key: Option<&str>) -> ModelPayloadProvider {
        ModelPayloadProvider {
            provider_name: "ollama".into(),
            base_url: base_url.into(),
            litellm_adapter: "openai".into(),
            mesh_port: MESH_PORT,
            models: vec!["llama3".into(), "mistral".into()],
            api_key: api_key.map(str::to_owned),
        }
    }

    #[test]
    fn http_base_url_without_path_prefix() {
        let payloads = build_model_payloads(
            "alice-workstation",
            MESH_IP,
            &ollama_provider("http://10.10.0.29:11434", None),
        )
        .expect("payloads");

        assert_eq!(payloads.len(), 2);
        assert_eq!(
            payloads[0].litellm_params.api_base,
            format!("http://{MESH_IP}:{MESH_PORT}")
        );
        assert_eq!(
            payloads[1].litellm_params.api_base,
            format!("http://{MESH_IP}:{MESH_PORT}")
        );
    }

    #[test]
    fn https_base_url_preserves_scheme_and_path() {
        let provider = ModelPayloadProvider {
            provider_name: "vllm-a".into(),
            base_url: "https://10.10.0.29:8000/v1".into(),
            litellm_adapter: "openai".into(),
            mesh_port: MESH_PORT,
            models: vec!["llama3-70b".into()],
            api_key: None,
        };

        let payloads =
            build_model_payloads("alice-workstation", MESH_IP, &provider).expect("payloads");

        // The provider scheme is preserved so the L4 mesh proxy forwards the TLS stream
        // intact to the HTTPS provider (PRD §LiteLLM Integration api_base template).
        assert_eq!(
            payloads[0].litellm_params.api_base,
            format!("https://{MESH_IP}:{MESH_PORT}/v1")
        );
    }

    #[test]
    fn https_base_url_without_path_prefix_preserves_scheme() {
        let provider = ModelPayloadProvider {
            provider_name: "vllm-a".into(),
            base_url: "https://10.10.0.29:8000".into(),
            litellm_adapter: "openai".into(),
            mesh_port: MESH_PORT,
            models: vec!["llama3-70b".into()],
            api_key: None,
        };

        let payloads =
            build_model_payloads("alice-workstation", MESH_IP, &provider).expect("payloads");

        assert_eq!(
            payloads[0].litellm_params.api_base,
            format!("https://{MESH_IP}:{MESH_PORT}")
        );
    }

    #[test]
    fn query_and_fragment_stripped_from_api_base() {
        let provider = ModelPayloadProvider {
            provider_name: "vllm-a".into(),
            base_url: "http://10.10.0.29:8000/v1?token=abc#section".into(),
            litellm_adapter: "openai".into(),
            mesh_port: MESH_PORT,
            models: vec!["llama3-70b".into()],
            api_key: None,
        };

        let payloads =
            build_model_payloads("alice-workstation", MESH_IP, &provider).expect("payloads");

        assert_eq!(
            payloads[0].litellm_params.api_base,
            format!("http://{MESH_IP}:{MESH_PORT}/v1")
        );
        assert!(!payloads[0].litellm_params.api_base.contains('?'));
        assert!(!payloads[0].litellm_params.api_base.contains('#'));
    }

    #[test]
    fn userinfo_stripped_from_api_base() {
        let provider = ModelPayloadProvider {
            provider_name: "vllm-a".into(),
            base_url: "http://user:pass@10.10.0.29:8000/v1".into(),
            litellm_adapter: "openai".into(),
            mesh_port: MESH_PORT,
            models: vec!["llama3-70b".into()],
            api_key: None,
        };

        let payloads =
            build_model_payloads("alice-workstation", MESH_IP, &provider).expect("payloads");

        assert_eq!(
            payloads[0].litellm_params.api_base,
            format!("http://{MESH_IP}:{MESH_PORT}/v1")
        );
        assert!(!payloads[0].litellm_params.api_base.contains("user"));
        assert!(!payloads[0].litellm_params.api_base.contains("pass"));
    }

    #[test]
    fn api_key_omitted_when_not_configured() {
        let payloads = build_model_payloads(
            "alice-workstation",
            MESH_IP,
            &ollama_provider("http://10.10.0.29:11434", None),
        )
        .expect("payloads");

        assert!(payloads[0].litellm_params.api_key.is_none());
        assert!(payloads[1].litellm_params.api_key.is_none());

        let json = serde_json::to_value(&payloads[0]).expect("serialize");
        assert!(json["litellm_params"].get("api_key").is_none());
    }

    #[test]
    fn api_key_included_when_configured() {
        let provider = ModelPayloadProvider {
            provider_name: "vllm-a".into(),
            base_url: "http://10.10.0.29:8000/v1".into(),
            litellm_adapter: "openai".into(),
            mesh_port: MESH_PORT,
            models: vec!["llama3-70b".into()],
            api_key: Some(SECRET_KEY.into()),
        };

        let payloads =
            build_model_payloads("alice-workstation", MESH_IP, &provider).expect("payloads");

        assert_eq!(
            payloads[0].litellm_params.api_key.as_deref(),
            Some(SECRET_KEY)
        );
    }

    #[test]
    fn invalid_agent_name_rejected() {
        let err = build_model_payloads(
            "Alice",
            MESH_IP,
            &ollama_provider("http://10.10.0.29:11434", None),
        )
        .unwrap_err();

        assert!(matches!(err, LiteLlmModelPayloadError::Naming(_)));
        assert!(err.to_string().starts_with("agent_name:"));
        assert!(!err.to_string().contains(SECRET_KEY));
    }

    #[test]
    fn invalid_provider_name_rejected() {
        let mut provider = ollama_provider("http://10.10.0.29:11434", None);
        provider.provider_name = "Ollama".into();

        let err = build_model_payloads("alice-workstation", MESH_IP, &provider).unwrap_err();

        assert!(matches!(err, LiteLlmModelPayloadError::Naming(_)));
        assert!(err.to_string().starts_with("provider_name:"));
    }

    #[test]
    fn invalid_model_with_slash_rejected() {
        let mut provider = ollama_provider("http://10.10.0.29:11434", None);
        provider.models = vec!["org/model".into()];

        let err = build_model_payloads("alice-workstation", MESH_IP, &provider).unwrap_err();

        assert!(matches!(err, LiteLlmModelPayloadError::Naming(_)));
        assert!(err.to_string().contains("model"));
        assert!(err.to_string().contains('/'));
    }

    #[test]
    fn invalid_base_url_rejected() {
        let err = build_model_payloads(
            "alice-workstation",
            MESH_IP,
            &ollama_provider("not-a-url", None),
        )
        .unwrap_err();

        assert!(matches!(
            err,
            LiteLlmModelPayloadError::InvalidBaseUrl { .. }
        ));
        assert!(err.to_string().contains("base_url"));
    }

    #[test]
    fn prd_example_payloads() {
        let ollama = ModelPayloadProvider {
            provider_name: "ollama".into(),
            base_url: "http://10.10.0.29:11434".into(),
            litellm_adapter: "openai".into(),
            mesh_port: MESH_PORT,
            models: vec!["llama3".into(), "mistral".into()],
            api_key: None,
        };

        let ollama_payloads =
            build_model_payloads("alice-workstation", MESH_IP, &ollama).expect("ollama payloads");

        assert_eq!(ollama_payloads.len(), 2);
        assert_eq!(
            ollama_payloads[0].model_name,
            "alice-workstation/ollama/llama3"
        );
        assert_eq!(ollama_payloads[0].litellm_params.model, "openai/llama3");
        assert_eq!(
            ollama_payloads[0].litellm_params.api_base,
            format!("http://{MESH_IP}:{MESH_PORT}")
        );
        assert_eq!(
            ollama_payloads[1].model_name,
            "alice-workstation/ollama/mistral"
        );
        assert_eq!(ollama_payloads[1].litellm_params.model, "openai/mistral");

        let vllm = ModelPayloadProvider {
            provider_name: "vllm-a".into(),
            base_url: "http://10.10.0.29:8000/v1".into(),
            litellm_adapter: "openai".into(),
            mesh_port: MESH_PORT,
            models: vec!["llama3-70b".into()],
            api_key: Some(SECRET_KEY.into()),
        };

        let vllm_payloads =
            build_model_payloads("alice-workstation", MESH_IP, &vllm).expect("vllm payloads");

        assert_eq!(vllm_payloads.len(), 1);
        assert_eq!(
            vllm_payloads[0].model_name,
            "alice-workstation/vllm-a/llama3-70b"
        );
        assert_eq!(vllm_payloads[0].litellm_params.model, "openai/llama3-70b");
        assert_eq!(
            vllm_payloads[0].litellm_params.api_base,
            format!("http://{MESH_IP}:{MESH_PORT}/v1")
        );
        assert_eq!(
            vllm_payloads[0].litellm_params.api_key.as_deref(),
            Some(SECRET_KEY)
        );
    }

    #[test]
    fn payload_order_matches_declared_model_order() {
        let payloads = build_model_payloads(
            "alice-workstation",
            MESH_IP,
            &ollama_provider("http://10.10.0.29:11434", None),
        )
        .expect("payloads");

        let names: Vec<_> = payloads.iter().map(|p| p.model_name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "alice-workstation/ollama/llama3",
                "alice-workstation/ollama/mistral"
            ]
        );
    }

    #[test]
    fn debug_output_redacts_api_keys() {
        let provider = ModelPayloadProvider {
            provider_name: "vllm-a".into(),
            base_url: "http://10.10.0.29:8000/v1".into(),
            litellm_adapter: "openai".into(),
            mesh_port: MESH_PORT,
            models: vec!["llama3-70b".into()],
            api_key: Some(SECRET_KEY.into()),
        };

        let payloads =
            build_model_payloads("alice-workstation", MESH_IP, &provider).expect("payloads");

        let debug = format!("{:?}", payloads[0]);
        assert!(!debug.contains(SECRET_KEY));
        assert!(debug.contains("<redacted>"));

        let provider_debug = format!("{provider:?}");
        assert!(!provider_debug.contains(SECRET_KEY));
        assert!(provider_debug.contains("<redacted>"));
    }
}
