//! Agent token loading and controller name-binding verification.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use crate::config::ValidatedAgentConfig;

/// Plaintext agent token prefix (`llmr_agent_` + opaque suffix).
pub const TOKEN_PREFIX: &str = "llmr_agent_";

/// Loaded agent token value. Plaintext is never exposed in `Debug` or `Display`.
#[derive(Clone, PartialEq, Eq)]
pub struct AgentToken(String);

impl AgentToken {
    /// Returns the token value for authenticated controller requests.
    ///
    /// Call sites that transmit the token must avoid logging the returned string.
    pub fn expose_plaintext(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for AgentToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentToken")
            .field("token", &"<redacted>")
            .finish()
    }
}

impl fmt::Display for AgentToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

/// Errors while loading or validating an agent token at startup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentTokenError {
    FileNotFound {
        path: PathBuf,
    },
    EmptyFile {
        path: PathBuf,
    },
    InvalidPrefix {
        path: PathBuf,
    },
    ReadFile {
        path: PathBuf,
        message: String,
    },
    AgentNameMismatch {
        agent_name: String,
    },
    InvalidToken,
    RevokedToken,
    ControllerUnavailable,
}

impl fmt::Display for AgentTokenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FileNotFound { path } => {
                write!(f, "agent token file not found: {}", path.display())
            }
            Self::EmptyFile { path } => {
                write!(f, "agent token file is empty: {}", path.display())
            }
            Self::InvalidPrefix { path } => write!(
                f,
                "agent token in {} must begin with `{TOKEN_PREFIX}`",
                path.display()
            ),
            Self::ReadFile { path, message } => {
                write!(f, "failed to read agent token {}: {message}", path.display())
            }
            Self::AgentNameMismatch { agent_name } => write!(
                f,
                "agent token is not valid for configured agent name `{agent_name}`"
            ),
            Self::InvalidToken => write!(
                f,
                "agent token is missing, invalid, or unknown; create a new token with `agent auth`"
            ),
            Self::RevokedToken => write!(
                f,
                "agent token has been revoked; create a new token with `agent auth`"
            ),
            Self::ControllerUnavailable => write!(
                f,
                "controller token verification is not available yet"
            ),
        }
    }
}

impl std::error::Error for AgentTokenError {}

/// Controller-side result of verifying token binding for an agent name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControllerBindingError {
    AgentNameMismatch,
    InvalidToken,
    RevokedToken,
    Unavailable,
}

/// Fakeable boundary for remote agent token verification against the Controller.
pub trait AgentControllerClient: Send + Sync {
    /// Proves the token is valid and bound to `agent_name`.
    fn verify_token_binding(
        &self,
        agent_name: &str,
        token: &AgentToken,
    ) -> Result<(), ControllerBindingError>;
}

/// Load and locally validate an agent token from `path`.
pub fn load_agent_token(path: impl AsRef<Path>) -> Result<AgentToken, AgentTokenError> {
    let path = path.as_ref();

    let contents = match fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => {
            return Err(AgentTokenError::FileNotFound {
                path: path.to_path_buf(),
            });
        }
        Err(source) => {
            return Err(AgentTokenError::ReadFile {
                path: path.to_path_buf(),
                message: source.to_string(),
            });
        }
    };

    let token_value = normalize_token_file_contents(&contents);
    if token_value.is_empty() {
        return Err(AgentTokenError::EmptyFile {
            path: path.to_path_buf(),
        });
    }

    if !token_value.starts_with(TOKEN_PREFIX) {
        return Err(AgentTokenError::InvalidPrefix {
            path: path.to_path_buf(),
        });
    }

    Ok(AgentToken(token_value))
}

