//! Agent configuration (PRD-004 IM-1).
//!
//! Parses a TOML config file and validates required fields. Supports clap flag
//! overrides via the `Args` struct in `main.rs`.

use std::collections::HashSet;
use std::fs;

use common::registration::BackendType;
use serde::Deserialize;
use thiserror::Error;

/// A single backend declaration from the config file.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct Backend {
    pub name: String,
    #[serde(rename = "type")]
    pub backend_type: BackendType,
    pub port: u16,
    pub model: String,
}

/// Full agent configuration parsed from TOML.
#[derive(Debug, Clone, Deserialize)]
pub struct Config {
    pub control_plane_url: String,
    pub control_plane_token: String,
    pub netbird_management_url: String,
    pub host: String,
    #[serde(default = "default_log_level")]
    pub log_level: String,
    #[serde(default)]
    pub backends: Vec<Backend>,
}

fn default_log_level() -> String {
    "info".to_string()
}

/// Errors that can occur during config loading or validation.
#[derive(Error, Debug)]
pub enum ConfigError {
    #[error("failed to read config file: {0}")]
    Io(#[from] std::io::Error),

    #[error("failed to parse config: {0}")]
    Parse(String),

    #[error("control_plane_url must not be empty")]
    EmptyControlPlaneUrl,

    #[error("control_plane_token must not be empty")]
    EmptyControlPlaneToken,

    #[error("host must not be empty")]
    EmptyHost,

    #[error("backend name must not be empty")]
    EmptyBackendName,

    #[error("duplicate backend name: {0}")]
    DuplicateBackendName(String),

    #[error("backend port must not be 0")]
    InvalidPort,
}

impl Config {
    /// Load configuration from a TOML file at the given path.
    ///
    /// On Unix, emits a `tracing::warn!` if the file mode is more permissive than `0600`.
    pub fn load(path: &str) -> Result<Self, ConfigError> {
        let content = fs::read_to_string(path)?;
        let config: Config =
            toml::from_str(&content).map_err(|e| ConfigError::Parse(e.to_string()))?;

        #[cfg(unix)]
        {
            if is_file_mode_permissive(path) {
                tracing::warn!(
                    "config file '{}' has permissive file permissions (more than 0600); \
                     it contains a secret token",
                    path
                );
            }
        }

        Ok(config)
    }

    /// Validate the configuration. Returns `Ok(())` or the first validation error.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.control_plane_url.is_empty() {
            return Err(ConfigError::EmptyControlPlaneUrl);
        }
        if self.control_plane_token.is_empty() {
            return Err(ConfigError::EmptyControlPlaneToken);
        }
        if self.host.is_empty() {
            return Err(ConfigError::EmptyHost);
        }

        let mut seen = HashSet::new();
        for backend in &self.backends {
            if backend.name.is_empty() {
                return Err(ConfigError::EmptyBackendName);
            }
            if !seen.insert(&backend.name) {
                return Err(ConfigError::DuplicateBackendName(backend.name.clone()));
            }
            if backend.port == 0 {
                return Err(ConfigError::InvalidPort);
            }
        }

        if self.backends.is_empty() {
            tracing::warn!("no backends configured; the agent will register with an empty backend list");
        }

        Ok(())
    }
}

/// Returns `true` if the file at `path` has permissions more permissive than `0600`.
///
/// Only meaningful on Unix. On non-Unix platforms always returns `false`.
#[cfg(unix)]
pub fn is_file_mode_permissive(path: &str) -> bool {
    use std::os::unix::fs::MetadataExt;
    match fs::metadata(path) {
        Ok(meta) => {
            let mode = meta.mode() & 0o777;
            mode > 0o600
        }
        Err(_) => false,
    }
}

#[cfg(not(unix))]
pub fn is_file_mode_permissive(_path: &str) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_toml() -> &'static str {
        r#"
control_plane_url     = "https://cp.example.com"
control_plane_token   = "ri_live_test123"
netbird_management_url = "https://netbird.example.com"
host                  = "strix"
log_level             = "debug"

[[backends]]
name  = "llamacpp-7b"
type  = "llamacpp"
port  = 8081
model = "qwen2.5-7b"

