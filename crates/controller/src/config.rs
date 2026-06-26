//! Controller configuration loaded from environment variables.

use std::collections::HashMap;
use std::fmt;
use std::net::SocketAddr;
use std::path::PathBuf;

use url::Url;

const ENV_SQLITE_PATH: &str = "CONTROLLER_SQLITE_PATH";
const ENV_PUBLIC_BIND_ADDR: &str = "CONTROLLER_PUBLIC_BIND_ADDR";
const ENV_MESH_BIND_ADDR: &str = "CONTROLLER_MESH_BIND_ADDR";
const ENV_PUBLIC_BASE_URL: &str = "CONTROLLER_PUBLIC_BASE_URL";
const ENV_LITELLM_ADMIN_URL: &str = "CONTROLLER_LITELLM_ADMIN_URL";
const ENV_LITELLM_ADMIN_KEY: &str = "CONTROLLER_LITELLM_ADMIN_KEY";
const ENV_NETBIRD_MANAGEMENT_URL: &str = "CONTROLLER_NETBIRD_MANAGEMENT_URL";
const ENV_NETBIRD_MANAGEMENT_TOKEN: &str = "CONTROLLER_NETBIRD_MANAGEMENT_TOKEN";
const ENV_OIDC_ISSUER_URL: &str = "CONTROLLER_OIDC_ISSUER_URL";
const ENV_OIDC_CLIENT_ID: &str = "CONTROLLER_OIDC_CLIENT_ID";
const ENV_OIDC_CLIENT_SECRET: &str = "CONTROLLER_OIDC_CLIENT_SECRET";
const ENV_OIDC_CALLBACK_URL: &str = "CONTROLLER_OIDC_CALLBACK_URL";
const ENV_AGENT_TOKEN_PEPPER: &str = "CONTROLLER_AGENT_TOKEN_PEPPER";
const ENV_MESH_PORT_START: &str = "CONTROLLER_MESH_PORT_START";
const ENV_MESH_PORT_END: &str = "CONTROLLER_MESH_PORT_END";
const ENV_HEARTBEAT_INTERVAL_SECS: &str = "CONTROLLER_HEARTBEAT_INTERVAL_SECS";
const ENV_OFFLINE_TIMEOUT_SECS: &str = "CONTROLLER_OFFLINE_TIMEOUT_SECS";
const ENV_MONITOR_INTERVAL_SECS: &str = "CONTROLLER_MONITOR_INTERVAL_SECS";
const ENV_GRACEFUL_DEREGISTRATION_TIMEOUT_SECS: &str =
    "CONTROLLER_GRACEFUL_DEREGISTRATION_TIMEOUT_SECS";

const DEFAULT_MESH_PORT_START: u16 = 20_000;
const DEFAULT_MESH_PORT_END: u16 = 29_999;
const DEFAULT_HEARTBEAT_INTERVAL_SECS: u64 = 60;
const DEFAULT_OFFLINE_TIMEOUT_SECS: u64 = 180;
const DEFAULT_MONITOR_INTERVAL_SECS: u64 = 60;
const DEFAULT_GRACEFUL_DEREGISTRATION_TIMEOUT_SECS: u64 = 5;

/// Runtime configuration for the controller process.
///
/// `Debug` is hand-written to mask the deployment secrets this struct carries
/// (`litellm_admin_key`, `netbird_management_token`, `oidc_client_secret`,
/// `agent_token_pepper`) so they never leak through `tracing` or panic output.
#[derive(Clone, PartialEq, Eq)]
pub struct Config {
    pub sqlite_path: PathBuf,
    pub public_bind_addr: SocketAddr,
    pub mesh_bind_addr: SocketAddr,
    pub public_base_url: String,
    pub litellm_admin_url: String,
    pub litellm_admin_key: String,
    pub netbird_management_url: String,
    pub netbird_management_token: String,
    pub oidc_issuer_url: String,
    pub oidc_client_id: String,
    pub oidc_client_secret: String,
    pub oidc_callback_url: String,
    pub agent_token_pepper: String,
    pub mesh_port_start: u16,
    pub mesh_port_end: u16,
    pub heartbeat_interval_secs: u64,
    pub offline_timeout_secs: u64,
    pub monitor_interval_secs: u64,
    pub graceful_deregistration_timeout_secs: u64,
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("sqlite_path", &self.sqlite_path)
            .field("public_bind_addr", &self.public_bind_addr)
            .field("mesh_bind_addr", &self.mesh_bind_addr)
            .field("public_base_url", &self.public_base_url)
            .field("litellm_admin_url", &self.litellm_admin_url)
            .field("litellm_admin_key", &"<redacted>")
            .field("netbird_management_url", &self.netbird_management_url)
            .field("netbird_management_token", &"<redacted>")
            .field("oidc_issuer_url", &self.oidc_issuer_url)
            .field("oidc_client_id", &self.oidc_client_id)
            .field("oidc_client_secret", &"<redacted>")
            .field("oidc_callback_url", &self.oidc_callback_url)
            .field("agent_token_pepper", &"<redacted>")
            .field("mesh_port_start", &self.mesh_port_start)
            .field("mesh_port_end", &self.mesh_port_end)
            .field("heartbeat_interval_secs", &self.heartbeat_interval_secs)
            .field("offline_timeout_secs", &self.offline_timeout_secs)
            .field("monitor_interval_secs", &self.monitor_interval_secs)
            .field(
                "graceful_deregistration_timeout_secs",
                &self.graceful_deregistration_timeout_secs,
            )
            .finish()
    }
}

