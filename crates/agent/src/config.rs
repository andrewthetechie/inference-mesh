//! TOML configuration loading for the agent runtime.

use std::collections::HashSet;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use common::{
    validate_model_name, validate_slug, validate_unique_models, NamingError,
};
use serde::Deserialize;
use url::Url;

/// Fully parsed agent configuration from `agent.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentConfig {
    pub agent_name: String,
    pub agent_token_path: PathBuf,
    pub agent_state_dir: PathBuf,
    pub controller: ControllerConfig,
    pub netbird: NetbirdConfig,
    pub providers: Vec<ProviderConfig>,
}

/// Controller endpoint configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControllerConfig {
    pub public_url: String,
    pub mesh_url: String,
}

/// NetBird management endpoint configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetbirdConfig {
    pub management_url: String,
}

/// One configured provider declared in `[[provider]]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderConfig {
    pub name: String,
    pub base_url: String,
    pub litellm_adapter: String,
    pub models: Vec<String>,
    pub health_url: Option<String>,
    pub api_key: Option<String>,
    pub mesh_port: Option<u16>,
}

/// Errors encountered while loading agent configuration from disk.
#[derive(Debug)]
pub enum ConfigLoadError {
    ReadFile {
        path: PathBuf,
        source: std::io::Error,
    },
    ParseToml {
        path: PathBuf,
        source: toml::de::Error,
    },
}

impl fmt::Display for ConfigLoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ReadFile { path, source } => {
                write!(f, "failed to read config {}: {source}", path.display())
            }
            Self::ParseToml { path, source } => {
                write!(f, "failed to parse config {}: {source}", path.display())
            }
        }
    }
}

impl std::error::Error for ConfigLoadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::ReadFile { source, .. } => Some(source),
            Self::ParseToml { source, .. } => Some(source),
        }
    }
}

/// Agent configuration that has passed semantic validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedAgentConfig(AgentConfig);

impl ValidatedAgentConfig {
    /// Returns a reference to the validated configuration.
    pub fn inner(&self) -> &AgentConfig {
        &self.0
    }

    /// Consumes the wrapper and returns the underlying configuration.
    pub fn into_inner(self) -> AgentConfig {
        self.0
    }
}

/// Semantic validation error for agent configuration.
///
/// Error messages identify the failing field or provider context and never echo
/// secret values such as provider API keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigValidationError {
    Field {
        field: String,
        message: String,
    },
    Provider {
        provider_name: String,
        field: String,
        message: String,
    },
    DuplicateProviderName {
        provider_name: String,
    },
}

impl fmt::Display for ConfigValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Field { field, message } => write!(f, "{field}: {message}"),
            Self::Provider {
                provider_name,
                field,
                message,
            } => write!(f, "provider {provider_name} {field}: {message}"),
            Self::DuplicateProviderName { provider_name } => {
                write!(f, "duplicate provider name: {provider_name}")
            }
        }
    }
}

impl std::error::Error for ConfigValidationError {}

/// Validate semantic rules on a loaded [`AgentConfig`].
pub fn validate_config(config: AgentConfig) -> Result<ValidatedAgentConfig, ConfigValidationError> {
    validate_slug("agent_name", &config.agent_name).map_err(field_error)?;

    let mut seen_provider_names = HashSet::with_capacity(config.providers.len());
    for provider in &config.providers {
        if !seen_provider_names.insert(provider.name.as_str()) {
            return Err(ConfigValidationError::DuplicateProviderName {
                provider_name: provider.name.clone(),
            });
        }
    }

    for provider in &config.providers {
        validate_provider(provider)?;
    }

    Ok(ValidatedAgentConfig(config))
}

fn field_error(err: NamingError) -> ConfigValidationError {
    ConfigValidationError::Field {
        field: err.field,
        message: err.message,
    }
}

fn provider_error(provider_name: &str, field: &str, message: impl Into<String>) -> ConfigValidationError {
    ConfigValidationError::Provider {
        provider_name: provider_name.to_owned(),
        field: field.to_owned(),
        message: message.into(),
    }
}

fn provider_naming_error(provider_name: &str, err: NamingError) -> ConfigValidationError {
    ConfigValidationError::Provider {
        provider_name: provider_name.to_owned(),
        field: err.field,
        message: err.message,
    }
}