[[backends]]
name  = "vllm-70b"
type  = "vllm"
port  = 8082
model = "llama3-70b"
"#
    }

    #[test]
    fn parse_valid_toml() {
        let config: Config = toml::from_str(valid_toml()).expect("should parse");

        assert_eq!(config.control_plane_url, "https://cp.example.com");
        assert_eq!(config.control_plane_token, "ri_live_test123");
        assert_eq!(config.netbird_management_url, "https://netbird.example.com");
        assert_eq!(config.host, "strix");
        assert_eq!(config.log_level, "debug");

        assert_eq!(config.backends.len(), 2);
        assert_eq!(config.backends[0].name, "llamacpp-7b");
        assert_eq!(config.backends[0].backend_type, BackendType::Llamacpp);
        assert_eq!(config.backends[0].port, 8081);
        assert_eq!(config.backends[0].model, "qwen2.5-7b");

        assert_eq!(config.backends[1].name, "vllm-70b");
        assert_eq!(config.backends[1].backend_type, BackendType::Vllm);
        assert_eq!(config.backends[1].port, 8082);
        assert_eq!(config.backends[1].model, "llama3-70b");
    }

    #[test]
    fn parse_unknown_backend_type_fails() {
        let toml_str = r#"
control_plane_url     = "https://cp.example.com"
control_plane_token   = "ri_live_test123"
netbird_management_url = "https://netbird.example.com"
host                  = "strix"

[[backends]]
name  = "bad"
type  = "unknown"
port  = 8081
model = "m"
"#;
        let result: Result<Config, _> = toml::from_str(toml_str);
        assert!(result.is_err());
    }

    #[test]
    fn validate_duplicate_backend_name_fails() {
        let toml_str = r#"
control_plane_url     = "https://cp.example.com"
control_plane_token   = "ri_live_test123"
netbird_management_url = "https://netbird.example.com"
host                  = "strix"

[[backends]]
name  = "dup"
type  = "llamacpp"
port  = 8081
model = "m"

[[backends]]
name  = "dup"
type  = "vllm"
port  = 8082
model = "m"
"#;
        let config: Config = toml::from_str(toml_str).expect("should parse");
        let err = config.validate().expect_err("should fail validation");
        assert!(matches!(err, ConfigError::DuplicateBackendName(_)));
    }

    #[test]
    fn validate_empty_host_fails() {
        let toml_str = r#"
control_plane_url     = "https://cp.example.com"
control_plane_token   = "ri_live_test123"
netbird_management_url = "https://netbird.example.com"
host                  = ""
"#;
        let config: Config = toml::from_str(toml_str).expect("should parse");
        let err = config.validate().expect_err("should fail validation");
        assert!(matches!(err, ConfigError::EmptyHost));
    }

    #[test]
    fn validate_empty_control_plane_url_fails() {
        let toml_str = r#"
control_plane_url     = ""
control_plane_token   = "ri_live_test123"
netbird_management_url = "https://netbird.example.com"
host                  = "strix"
"#;
        let config: Config = toml::from_str(toml_str).expect("should parse");
        let err = config.validate().expect_err("should fail validation");
        assert!(matches!(err, ConfigError::EmptyControlPlaneUrl));
    }

    #[test]
    fn validate_empty_control_plane_token_fails() {
        let toml_str = r#"
control_plane_url     = "https://cp.example.com"
control_plane_token   = ""
netbird_management_url = "https://netbird.example.com"
host                  = "strix"
"#;
        let config: Config = toml::from_str(toml_str).expect("should parse");
        let err = config.validate().expect_err("should fail validation");
        assert!(matches!(err, ConfigError::EmptyControlPlaneToken));
    }

    #[test]
    fn validate_empty_backend_name_fails() {
        let toml_str = r#"
control_plane_url     = "https://cp.example.com"
control_plane_token   = "ri_live_test123"
netbird_management_url = "https://netbird.example.com"
host                  = "strix"

[[backends]]
name  = ""
type  = "llamacpp"
port  = 8081
model = "m"
"#;
        let config: Config = toml::from_str(toml_str).expect("should parse");
        let err = config.validate().expect_err("should fail validation");
        assert!(matches!(err, ConfigError::EmptyBackendName));
    }

    #[test]
    fn validate_port_zero_fails() {
        let toml_str = r#"
control_plane_url     = "https://cp.example.com"
control_plane_token   = "ri_live_test123"
netbird_management_url = "https://netbird.example.com"
host                  = "strix"

[[backends]]
name  = "backend-a"
type  = "llamacpp"
port  = 0
model = "m"
"#;
        let config: Config = toml::from_str(toml_str).expect("should parse");
        let err = config.validate().expect_err("should fail validation");
        assert!(matches!(err, ConfigError::InvalidPort));
    }

    #[test]
    fn validate_zero_backends_warns_but_passes() {
        let toml_str = r#"
control_plane_url     = "https://cp.example.com"
control_plane_token   = "ri_live_test123"
netbird_management_url = "https://netbird.example.com"
host                  = "strix"
"#;
        let config: Config = toml::from_str(toml_str).expect("should parse");
        assert!(config.validate().is_ok());
    }

    #[test]
    fn default_log_level_is_info() {
        let toml_str = r#"
control_plane_url     = "https://cp.example.com"
control_plane_token   = "ri_live_test123"
netbird_management_url = "https://netbird.example.com"
host                  = "strix"
"#;
        let config: Config = toml::from_str(toml_str).expect("should parse");
        assert_eq!(config.log_level, "info");
    }

    #[cfg(unix)]
    mod unix_tests {
        use super::*;
        use std::os::unix::prelude::PermissionsExt;
        use tempfile::NamedTempFile;

        #[test]
        fn permissive_mode_0644_returns_true() {
            let file = NamedTempFile::new().expect("create temp file");
            let path = file.path();
            fs::set_permissions(path, std::fs::Permissions::from_mode(0o644))
                .expect("chmod 0644");
            assert!(is_file_mode_permissive(path.to_str().unwrap()));
        }

        #[test]
        fn restrictive_mode_0600_returns_false() {
            let file = NamedTempFile::new().expect("create temp file");
            let path = file.path();
            fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
                .expect("chmod 0600");
            assert!(!is_file_mode_permissive(path.to_str().unwrap()));
        }
    }
}