/// Configuration load or validation error.
///
/// Error messages name the invalid or missing field and never echo secret values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    Missing { field: &'static str },
    Invalid { field: &'static str },
    InvalidBindAddr { field: &'static str },
    InvalidUrl { field: &'static str },
    PartialMeshPortRange,
    InvalidMeshPortRange,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigError::Missing { field } => write!(f, "missing required config: {field}"),
            ConfigError::Invalid { field } => write!(f, "invalid config: {field}"),
            ConfigError::InvalidBindAddr { field } => {
                write!(f, "invalid bind address for {field}")
            }
            ConfigError::InvalidUrl { field } => write!(f, "invalid URL for {field}"),
            ConfigError::PartialMeshPortRange => write!(
                f,
                "{ENV_MESH_PORT_START} and {ENV_MESH_PORT_END} must both be set or both unset"
            ),
            ConfigError::InvalidMeshPortRange => write!(
                f,
                "invalid mesh port range: must satisfy 1 <= start <= end <= 65535"
            ),
        }
    }
}

impl std::error::Error for ConfigError {}

impl Config {
    /// Load configuration from the current process environment.
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_env_map(std::env::vars())
    }

    /// Load configuration from an explicit environment map (used by unit tests).
    pub fn from_env_map(
        vars: impl IntoIterator<Item = (impl Into<String>, impl Into<String>)>,
    ) -> Result<Self, ConfigError> {
        let env: HashMap<String, String> = vars
            .into_iter()
            .map(|(k, v)| (k.into(), v.into()))
            .collect();

        let sqlite_path = required_path(&env, ENV_SQLITE_PATH)?;
        let public_bind_addr = required_bind_addr(&env, ENV_PUBLIC_BIND_ADDR)?;
        let mesh_bind_addr = required_bind_addr(&env, ENV_MESH_BIND_ADDR)?;
        let public_base_url = required_absolute_url(&env, ENV_PUBLIC_BASE_URL)?;
        let litellm_admin_url = required_absolute_url(&env, ENV_LITELLM_ADMIN_URL)?;
        let litellm_admin_key = required_secret(&env, ENV_LITELLM_ADMIN_KEY)?;
        let netbird_management_url = required_absolute_url(&env, ENV_NETBIRD_MANAGEMENT_URL)?;
        let netbird_management_token = required_secret(&env, ENV_NETBIRD_MANAGEMENT_TOKEN)?;
        let oidc_issuer_url = required_absolute_url(&env, ENV_OIDC_ISSUER_URL)?;
        let oidc_client_id = required_string(&env, ENV_OIDC_CLIENT_ID)?;
        let oidc_client_secret = required_secret(&env, ENV_OIDC_CLIENT_SECRET)?;
        let oidc_callback_url = required_absolute_url(&env, ENV_OIDC_CALLBACK_URL)?;
        let agent_token_pepper = required_secret(&env, ENV_AGENT_TOKEN_PEPPER)?;

        let (mesh_port_start, mesh_port_end) = parse_mesh_port_range(&env)?;
        let heartbeat_interval_secs =
            optional_u64(&env, ENV_HEARTBEAT_INTERVAL_SECS, DEFAULT_HEARTBEAT_INTERVAL_SECS)?;
        let offline_timeout_secs =
            optional_u64(&env, ENV_OFFLINE_TIMEOUT_SECS, DEFAULT_OFFLINE_TIMEOUT_SECS)?;
        let monitor_interval_secs =
            optional_u64(&env, ENV_MONITOR_INTERVAL_SECS, DEFAULT_MONITOR_INTERVAL_SECS)?;
        let graceful_deregistration_timeout_secs = optional_u64(
            &env,
            ENV_GRACEFUL_DEREGISTRATION_TIMEOUT_SECS,
            DEFAULT_GRACEFUL_DEREGISTRATION_TIMEOUT_SECS,
        )?;

        Ok(Self {
            sqlite_path,
            public_bind_addr,
            mesh_bind_addr,
            public_base_url,
            litellm_admin_url,
            litellm_admin_key,
            netbird_management_url,
            netbird_management_token,
            oidc_issuer_url,
            oidc_client_id,
            oidc_client_secret,
            oidc_callback_url,
            agent_token_pepper,
            mesh_port_start,
            mesh_port_end,
            heartbeat_interval_secs,
            offline_timeout_secs,
            monitor_interval_secs,
            graceful_deregistration_timeout_secs,
        })
    }
}