fn validate_provider(provider: &ProviderConfig) -> Result<(), ConfigValidationError> {
    validate_slug("provider_name", &provider.name)
        .map_err(|err| provider_naming_error(&provider.name, err))?;

    validate_full_url("base_url", &provider.base_url)
        .map_err(|message| provider_error(&provider.name, "base_url", message))?;

    if let Some(health_url) = &provider.health_url {
        validate_full_url("health_url", health_url)
            .map_err(|message| provider_error(&provider.name, "health_url", message))?;
    }

    if let Some(mesh_port) = provider.mesh_port {
        if mesh_port == 0 {
            return Err(provider_error(
                &provider.name,
                "mesh_port",
                "must be between 1 and 65535",
            ));
        }
    }

    for model in &provider.models {
        validate_model_name(model)
            .map_err(|err| provider_naming_error(&provider.name, err))?;
    }

    validate_unique_models(&provider.models)
        .map_err(|err| provider_naming_error(&provider.name, err))?;

    Ok(())
}

fn validate_full_url(_field: &str, value: &str) -> Result<(), String> {
    const MESSAGE: &str = "must be a full URL with scheme and host";

    let url = Url::parse(value).map_err(|_| MESSAGE.to_owned())?;
    if url.scheme().is_empty() || url.host().is_none() {
        return Err(MESSAGE.to_owned());
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
struct RawAgentConfig {
    agent_name: String,
    agent_token_path: String,
    agent_state_dir: String,
    controller: RawControllerConfig,
    netbird: RawNetbirdConfig,
    #[serde(default)]
    provider: Vec<RawProviderConfig>,
}

#[derive(Debug, Deserialize)]
struct RawControllerConfig {
    public_url: String,
    mesh_url: String,
}

#[derive(Debug, Deserialize)]
struct RawNetbirdConfig {
    management_url: String,
}

#[derive(Debug, Deserialize)]
struct RawProviderConfig {
    name: String,
    base_url: String,
    litellm_adapter: String,
    models: Vec<String>,
    #[serde(default)]
    health_url: Option<String>,
    #[serde(default)]
    api_key: Option<String>,
    #[serde(default)]
    mesh_port: Option<u16>,
}

/// Load and parse agent configuration from a TOML file.
pub fn load_config(path: impl AsRef<Path>) -> Result<AgentConfig, ConfigLoadError> {
    let path = path.as_ref();
    let contents = fs::read_to_string(path).map_err(|source| ConfigLoadError::ReadFile {
        path: path.to_path_buf(),
        source,
    })?;
    parse_config_str(&contents, path)
}

fn parse_config_str(contents: &str, path: &Path) -> Result<AgentConfig, ConfigLoadError> {
    let raw: RawAgentConfig =
        toml::from_str(contents).map_err(|source| ConfigLoadError::ParseToml {
            path: path.to_path_buf(),
            source,
        })?;

    Ok(AgentConfig {
        agent_name: raw.agent_name,
        agent_token_path: PathBuf::from(raw.agent_token_path),
        agent_state_dir: PathBuf::from(raw.agent_state_dir),
        controller: ControllerConfig {
            public_url: raw.controller.public_url,
            mesh_url: raw.controller.mesh_url,
        },
        netbird: NetbirdConfig {
            management_url: raw.netbird.management_url,
        },
        providers: raw
            .provider
            .into_iter()
            .map(|provider| ProviderConfig {
                name: provider.name,
                base_url: provider.base_url,
                litellm_adapter: provider.litellm_adapter,
                models: provider.models,
                health_url: provider.health_url,
                api_key: provider.api_key,
                mesh_port: provider.mesh_port,
            })
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    use tempfile::NamedTempFile;

    const PRD_EXAMPLE: &str = r#"
agent_name = "alice-workstation"
agent_token_path = "/etc/llm-router/agent-token"
agent_state_dir = "/var/lib/llm-router-agent"

[controller]
public_url = "https://controller.example.com"
mesh_url = "http://100.64.0.1:7700"

[netbird]
management_url = "https://netbird.example.com"

[[provider]]
name = "ollama"
base_url = "http://10.10.0.29:11434"
litellm_adapter = "openai"
models = ["llama3", "mistral"]
health_url = "http://10.10.0.29:11434/api/tags"

[[provider]]
name = "vllm-a"
base_url = "http://10.10.0.29:8000/v1"
litellm_adapter = "openai"
models = ["llama3-70b"]
api_key = "replace-me"
"#;

    fn write_config(contents: &str) -> NamedTempFile {
        let mut file = NamedTempFile::new().expect("temp file");
        file.write_all(contents.as_bytes()).expect("write config");
        file
    }

    #[test]
    fn config_parses_prd_example() {
        let file = write_config(PRD_EXAMPLE);
        let config = load_config(file.path()).expect("load config");

        assert_eq!(config.agent_name, "alice-workstation");
        assert_eq!(
            config.agent_token_path,
            PathBuf::from("/etc/llm-router/agent-token")
        );
        assert_eq!(
            config.agent_state_dir,
            PathBuf::from("/var/lib/llm-router-agent")
        );
        assert_eq!(
            config.controller.public_url,
            "https://controller.example.com"
        );
        assert_eq!(config.controller.mesh_url, "http://100.64.0.1:7700");
        assert_eq!(
            config.netbird.management_url,
            "https://netbird.example.com"
        );
        assert_eq!(config.providers.len(), 2);

        let ollama = &config.providers[0];
        assert_eq!(ollama.name, "ollama");
        assert_eq!(ollama.base_url, "http://10.10.0.29:11434");
        assert_eq!(ollama.litellm_adapter, "openai");
        assert_eq!(ollama.models, vec!["llama3", "mistral"]);
        assert_eq!(
            ollama.health_url.as_deref(),
            Some("http://10.10.0.29:11434/api/tags")
        );
        assert_eq!(ollama.api_key, None);
        assert_eq!(ollama.mesh_port, None);

        let vllm = &config.providers[1];
        assert_eq!(vllm.name, "vllm-a");
        assert_eq!(vllm.base_url, "http://10.10.0.29:8000/v1");
        assert_eq!(vllm.models, vec!["llama3-70b"]);
        assert_eq!(vllm.api_key.as_deref(), Some("replace-me"));
        assert_eq!(vllm.health_url, None);
        assert_eq!(vllm.mesh_port, None);
    }

    #[test]
    fn config_preserves_provider_order() {
        let file = write_config(
            r#"
agent_name = "alice-workstation"
agent_token_path = "/etc/llm-router/agent-token"
agent_state_dir = "/var/lib/llm-router-agent"

[controller]
public_url = "https://controller.example.com"
mesh_url = "http://100.64.0.1:7700"

[netbird]
management_url = "https://netbird.example.com"

[[provider]]
name = "first"
base_url = "http://10.0.0.1:1"
litellm_adapter = "openai"
models = ["a"]

[[provider]]
name = "second"
base_url = "http://10.0.0.2:2"
litellm_adapter = "openai"
models = ["b"]

[[provider]]
name = "third"
base_url = "http://10.0.0.3:3"
litellm_adapter = "openai"
models = ["c"]
"#,
        );

        let config = load_config(file.path()).expect("load config");
        let names: Vec<_> = config.providers.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["first", "second", "third"]);
    }

    #[test]
    fn config_preserves_path_prefix_in_base_url() {
        let file = write_config(
            r#"
agent_name = "alice-workstation"
agent_token_path = "/etc/llm-router/agent-token"
agent_state_dir = "/var/lib/llm-router-agent"

[controller]
public_url = "https://controller.example.com"
mesh_url = "http://100.64.0.1:7700"

[netbird]
management_url = "https://netbird.example.com"

[[provider]]
name = "vllm-a"
base_url = "http://10.10.0.29:8000/v1/chat"
litellm_adapter = "openai"
models = ["llama3-70b"]
"#,
        );

        let config = load_config(file.path()).expect("load config");
        assert_eq!(
            config.providers[0].base_url,
            "http://10.10.0.29:8000/v1/chat"
        );
    }

    #[test]
    fn config_defaults_optional_provider_fields() {
        let file = write_config(
            r#"
agent_name = "alice-workstation"
agent_token_path = "/etc/llm-router/agent-token"
agent_state_dir = "/var/lib/llm-router-agent"

[controller]
public_url = "https://controller.example.com"
mesh_url = "http://100.64.0.1:7700"

[netbird]
management_url = "https://netbird.example.com"

[[provider]]
name = "ollama"
base_url = "http://10.10.0.29:11434"
litellm_adapter = "openai"
models = ["llama3"]
"#,
        );

        let provider = &load_config(file.path()).expect("load config").providers[0];
        assert_eq!(provider.health_url, None);
        assert_eq!(provider.api_key, None);
        assert_eq!(provider.mesh_port, None);
    }

    #[test]
    fn config_parses_optional_mesh_port() {
        let file = write_config(
            r#"
agent_name = "alice-workstation"
agent_token_path = "/etc/llm-router/agent-token"
agent_state_dir = "/var/lib/llm-router-agent"

[controller]
public_url = "https://controller.example.com"
mesh_url = "http://100.64.0.1:7700"

[netbird]
management_url = "https://netbird.example.com"

[[provider]]
name = "vllm-a"
base_url = "http://10.10.0.29:8000/v1"
litellm_adapter = "openai"
models = ["llama3-70b"]
mesh_port = 20042
"#,
        );

        let provider = &load_config(file.path()).expect("load config").providers[0];
        assert_eq!(provider.mesh_port, Some(20042));
    }

    #[test]
    fn config_rejects_invalid_toml_syntax() {
        let file = write_config(
            r#"
agent_name = "alice-workstation"
[[provider
"#,
        );

        let err = load_config(file.path()).expect_err("invalid toml");
        assert!(matches!(err, ConfigLoadError::ParseToml { .. }));
    }

    #[test]
    fn config_rejects_missing_required_field() {
        let file = write_config(
            r#"
agent_name = "alice-workstation"
agent_token_path = "/etc/llm-router/agent-token"
agent_state_dir = "/var/lib/llm-router-agent"

[controller]
public_url = "https://controller.example.com"
mesh_url = "http://100.64.0.1:7700"

[netbird]
management_url = "https://netbird.example.com"

[[provider]]
name = "ollama"
base_url = "http://10.10.0.29:11434"
litellm_adapter = "openai"
"#,
        );

        let err = load_config(file.path()).expect_err("missing models");
        assert!(matches!(err, ConfigLoadError::ParseToml { .. }));
    }

    #[test]
    fn config_does_not_reject_duplicate_provider_names() {
        let file = write_config(
            r#"
agent_name = "alice-workstation"
agent_token_path = "/etc/llm-router/agent-token"
agent_state_dir = "/var/lib/llm-router-agent"

[controller]
public_url = "https://controller.example.com"
mesh_url = "http://100.64.0.1:7700"

[netbird]
management_url = "https://netbird.example.com"

[[provider]]
name = "ollama"
base_url = "http://10.10.0.29:11434"
litellm_adapter = "openai"
models = ["llama3"]

[[provider]]
name = "ollama"
base_url = "http://10.10.0.30:11434"
litellm_adapter = "openai"
models = ["mistral"]
"#,
        );

        let config = load_config(file.path()).expect("semantic validation deferred");
        assert_eq!(config.providers.len(), 2);
        assert_eq!(config.providers[0].name, "ollama");
        assert_eq!(config.providers[1].name, "ollama");
    }

    #[test]
    fn config_does_not_reject_invalid_slug() {
        let file = write_config(
            r#"
agent_name = "INVALID NAME"
agent_token_path = "/etc/llm-router/agent-token"
agent_state_dir = "/var/lib/llm-router-agent"

[controller]
public_url = "https://controller.example.com"
mesh_url = "http://100.64.0.1:7700"

[netbird]
management_url = "https://netbird.example.com"

[[provider]]
name = "ollama"
base_url = "http://10.10.0.29:11434"
litellm_adapter = "openai"
models = ["llama3"]
"#,
        );

        let config = load_config(file.path()).expect("slug validation deferred");
        assert_eq!(config.agent_name, "INVALID NAME");
    }

    #[test]
    fn config_rejects_missing_config_file() {
        let err = load_config("/tmp/does-not-exist-llm-router-agent-config.toml")
            .expect_err("missing file");
        assert!(matches!(err, ConfigLoadError::ReadFile { .. }));
    }
}

#[cfg(test)]
mod validation {
    use super::*;

    fn base_config(agent_name: &str, providers: Vec<ProviderConfig>) -> AgentConfig {
        AgentConfig {
            agent_name: agent_name.to_owned(),
            agent_token_path: PathBuf::from("/etc/llm-router/agent-token"),
            agent_state_dir: PathBuf::from("/var/lib/llm-router-agent"),
            controller: ControllerConfig {
                public_url: "https://controller.example.com".to_owned(),
                mesh_url: "http://100.64.0.1:7700".to_owned(),
            },
            netbird: NetbirdConfig {
                management_url: "https://netbird.example.com".to_owned(),
            },
            providers,
        }
    }

    fn provider(
        name: &str,
        base_url: &str,
        models: Vec<&str>,
        health_url: Option<&str>,
        mesh_port: Option<u16>,
        api_key: Option<&str>,
    ) -> ProviderConfig {
        ProviderConfig {
            name: name.to_owned(),
            base_url: base_url.to_owned(),
            litellm_adapter: "openai".to_owned(),
            models: models.into_iter().map(str::to_owned).collect(),
            health_url: health_url.map(str::to_owned),
            api_key: api_key.map(str::to_owned),
            mesh_port,
        }
    }

    #[test]
    fn validates_prd_example_config() {
        let prd_example = r#"
agent_name = "alice-workstation"
agent_token_path = "/etc/llm-router/agent-token"
agent_state_dir = "/var/lib/llm-router-agent"

[controller]
public_url = "https://controller.example.com"
mesh_url = "http://100.64.0.1:7700"

[netbird]
management_url = "https://netbird.example.com"

[[provider]]
name = "ollama"
base_url = "http://10.10.0.29:11434"
litellm_adapter = "openai"
models = ["llama3", "mistral"]
health_url = "http://10.10.0.29:11434/api/tags"

[[provider]]
name = "vllm-a"
base_url = "http://10.10.0.29:8000/v1"
litellm_adapter = "openai"
models = ["llama3-70b"]
api_key = "replace-me"
"#;
        let mut file = tempfile::NamedTempFile::new().expect("temp file");
        std::io::Write::write_all(&mut file, prd_example.as_bytes()).expect("write config");
        let config = load_config(file.path()).expect("load config");
        let validated = validate_config(config).expect("validate config");
        assert_eq!(validated.inner().agent_name, "alice-workstation");
        assert_eq!(validated.inner().providers.len(), 2);
        assert_eq!(validated.inner().providers[0].name, "ollama");
        assert_eq!(validated.inner().providers[1].name, "vllm-a");
    }

    #[test]
    fn rejects_invalid_agent_name() {
        let config = base_config(
            "INVALID NAME",
            vec![provider(
                "ollama",
                "http://10.10.0.29:11434",
                vec!["llama3"],
                None,
                None,
                None,
            )],
        );

        let err = validate_config(config).expect_err("invalid agent name");
        assert!(matches!(err, ConfigValidationError::Field { .. }));
        assert!(err.to_string().contains("agent_name"));
        assert!(!err.to_string().contains("INVALID NAME"));
    }

    #[test]
    fn rejects_duplicate_provider_names() {
        let config = base_config(
            "alice-workstation",
            vec![
                provider(
                    "ollama",
                    "http://10.10.0.29:11434",
                    vec!["llama3"],
                    None,
                    None,
                    None,
                ),
                provider(
                    "ollama",
                    "http://10.10.0.30:11434",
                    vec!["mistral"],
                    None,
                    None,
                    None,
                ),
            ],
        );

        let err = validate_config(config).expect_err("duplicate provider names");
        assert!(matches!(
            err,
            ConfigValidationError::DuplicateProviderName { .. }
        ));
        assert!(err.to_string().contains("duplicate provider name"));
        assert!(err.to_string().contains("ollama"));
    }

    #[test]
    fn rejects_duplicate_models_within_provider() {
        let config = base_config(
            "alice-workstation",
            vec![provider(
                "ollama",
                "http://10.10.0.29:11434",
                vec!["llama3", "llama3"],
                None,
                None,
                None,
            )],
        );

        let err = validate_config(config).expect_err("duplicate models");
        assert!(matches!(err, ConfigValidationError::Provider { .. }));
        assert!(err.to_string().contains("provider ollama"));
        assert!(err.to_string().contains("model"));
        assert!(err.to_string().contains("duplicate"));
    }

    #[test]
    fn allows_same_model_under_different_providers() {
        let config = base_config(
            "alice-workstation",
            vec![
                provider(
                    "ollama",
                    "http://10.10.0.29:11434",
                    vec!["llama3"],
                    None,
                    None,
                    None,
                ),
                provider(
                    "vllm-a",
                    "http://10.10.0.29:8000/v1",
                    vec!["llama3"],
                    None,
                    None,
                    None,
                ),
            ],
        );

        validate_config(config).expect("same model under different providers");
    }

    #[test]
    fn rejects_base_url_without_scheme_and_host() {
        let cases = [
            ("not-a-url", "must be a full URL"),
            ("/relative/path", "must be a full URL"),
            ("http://", "must be a full URL"),
        ];

        for (base_url, expected_fragment) in cases {
            let config = base_config(
                "alice-workstation",
                vec![provider("ollama", base_url, vec!["llama3"], None, None, None)],
            );

            let err = validate_config(config).expect_err("invalid base_url");
            assert!(matches!(err, ConfigValidationError::Provider { .. }));
            let message = err.to_string();
            assert!(message.contains("provider ollama"));
            assert!(message.contains("base_url"));
            assert!(message.contains(expected_fragment));
            assert!(!message.contains(base_url), "must not echo URL value: {message}");
        }
    }

    #[test]
    fn rejects_relative_health_url() {
        let config = base_config(
            "alice-workstation",
            vec![provider(
                "ollama",
                "http://10.10.0.29:11434",
                vec!["llama3"],
                Some("/api/tags"),
                None,
                None,
            )],
        );

        let err = validate_config(config).expect_err("relative health_url");
        assert!(matches!(err, ConfigValidationError::Provider { .. }));
        let message = err.to_string();
        assert!(message.contains("provider ollama"));
        assert!(message.contains("health_url"));
        assert!(!message.contains("/api/tags"), "must not echo URL value: {message}");
    }

    #[test]
    fn rejects_mesh_port_zero() {
        let config = base_config(
            "alice-workstation",
            vec![provider(
                "vllm-a",
                "http://10.10.0.29:8000/v1",
                vec!["llama3-70b"],
                None,
                Some(0),
                None,
            )],
        );

        let err = validate_config(config).expect_err("mesh_port zero");
        assert!(matches!(err, ConfigValidationError::Provider { .. }));
        let message = err.to_string();
        assert!(message.contains("provider vllm-a"));
        assert!(message.contains("mesh_port"));
        assert!(message.contains("65535"));
    }

    #[test]
    fn accepts_valid_mesh_port() {
        let config = base_config(
            "alice-workstation",
            vec![provider(
                "vllm-a",
                "http://10.10.0.29:8000/v1",
                vec!["llama3-70b"],
                None,
                Some(20042),
                None,
            )],
        );

        validate_config(config).expect("valid mesh_port");
    }

    #[test]
    fn preserves_provider_order_after_validation() {
        let config = base_config(
            "alice-workstation",
            vec![
                provider(
                    "first",
                    "http://10.0.0.1:1",
                    vec!["a"],
                    None,
                    None,
                    None,
                ),
                provider(
                    "second",
                    "http://10.0.0.2:2",
                    vec!["b"],
                    None,
                    None,
                    None,
                ),
                provider(
                    "third",
                    "http://10.0.0.3:3",
                    vec!["c"],
                    None,
                    None,
                    None,
                ),
            ],
        );

        let validated = validate_config(config).expect("validate config");
        let names: Vec<_> = validated
            .inner()
            .providers
            .iter()
            .map(|p| p.name.as_str())
            .collect();
        assert_eq!(names, vec!["first", "second", "third"]);
    }

    #[test]
    fn semantic_validation_errors_are_distinct_from_loader_errors() {
        let load_err = load_config("/tmp/does-not-exist-llm-router-agent-config.toml")
            .expect_err("missing file");
        assert!(matches!(load_err, ConfigLoadError::ReadFile { .. }));

        let validation_err = validate_config(base_config("INVALID NAME", vec![])).expect_err("bad slug");
        assert!(matches!(validation_err, ConfigValidationError::Field { .. }));
        assert_ne!(
            std::any::type_name_of_val(&load_err),
            std::any::type_name_of_val(&validation_err)
        );
    }

    #[test]
    fn error_messages_do_not_expose_provider_api_keys() {
        let secret = "sk_SUPER_SECRET_provider_key";
        let config = base_config(
            "alice-workstation",
            vec![provider(
                "ollama",
                "not-a-url",
                vec!["llama3"],
                None,
                None,
                Some(secret),
            )],
        );

        let err = validate_config(config).expect_err("invalid base_url with secret present");
        let message = err.to_string();
        assert!(!message.contains(secret));
        assert!(!message.contains("SUPER_SECRET"));
        assert!(message.contains("provider ollama"));
        assert!(message.contains("base_url"));
    }
}
