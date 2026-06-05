use std::fs;

use serde::Deserialize;
use thiserror::Error;

/// Full metering-proxy configuration parsed from TOML.
#[derive(Debug, Clone, Deserialize)]
pub struct Config {
    pub control_plane_url: String,
    pub netbird_management_url: String,
    pub netbird_setup_key: String,
    pub bind: String,
    pub device_name: String,
    #[serde(default = "default_route_poll_interval_secs")]
    pub route_poll_interval_secs: u64,
}

fn default_route_poll_interval_secs() -> u64 {
    3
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

    #[error("netbird_management_url must not be empty")]
    EmptyNetbirdManagementUrl,

    #[error("netbird_setup_key must not be empty")]
    EmptyNetbirdSetupKey,

    #[error("bind must not be empty")]
    EmptyBind,

    #[error("device_name must not be empty")]
    EmptyDeviceName,
}

impl Config {
    /// Load configuration from a TOML file at the given path.
    pub fn load(path: &str) -> Result<Self, ConfigError> {
        let content = fs::read_to_string(path)?;
        let config: Config =
            toml::from_str(&content).map_err(|e| ConfigError::Parse(e.to_string()))?;
        Ok(config)
    }

    /// Validate the configuration. Returns `Ok(())` or the first validation error.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.control_plane_url.is_empty() {
            return Err(ConfigError::EmptyControlPlaneUrl);
        }
        if self.netbird_management_url.is_empty() {
            return Err(ConfigError::EmptyNetbirdManagementUrl);
        }
        if self.netbird_setup_key.is_empty() {
            return Err(ConfigError::EmptyNetbirdSetupKey);
        }
        if self.bind.is_empty() {
            return Err(ConfigError::EmptyBind);
        }
        if self.device_name.is_empty() {
            return Err(ConfigError::EmptyDeviceName);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_toml() -> &'static str {
        r#"
control_plane_url        = "http://localhost:8080"
netbird_management_url   = "https://netbird.example.com"
netbird_setup_key        = "sk-test-123"
bind                     = "0.0.0.0:8081"
device_name              = "proxy-node"
route_poll_interval_secs = 5
"#
    }

    #[test]
    fn parse_valid_toml() {
        let config: Config = toml::from_str(valid_toml()).expect("should parse");

        assert_eq!(config.control_plane_url, "http://localhost:8080");
        assert_eq!(config.netbird_management_url, "https://netbird.example.com");
        assert_eq!(config.netbird_setup_key, "sk-test-123");
        assert_eq!(config.bind, "0.0.0.0:8081");
        assert_eq!(config.device_name, "proxy-node");
        assert_eq!(config.route_poll_interval_secs, 5);
    }

    #[test]
    fn default_route_poll_interval_is_3() {
        let toml_str = r#"
control_plane_url        = "http://localhost:8080"
netbird_management_url   = "https://netbird.example.com"
netbird_setup_key        = "sk-test-123"
bind                     = "0.0.0.0:8081"
device_name              = "proxy-node"
"#;
        let config: Config = toml::from_str(toml_str).expect("should parse");
        assert_eq!(config.route_poll_interval_secs, 3);
    }

    #[test]
    fn validate_empty_control_plane_url_fails() {
        let toml_str = r#"
control_plane_url        = ""
netbird_management_url   = "https://netbird.example.com"
netbird_setup_key        = "sk-test-123"
bind                     = "0.0.0.0:8081"
device_name              = "proxy-node"
"#;
        let config: Config = toml::from_str(toml_str).expect("should parse");
        let err = config.validate().expect_err("should fail validation");
        assert!(matches!(err, ConfigError::EmptyControlPlaneUrl));
    }

    #[test]
    fn validate_empty_netbird_management_url_fails() {
        let toml_str = r#"
control_plane_url        = "http://localhost:8080"
netbird_management_url   = ""
netbird_setup_key        = "sk-test-123"
bind                     = "0.0.0.0:8081"
device_name              = "proxy-node"
"#;
        let config: Config = toml::from_str(toml_str).expect("should parse");
        let err = config.validate().expect_err("should fail validation");
        assert!(matches!(err, ConfigError::EmptyNetbirdManagementUrl));
    }

    #[test]
    fn validate_empty_netbird_setup_key_fails() {
        let toml_str = r#"
control_plane_url        = "http://localhost:8080"
netbird_management_url   = "https://netbird.example.com"
netbird_setup_key        = ""
bind                     = "0.0.0.0:8081"
device_name              = "proxy-node"
"#;
        let config: Config = toml::from_str(toml_str).expect("should parse");
        let err = config.validate().expect_err("should fail validation");
        assert!(matches!(err, ConfigError::EmptyNetbirdSetupKey));
    }

    #[test]
    fn validate_empty_bind_fails() {
        let toml_str = r#"
control_plane_url        = "http://localhost:8080"
netbird_management_url   = "https://netbird.example.com"
netbird_setup_key        = "sk-test-123"
bind                     = ""
device_name              = "proxy-node"
"#;
        let config: Config = toml::from_str(toml_str).expect("should parse");
        let err = config.validate().expect_err("should fail validation");
        assert!(matches!(err, ConfigError::EmptyBind));
    }

    #[test]
    fn validate_empty_device_name_fails() {
        let toml_str = r#"
control_plane_url        = "http://localhost:8080"
netbird_management_url   = "https://netbird.example.com"
netbird_setup_key        = "sk-test-123"
bind                     = "0.0.0.0:8081"
device_name              = ""
"#;
        let config: Config = toml::from_str(toml_str).expect("should parse");
        let err = config.validate().expect_err("should fail validation");
        assert!(matches!(err, ConfigError::EmptyDeviceName));
    }

    #[test]
    fn validate_valid_config_passes() {
        let config: Config = toml::from_str(valid_toml()).expect("should parse");
        assert!(config.validate().is_ok());
    }

    #[test]
    fn load_from_file() {
        let dir = tempfile::tempdir().expect("create temp dir");
        let path = dir.path().join("metering-proxy.toml");
        std::fs::write(&path, valid_toml()).expect("write config");

        let config = Config::load(path.to_str().unwrap()).expect("should load");
        assert_eq!(config.control_plane_url, "http://localhost:8080");
        assert!(config.validate().is_ok());
    }

    #[test]
    fn load_missing_file_returns_io_error() {
        let err = Config::load("/nonexistent/path/config.toml").unwrap_err();
        assert!(matches!(err, ConfigError::Io(_)));
    }

    #[test]
    fn parse_invalid_toml_returns_parse_error() {
        let toml_str = r#"
control_plane_url = "http://localhost:8080"
this is not valid toml !!!
"#;
        let err = Config::load_from_str(toml_str).unwrap_err();
        assert!(matches!(err, ConfigError::Parse(_)));
    }
}

impl Config {
    /// Internal helper for tests: parse from a string directly.
    #[cfg(test)]
    pub fn load_from_str(content: &str) -> Result<Self, ConfigError> {
        let config: Config =
            toml::from_str(content).map_err(|e| ConfigError::Parse(e.to_string()))?;
        Ok(config)
    }
}