fn required_string(env: &HashMap<String, String>, field: &'static str) -> Result<String, ConfigError> {
    env.get(field)
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .ok_or(ConfigError::Missing { field })
}

fn required_secret(env: &HashMap<String, String>, field: &'static str) -> Result<String, ConfigError> {
    required_string(env, field)
}

fn required_path(env: &HashMap<String, String>, field: &'static str) -> Result<PathBuf, ConfigError> {
    Ok(PathBuf::from(required_string(env, field)?))
}

fn required_bind_addr(
    env: &HashMap<String, String>,
    field: &'static str,
) -> Result<SocketAddr, ConfigError> {
    let value = required_string(env, field)?;
    value
        .parse::<SocketAddr>()
        .map_err(|_| ConfigError::InvalidBindAddr { field })
}

fn required_absolute_url(
    env: &HashMap<String, String>,
    field: &'static str,
) -> Result<String, ConfigError> {
    let value = required_string(env, field)?;
    parse_absolute_url(field, &value)
}

fn parse_absolute_url(field: &'static str, value: &str) -> Result<String, ConfigError> {
    let url = Url::parse(value).map_err(|_| ConfigError::InvalidUrl { field })?;
    if url.scheme().is_empty() || url.host().is_none() {
        return Err(ConfigError::InvalidUrl { field });
    }
    Ok(value.to_owned())
}

fn optional_u64(
    env: &HashMap<String, String>,
    field: &'static str,
    default: u64,
) -> Result<u64, ConfigError> {
    match env.get(field) {
        None => Ok(default),
        Some(value) if value.trim().is_empty() => Ok(default),
        Some(value) => value
            .trim()
            .parse::<u64>()
            .map_err(|_| ConfigError::Invalid { field }),
    }
}

fn parse_mesh_port_range(env: &HashMap<String, String>) -> Result<(u16, u16), ConfigError> {
    let start = env.get(ENV_MESH_PORT_START).map(|value| value.trim());
    let end = env.get(ENV_MESH_PORT_END).map(|value| value.trim());

    let start_set = start.is_some_and(|value| !value.is_empty());
    let end_set = end.is_some_and(|value| !value.is_empty());

    match (start_set, end_set) {
        (false, false) => Ok((DEFAULT_MESH_PORT_START, DEFAULT_MESH_PORT_END)),
        (true, true) => {
            let start = parse_mesh_port(ENV_MESH_PORT_START, start.unwrap())?;
            let end = parse_mesh_port(ENV_MESH_PORT_END, end.unwrap())?;
            validate_mesh_port_range(start, end)?;
            Ok((start, end))
        }
        _ => Err(ConfigError::PartialMeshPortRange),
    }
}

fn parse_mesh_port(field: &'static str, value: &str) -> Result<u16, ConfigError> {
    let port = value
        .parse::<u32>()
        .map_err(|_| ConfigError::Invalid { field })?;
    u16::try_from(port).map_err(|_| ConfigError::InvalidMeshPortRange)
}