/// Verify the loaded token is bound to `agent_name` via the Controller client boundary.
pub fn verify_agent_name_binding(
    controller_client: &dyn AgentControllerClient,
    agent_name: &str,
    token: &AgentToken,
) -> Result<(), AgentTokenError> {
    if !token.0.starts_with(TOKEN_PREFIX) {
        return Err(AgentTokenError::InvalidPrefix {
            path: PathBuf::from("<in-memory>"),
        });
    }

    match controller_client.verify_token_binding(agent_name, token) {
        Ok(()) => Ok(()),
        Err(ControllerBindingError::AgentNameMismatch) => {
            Err(AgentTokenError::AgentNameMismatch {
                agent_name: agent_name.to_owned(),
            })
        }
        Err(ControllerBindingError::InvalidToken) => Err(AgentTokenError::InvalidToken),
        Err(ControllerBindingError::RevokedToken) => Err(AgentTokenError::RevokedToken),
        Err(ControllerBindingError::Unavailable) => Err(AgentTokenError::ControllerUnavailable),
    }
}

/// Load the configured token and verify controller name binding before runtime work continues.
pub fn run_startup_token_checks(
    config: &ValidatedAgentConfig,
    controller_client: &dyn AgentControllerClient,
) -> Result<AgentToken, AgentTokenError> {
    let inner = config.inner();
    let token = load_agent_token(&inner.agent_token_path)?;
    verify_agent_name_binding(controller_client, &inner.agent_name, &token)?;
    Ok(token)
}

fn normalize_token_file_contents(contents: &str) -> String {
    let trimmed = contents.trim_end_matches(['\r', '\n']);
    trimmed.trim_end().to_owned()
}

#[cfg(any(test, debug_assertions))]
pub fn agent_token_for_test(value: &str) -> AgentToken {
    AgentToken(value.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    use tempfile::NamedTempFile;

    const VALID_TOKEN: &str =
        "llmr_agent_deadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef";

    struct FakeControllerClient {
        result: Result<(), ControllerBindingError>,
    }

    impl AgentControllerClient for FakeControllerClient {
        fn verify_token_binding(
            &self,
            _agent_name: &str,
            _token: &AgentToken,
        ) -> Result<(), ControllerBindingError> {
            self.result.clone()
        }
    }

    fn write_token(contents: &str) -> NamedTempFile {
        let mut file = NamedTempFile::new().expect("temp file");
        file.write_all(contents.as_bytes()).expect("write token");
        file
    }

    #[test]
    fn load_agent_token_rejects_missing_file() {
        let err = load_agent_token("/tmp/does-not-exist-llm-router-agent-token")
            .expect_err("missing token file");
        assert!(matches!(err, AgentTokenError::FileNotFound { .. }));
        assert!(err.to_string().contains("not found"));
        assert!(!err.to_string().contains(VALID_TOKEN));
    }

    #[test]
    fn load_agent_token_rejects_empty_file() {
        let file = write_token("");
        let err = load_agent_token(file.path()).expect_err("empty token file");
        assert!(matches!(err, AgentTokenError::EmptyFile { .. }));
        assert!(err.to_string().contains("empty"));
    }

    #[test]
    fn load_agent_token_rejects_whitespace_only_file() {
        let file = write_token("   \n\r\n");
        let err = load_agent_token(file.path()).expect_err("whitespace token file");
        assert!(matches!(err, AgentTokenError::EmptyFile { .. }));
    }

    #[test]
    fn load_agent_token_trims_trailing_newline() {
        let file = write_token(&format!("{VALID_TOKEN}\n"));
        let token = load_agent_token(file.path()).expect("load token");
        assert_eq!(token.expose_plaintext(), VALID_TOKEN);
    }

    #[test]
    fn load_agent_token_trims_trailing_crlf() {
        let file = write_token(&format!("{VALID_TOKEN}\r\n"));
        let token = load_agent_token(file.path()).expect("load token");
        assert_eq!(token.expose_plaintext(), VALID_TOKEN);
    }

    #[test]
    fn load_agent_token_rejects_bad_prefix() {
        let file = write_token("not_a_valid_token");
        let err = load_agent_token(file.path()).expect_err("bad prefix");
        assert!(matches!(err, AgentTokenError::InvalidPrefix { .. }));
        assert!(err.to_string().contains(TOKEN_PREFIX));
        assert!(!err.to_string().contains("not_a_valid_token"));
    }

    #[test]
    fn agent_token_debug_is_redacted() {
        let file = write_token(VALID_TOKEN);
        let token = load_agent_token(file.path()).expect("load token");
        let debug = format!("{token:?}");
        assert!(debug.contains("<redacted>"));
        assert!(!debug.contains(VALID_TOKEN));
    }

    #[test]
    fn agent_token_display_is_redacted() {
        let file = write_token(VALID_TOKEN);
        let token = load_agent_token(file.path()).expect("load token");
        assert_eq!(token.to_string(), "<redacted>");
    }

    #[test]
    fn verify_agent_name_binding_maps_controller_mismatch() {
        let token = AgentToken(VALID_TOKEN.to_owned());
        let client = FakeControllerClient {
            result: Err(ControllerBindingError::AgentNameMismatch),
        };

        let err = verify_agent_name_binding(&client, "alice-workstation", &token)
            .expect_err("name mismatch");
        assert!(matches!(err, AgentTokenError::AgentNameMismatch { .. }));
        assert!(err.to_string().contains("alice-workstation"));
        assert!(!err.to_string().contains(VALID_TOKEN));
    }

    #[test]
    fn verify_agent_name_binding_maps_invalid_token() {
        let token = AgentToken(VALID_TOKEN.to_owned());
        let client = FakeControllerClient {
            result: Err(ControllerBindingError::InvalidToken),
        };

        let err = verify_agent_name_binding(&client, "alice-workstation", &token)
            .expect_err("invalid token");
        assert!(matches!(err, AgentTokenError::InvalidToken));
        assert!(err.to_string().contains("invalid"));
        assert!(!err.to_string().contains(VALID_TOKEN));
    }

    #[test]
    fn verify_agent_name_binding_maps_revoked_token() {
        let token = AgentToken(VALID_TOKEN.to_owned());
        let client = FakeControllerClient {
            result: Err(ControllerBindingError::RevokedToken),
        };

        let err = verify_agent_name_binding(&client, "alice-workstation", &token)
            .expect_err("revoked token");
        assert!(matches!(err, AgentTokenError::RevokedToken));
        assert!(err.to_string().contains("revoked"));
        assert!(!err.to_string().contains(VALID_TOKEN));
    }

    #[test]
    fn verify_agent_name_binding_succeeds_with_fake_client() {
        let token = AgentToken(VALID_TOKEN.to_owned());
        let client = FakeControllerClient { result: Ok(()) };

        verify_agent_name_binding(&client, "alice-workstation", &token)
            .expect("binding verified");
    }

    #[test]
    fn run_startup_token_checks_loads_and_verifies() {
        use crate::config::{
            validate_config, AgentConfig, ControllerConfig, NetbirdConfig,
        };

        let file = write_token(VALID_TOKEN);
        let config = validate_config(AgentConfig {
            agent_name: "alice-workstation".to_owned(),
            agent_token_path: file.path().to_path_buf(),
            agent_state_dir: PathBuf::from("/var/lib/llm-router-agent"),
            controller: ControllerConfig {
                public_url: "https://controller.example.com".to_owned(),
                mesh_url: "http://100.64.0.1:7700".to_owned(),
            },
            netbird: NetbirdConfig {
                management_url: "https://netbird.example.com".to_owned(),
            },
            providers: vec![],
        })
        .expect("validate config");
        let client = FakeControllerClient { result: Ok(()) };

        let token = run_startup_token_checks(&config, &client).expect("startup token checks");
        assert_eq!(token.expose_plaintext(), VALID_TOKEN);
    }
}