fn validate_mesh_port_range(start: u16, end: u16) -> Result<(), ConfigError> {
    if !(1..=65_535).contains(&start) || !(1..=65_535).contains(&end) || start > end {
        return Err(ConfigError::InvalidMeshPortRange);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_env() -> HashMap<String, String> {
        HashMap::from([
            (ENV_SQLITE_PATH.to_owned(), "/var/lib/controller.db".to_owned()),
            (
                ENV_PUBLIC_BIND_ADDR.to_owned(),
                "127.0.0.1:8443".to_owned(),
            ),
            (ENV_MESH_BIND_ADDR.to_owned(), "127.0.0.1:9443".to_owned()),
            (
                ENV_PUBLIC_BASE_URL.to_owned(),
                "https://controller.example.com".to_owned(),
            ),
            (
                ENV_LITELLM_ADMIN_URL.to_owned(),
                "https://litellm.example.com".to_owned(),
            ),
            (
                ENV_LITELLM_ADMIN_KEY.to_owned(),
                "super-secret-litellm-key".to_owned(),
            ),
            (
                ENV_NETBIRD_MANAGEMENT_URL.to_owned(),
                "https://netbird.example.com".to_owned(),
            ),
            (
                ENV_NETBIRD_MANAGEMENT_TOKEN.to_owned(),
                "super-secret-netbird-token".to_owned(),
            ),
            (
                ENV_OIDC_ISSUER_URL.to_owned(),
                "https://auth.example.com/application/o/controller/".to_owned(),
            ),
            (ENV_OIDC_CLIENT_ID.to_owned(), "controller-client".to_owned()),
            (
                ENV_OIDC_CLIENT_SECRET.to_owned(),
                "super-secret-oidc-secret".to_owned(),
            ),
            (
                ENV_OIDC_CALLBACK_URL.to_owned(),
                "https://controller.example.com/auth/callback".to_owned(),
            ),
            (
                ENV_AGENT_TOKEN_PEPPER.to_owned(),
                "super-secret-pepper".to_owned(),
            ),
        ])
    }

    #[test]
    fn loads_valid_config() {
        let config = Config::from_env_map(valid_env()).expect("config should load");

        assert_eq!(config.sqlite_path, PathBuf::from("/var/lib/controller.db"));
        assert_eq!(config.public_bind_addr, "127.0.0.1:8443".parse().unwrap());
        assert_eq!(config.mesh_bind_addr, "127.0.0.1:9443".parse().unwrap());
        assert_eq!(config.public_base_url, "https://controller.example.com");
        assert_eq!(config.litellm_admin_key, "super-secret-litellm-key");
        assert_eq!(config.mesh_port_start, DEFAULT_MESH_PORT_START);
        assert_eq!(config.mesh_port_end, DEFAULT_MESH_PORT_END);
        assert_eq!(
            config.heartbeat_interval_secs,
            DEFAULT_HEARTBEAT_INTERVAL_SECS
        );
        assert_eq!(config.offline_timeout_secs, DEFAULT_OFFLINE_TIMEOUT_SECS);
        assert_eq!(config.monitor_interval_secs, DEFAULT_MONITOR_INTERVAL_SECS);
        assert_eq!(
            config.graceful_deregistration_timeout_secs,
            DEFAULT_GRACEFUL_DEREGISTRATION_TIMEOUT_SECS
        );
    }

    #[test]
    fn applies_defaults_for_optional_duration_and_mesh_fields() {
        let mut env = valid_env();
        env.insert(ENV_MESH_PORT_START.to_owned(), "21000".to_owned());
        env.insert(ENV_MESH_PORT_END.to_owned(), "21999".to_owned());
        env.insert(ENV_HEARTBEAT_INTERVAL_SECS.to_owned(), "30".to_owned());
        env.insert(ENV_OFFLINE_TIMEOUT_SECS.to_owned(), "120".to_owned());
        env.insert(ENV_MONITOR_INTERVAL_SECS.to_owned(), "15".to_owned());
        env.insert(
            ENV_GRACEFUL_DEREGISTRATION_TIMEOUT_SECS.to_owned(),
            "10".to_owned(),
        );

        let config = Config::from_env_map(env).expect("config should load");

        assert_eq!(config.mesh_port_start, 21_000);
        assert_eq!(config.mesh_port_end, 21_999);
        assert_eq!(config.heartbeat_interval_secs, 30);
        assert_eq!(config.offline_timeout_secs, 120);
        assert_eq!(config.monitor_interval_secs, 15);
        assert_eq!(config.graceful_deregistration_timeout_secs, 10);
    }

    #[test]
    fn rejects_invalid_urls() {
        let cases = [
            (ENV_PUBLIC_BASE_URL, "not-a-url"),
            (ENV_LITELLM_ADMIN_URL, "/relative/path"),
            (ENV_NETBIRD_MANAGEMENT_URL, "ftp://"),
            (ENV_OIDC_ISSUER_URL, "example.com"),
            (ENV_OIDC_CALLBACK_URL, "http://"),
        ];

        for (field, value) in cases {
            let mut env = valid_env();
            env.insert(field.to_owned(), value.to_owned());

            let err = Config::from_env_map(env).expect_err("invalid URL should fail");
            assert!(
                matches!(err, ConfigError::InvalidUrl { field: actual } if actual == field),
                "unexpected error for {field}: {err}"
            );
            assert!(
                !err.to_string().contains(value),
                "error must not echo invalid URL value: {err}"
            );
        }
    }

    #[test]
    fn rejects_invalid_bind_addresses() {
        for field in [ENV_PUBLIC_BIND_ADDR, ENV_MESH_BIND_ADDR] {
            let mut env = valid_env();
            env.insert(field.to_owned(), "not-an-address".to_owned());

            let err = Config::from_env_map(env).expect_err("invalid bind addr should fail");
            assert!(
                matches!(err, ConfigError::InvalidBindAddr { field: actual } if actual == field),
                "unexpected error for {field}: {err}"
            );
            assert!(
                !err.to_string().contains("not-an-address"),
                "error must not echo bind address value: {err}"
            );
        }
    }

    #[test]
    fn rejects_invalid_mesh_port_ranges() {
        let cases = [(0, 100), (1, 0), (70_000, 70_001), (25_000, 24_000)];

        for (start, end) in cases {
            let mut env = valid_env();
            env.insert(ENV_MESH_PORT_START.to_owned(), start.to_string());
            env.insert(ENV_MESH_PORT_END.to_owned(), end.to_string());

            let err = Config::from_env_map(env).expect_err("invalid mesh range should fail");
            assert_eq!(err, ConfigError::InvalidMeshPortRange);
        }
    }

    #[test]
    fn rejects_partial_mesh_port_configuration() {
        let mut only_start = valid_env();
        only_start.insert(ENV_MESH_PORT_START.to_owned(), "20000".to_owned());
        assert_eq!(
            Config::from_env_map(only_start).expect_err("partial mesh config should fail"),
            ConfigError::PartialMeshPortRange
        );

        let mut only_end = valid_env();
        only_end.insert(ENV_MESH_PORT_END.to_owned(), "29999".to_owned());
        assert_eq!(
            Config::from_env_map(only_end).expect_err("partial mesh config should fail"),
            ConfigError::PartialMeshPortRange
        );
    }

    #[test]
    fn rejects_missing_required_fields() {
        for field in [
            ENV_SQLITE_PATH,
            ENV_PUBLIC_BIND_ADDR,
            ENV_MESH_BIND_ADDR,
            ENV_PUBLIC_BASE_URL,
            ENV_LITELLM_ADMIN_URL,
            ENV_LITELLM_ADMIN_KEY,
            ENV_NETBIRD_MANAGEMENT_URL,
            ENV_NETBIRD_MANAGEMENT_TOKEN,
            ENV_OIDC_ISSUER_URL,
            ENV_OIDC_CLIENT_ID,
            ENV_OIDC_CLIENT_SECRET,
            ENV_OIDC_CALLBACK_URL,
            ENV_AGENT_TOKEN_PEPPER,
        ] {
            let env = valid_env()
                .into_iter()
                .filter(|(key, _)| key != field)
                .collect::<HashMap<_, _>>();

            let err = Config::from_env_map(env).expect_err("missing field should fail");
            assert!(
                matches!(err, ConfigError::Missing { field: actual } if actual == field),
                "unexpected error for {field}: {err}"
            );
        }
    }

    #[test]
    fn debug_output_redacts_secrets() {
        let config = Config::from_env_map(valid_env()).expect("config should load");

        let debug = format!("{config:?}");

        for secret in [
            "super-secret-litellm-key",
            "super-secret-netbird-token",
            "super-secret-oidc-secret",
            "super-secret-pepper",
        ] {
            assert!(
                !debug.contains(secret),
                "debug output must not contain secret value: {secret}"
            );
        }
        assert!(debug.contains("<redacted>"));
        // Non-secret fields remain visible for diagnostics.
        assert!(debug.contains("https://controller.example.com"));
        assert!(debug.contains("controller-client"));
    }

    #[test]
    fn error_messages_do_not_echo_secrets() {
        let secret_fields = [
            (ENV_LITELLM_ADMIN_KEY, "litellm-key-value"),
            (ENV_NETBIRD_MANAGEMENT_TOKEN, "netbird-token-value"),
            (ENV_OIDC_CLIENT_SECRET, "oidc-secret-value"),
            (ENV_AGENT_TOKEN_PEPPER, "pepper-value"),
        ];

        for (field, secret) in secret_fields {
            let mut env = valid_env();
            env.remove(field);

            let err = Config::from_env_map(env).expect_err("missing secret should fail");
            let message = err.to_string();
            assert!(
                message.contains(field),
                "error should name the field: {message}"
            );
            assert!(
                !message.contains(secret),
                "error must not echo secret for {field}: {message}"
            );
        }
    }
}
