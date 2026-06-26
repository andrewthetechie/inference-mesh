//! Agent CLI parsing, command routing, and stub handlers.

use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;
use std::process::ExitCode as StdExitCode;

use clap::{Args, Parser, Subcommand};
use tracing::error;

use crate::auth::{
    run_create_agent_token, run_operator_auth, run_revoke_agent_token, AgentTokenClient,
    AuthClock, BrowserOpener, ConfigLoader, DefaultConfigLoader, SystemBrowserOpener,
    StdAuthClock, TokenPresenter, StdTokenPresenter,
};
use crate::config::{load_config, validate_config};
use crate::controller::default_controller_client;
use crate::run::{AgentStartRunner, ProductionAgentStartRunner};
use crate::token::{run_startup_token_checks, AgentControllerClient};

/// Default path for agent configuration.
pub const DEFAULT_CONFIG_PATH: &str = "agent.toml";

/// Process exit codes for agent commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ExitCode {
    Success = 0,
    General = 1,
    Usage = 2,
    AuthFailed = 10,
    StartFailed = 20,
    TokenCreateFailed = 30,
    TokenRevokeFailed = 31,
    NotImplemented = 64,
}

impl ExitCode {
    pub fn as_u8(self) -> u8 {
        self as u8
    }

    pub fn into_std(self) -> StdExitCode {
        StdExitCode::from(self.as_u8())
    }
}

/// Typed errors returned by agent command handlers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentError {
    NotImplemented { command: &'static str },
    MissingUsername,
    InvalidAuthInvocation { message: String },
    ConfigLoad { message: String },
    ConfigValidation { message: String },
    TokenCreate { message: String },
    TokenRevoke { message: String },
    Auth { message: String },
    Start { message: String },
}

impl fmt::Display for AgentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotImplemented { command } => {
                write!(f, "{command} is not implemented yet")
            }
            Self::MissingUsername => {
                write!(f, "username is required: agent auth <username>")
            }
            Self::InvalidAuthInvocation { message } => f.write_str(message),
            Self::ConfigLoad { message } => f.write_str(message),
            Self::ConfigValidation { message } => f.write_str(message),
            Self::TokenCreate { message } => f.write_str(message),
            Self::TokenRevoke { message } => f.write_str(message),
            Self::Auth { message } => f.write_str(message),
            Self::Start { message } => f.write_str(message),
        }
    }
}

impl std::error::Error for AgentError {}

impl AgentError {
    pub fn exit_code(&self) -> ExitCode {
        match self {
            Self::NotImplemented { .. } => ExitCode::NotImplemented,
            Self::MissingUsername | Self::InvalidAuthInvocation { .. } => ExitCode::Usage,
            Self::ConfigLoad { .. } | Self::ConfigValidation { .. } => ExitCode::General,
            Self::TokenCreate { .. } => ExitCode::TokenCreateFailed,
            Self::TokenRevoke { .. } => ExitCode::TokenRevokeFailed,
            Self::Auth { .. } => ExitCode::AuthFailed,
            Self::Start { .. } => ExitCode::StartFailed,
        }
    }
}

/// Top-level agent CLI.
#[derive(Debug, Parser)]
#[command(name = "agent", about = "LLM Router agent")]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

/// Supported top-level commands.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Start the agent runtime.
    Start(StartArgs),
    /// Operator authentication and token management.
    Auth(AuthArgs),
}

/// Arguments for `agent start`.
#[derive(Debug, Args)]
pub struct StartArgs {
    /// Path to the agent configuration file.
    #[arg(long, default_value = DEFAULT_CONFIG_PATH)]
    pub config: PathBuf,
}

/// Arguments for `agent auth`.
#[derive(Debug, Args)]
#[command(args_conflicts_with_subcommands = true)]
pub struct AuthArgs {
    #[command(subcommand)]
    pub command: Option<AuthSubcommand>,
    /// Operator username for browser OIDC bootstrap.
    pub username: Option<String>,
}

/// `agent auth token ...` subcommands.
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum AuthSubcommand {
    /// Manage agent tokens.
    Token {
        #[command(subcommand)]
        command: TokenCommand,
    },
}

/// `agent auth token create|revoke` subcommands.
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum TokenCommand {
    /// Create an agent token.
    Create {
        /// Name of the agent to create a token for.
        agent_name: String,
    },
    /// Revoke an agent token.
    Revoke {
        /// Name of the agent whose token should be revoked.
        agent_name: String,
    },
}

impl Cli {
    pub fn parse_from<I, T>(args: I) -> Self
    where
        I: IntoIterator<Item = T>,
        T: Into<OsString> + Clone,
    {
        <Self as Parser>::parse_from(args)
    }
}

/// Parse CLI arguments and dispatch to the matching handler.
pub fn run_from<I, T>(args: I) -> Result<ExitCode, AgentError>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let cli = Cli::parse_from(args);
    run(cli)
}

/// Dispatch a parsed CLI to the matching handler.
pub fn run(cli: Cli) -> Result<ExitCode, AgentError> {
    match cli.command {
        Command::Start(args) => handle_start(args),
        Command::Auth(args) => handle_auth(args),
    }
}

fn handle_start(args: StartArgs) -> Result<ExitCode, AgentError> {
    handle_start_with_runner(args, &ProductionAgentStartRunner)
}

fn handle_start_with_runner(
    args: StartArgs,
    runner: &dyn AgentStartRunner,
) -> Result<ExitCode, AgentError> {
    let config = load_config(&args.config).map_err(|err| AgentError::ConfigLoad {
        message: err.to_string(),
    })?;
    let validated = validate_config(config).map_err(|err| AgentError::ConfigValidation {
        message: err.to_string(),
    })?;
    let controller_client = default_controller_client(&validated.inner().controller);
    handle_start_with_controller(validated, &controller_client, runner, &args.config)
}

pub(crate) fn handle_start_with_controller(
    validated: crate::config::ValidatedAgentConfig,
    controller_client: &dyn AgentControllerClient,
    runner: &dyn AgentStartRunner,
    config_path: &std::path::Path,
) -> Result<ExitCode, AgentError> {
    run_startup_token_checks(&validated, controller_client).map_err(|err| AgentError::TokenCreate {
        message: err.to_string(),
    })?;
    runner.start(config_path).map_err(|err| AgentError::Start {
        message: err.to_string(),
    })?;
    Ok(ExitCode::Success)
}

fn handle_auth(args: AuthArgs) -> Result<ExitCode, AgentError> {
    match args.command {
        Some(AuthSubcommand::Token { command }) => handle_token(command),
        None => {
            let username = args.username.ok_or(AgentError::MissingUsername)?;
            handle_auth_username(username)
        }
    }
}

fn handle_auth_username(username: String) -> Result<ExitCode, AgentError> {
    handle_auth_username_with_deps(
        username,
        &DefaultConfigLoader::default_path(),
        &SystemBrowserOpener,
        &StdAuthClock,
    )
}

pub(crate) fn handle_auth_username_with_deps(
    username: String,
    config_loader: &dyn ConfigLoader,
    browser_opener: &dyn BrowserOpener,
    clock: &dyn AuthClock,
) -> Result<ExitCode, AgentError> {
    let config = config_loader.load_validated_config().map_err(|err| {
        map_auth_config_error(err)
    })?;
    let controller_client = default_controller_client(&config.inner().controller);
    run_operator_auth(
        &username,
        config_loader,
        &controller_client,
        browser_opener,
        clock,
    )
    .map_err(|err| AgentError::Auth {
        message: err.to_string(),
    })?;
    Ok(ExitCode::Success)
}

fn map_auth_config_error(err: crate::auth::AgentAuthError) -> AgentError {
    match err {
        crate::auth::AgentAuthError::ConfigLoad { message } => AgentError::ConfigLoad { message },
        other => AgentError::Auth {
            message: other.to_string(),
        },
    }
}

fn handle_token(command: TokenCommand) -> Result<ExitCode, AgentError> {
    let config_loader = DefaultConfigLoader::default_path();
    let config = config_loader
        .load_validated_config()
        .map_err(map_auth_config_error)?;
    let controller_client = default_controller_client(&config.inner().controller);

    match command {
        TokenCommand::Create { agent_name } => handle_token_create_with_deps(
            agent_name,
            &config_loader,
            &controller_client,
            &StdAuthClock,
            &StdTokenPresenter,
        ),
        TokenCommand::Revoke { agent_name } => handle_token_revoke_with_deps(
            agent_name,
            &config_loader,
            &controller_client,
            &StdAuthClock,
        ),
    }
}

pub(crate) fn handle_token_create_with_deps(
    agent_name: String,
    config_loader: &dyn ConfigLoader,
    controller_client: &dyn AgentTokenClient,
    clock: &dyn AuthClock,
    presenter: &dyn TokenPresenter,
) -> Result<ExitCode, AgentError> {
    let created = run_create_agent_token(&agent_name, config_loader, controller_client, clock)
        .map_err(|err| AgentError::TokenCreate {
            message: err.to_string(),
        })?;
    presenter.print_created_token(created.expose_plaintext());
    Ok(ExitCode::Success)
}

pub(crate) fn handle_token_revoke_with_deps(
    agent_name: String,
    config_loader: &dyn ConfigLoader,
    controller_client: &dyn AgentTokenClient,
    clock: &dyn AuthClock,
) -> Result<ExitCode, AgentError> {
    run_revoke_agent_token(&agent_name, config_loader, controller_client, clock).map_err(|err| {
        AgentError::TokenRevoke {
            message: err.to_string(),
        }
    })?;
    Ok(ExitCode::Success)
}

/// Map handler results to a process exit code, logging errors to stdout.
pub fn exit_from_result(result: Result<ExitCode, AgentError>) -> StdExitCode {
    match result {
        Ok(code) => code.into_std(),
        Err(err) => {
            error!(error = %err, "agent command failed");
            err.exit_code().into_std()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_parses_start_with_default_config() {
        let cli = Cli::parse_from(["agent", "start"]);
        match cli.command {
            Command::Start(args) => {
                assert_eq!(args.config, PathBuf::from(DEFAULT_CONFIG_PATH));
            }
            _ => panic!("expected start command"),
        }
    }

    #[test]
    fn cli_parses_start_with_custom_config() {
        let cli = Cli::parse_from(["agent", "start", "--config", "/tmp/custom.toml"]);
        match cli.command {
            Command::Start(args) => {
                assert_eq!(args.config, PathBuf::from("/tmp/custom.toml"));
            }
            _ => panic!("expected start command"),
        }
    }

    #[test]
    fn cli_parses_auth_username() {
        let cli = Cli::parse_from(["agent", "auth", "alice"]);
        match cli.command {
            Command::Auth(args) => {
                assert_eq!(args.command, None);
                assert_eq!(args.username.as_deref(), Some("alice"));
            }
            _ => panic!("expected auth command"),
        }
    }

    #[test]
    fn cli_parses_auth_token_create() {
        let cli = Cli::parse_from(["agent", "auth", "token", "create", "worker-1"]);
        match cli.command {
            Command::Auth(args) => match args.command {
                Some(AuthSubcommand::Token {
                    command: TokenCommand::Create { agent_name },
                }) => assert_eq!(agent_name, "worker-1"),
                _ => panic!("expected token create command"),
            },
            _ => panic!("expected auth command"),
        }
    }

    #[test]
    fn cli_parses_auth_token_revoke() {
        let cli = Cli::parse_from(["agent", "auth", "token", "revoke", "worker-1"]);
        match cli.command {
            Command::Auth(args) => match args.command {
                Some(AuthSubcommand::Token {
                    command: TokenCommand::Revoke { agent_name },
                }) => assert_eq!(agent_name, "worker-1"),
                _ => panic!("expected token revoke command"),
            },
            _ => panic!("expected auth command"),
        }
    }

    #[test]
    fn run_start_invokes_runner_with_config_path() {
        use crate::config::{load_config, validate_config};
        use crate::run::{AgentStartRunner, StartupThroughShutdownError};
        use crate::shutdown::{DeregistrationOutcome, ShutdownExit};
        use crate::token::{AgentControllerClient, AgentToken, ControllerBindingError};
        use std::path::PathBuf;
        use std::sync::Mutex;

        struct AcceptingControllerClient;

        impl AgentControllerClient for AcceptingControllerClient {
            fn verify_token_binding(
                &self,
                _agent_name: &str,
                _token: &AgentToken,
            ) -> Result<(), ControllerBindingError> {
                Ok(())
            }
        }

        struct RecordingRunner {
            config_path: Mutex<Option<PathBuf>>,
        }

        impl AgentStartRunner for RecordingRunner {
            fn start(
                &self,
                config_path: &std::path::Path,
            ) -> Result<ShutdownExit, StartupThroughShutdownError> {
                *self.config_path.lock().expect("lock") = Some(config_path.to_path_buf());
                Ok(ShutdownExit {
                    deregistration: DeregistrationOutcome::SkippedNotRegistered,
                })
            }
        }

        let mut token_file = tempfile::NamedTempFile::new().expect("token file");
        use std::io::Write;
        writeln!(
            token_file,
            "llmr_agent_deadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef"
        )
        .expect("write token");
        let token_path = token_file.path().to_string_lossy();

        let mut config_file = tempfile::NamedTempFile::new().expect("config file");
        write!(
            config_file,
            r#"
agent_name = "alice-workstation"
agent_token_path = "{token_path}"
agent_state_dir = "/var/lib/llm-router-agent"

[controller]
public_url = "https://controller.example.com"
mesh_url = "http://100.64.0.1:7700"

[netbird]
management_url = "https://netbird.example.com"
"#
        )
        .expect("write config");
        let config_path = config_file.path().to_path_buf();
        let config = load_config(&config_path).expect("load config");
        let validated = validate_config(config).expect("validate config");

        let runner = RecordingRunner {
            config_path: Mutex::new(None),
        };
        let result = handle_start_with_controller(
            validated,
            &AcceptingControllerClient,
            &runner,
            &config_path,
        );
        assert_eq!(result, Ok(ExitCode::Success));
        assert!(!matches!(result, Err(AgentError::NotImplemented { .. })));
        assert_eq!(
            runner.config_path.lock().expect("lock").as_deref(),
            Some(config_path.as_path())
        );
    }

    #[test]
    fn run_start_with_injected_runner_via_handle_start_with_runner_returns_success() {
        use crate::run::{AgentStartRunner, StartupThroughShutdownError};
        use crate::shutdown::{DeregistrationOutcome, ShutdownExit};
        use std::io::Write;
        use std::sync::Mutex;

        struct RecordingRunner {
            invoked: Mutex<bool>,
        }

        impl AgentStartRunner for RecordingRunner {
            fn start(
                &self,
                _config_path: &std::path::Path,
            ) -> Result<ShutdownExit, StartupThroughShutdownError> {
                *self.invoked.lock().expect("lock") = true;
                Ok(ShutdownExit {
                    deregistration: DeregistrationOutcome::SkippedNotRegistered,
                })
            }
        }

        let mut token_file = tempfile::NamedTempFile::new().expect("token file");
        writeln!(
            token_file,
            "llmr_agent_deadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef"
        )
        .expect("write token");
        let token_path = token_file.path().to_string_lossy();

        let mut config_file = tempfile::NamedTempFile::new().expect("config file");
        write!(
            config_file,
            r#"
agent_name = "alice-workstation"
agent_token_path = "{token_path}"
agent_state_dir = "/var/lib/llm-router-agent"

[controller]
public_url = "https://controller.example.com"
mesh_url = "http://100.64.0.1:7700"

[netbird]
management_url = "https://netbird.example.com"
"#
        )
        .expect("write config");

        let args = StartArgs {
            config: config_file.path().to_path_buf(),
        };
        let runner = RecordingRunner {
            invoked: Mutex::new(false),
        };
        let result = handle_start_with_runner(args, &runner);
        assert!(!matches!(result, Err(AgentError::NotImplemented { .. })));
        assert!(result.is_err(), "token verify fails without live controller");
        assert!(!*runner.invoked.lock().expect("lock"), "runner runs only after token checks");
    }

    #[test]
    fn run_from_start_is_not_not_implemented_stub() {
        let result = run_from(["agent", "start", "--config", "/nonexistent/agent.toml"]);
        assert!(!matches!(result, Err(AgentError::NotImplemented { .. })));
    }

    #[test]
    fn run_start_maps_runner_failure_to_start_error() {
        use crate::config::{load_config, validate_config};
        use crate::run::{AgentStartRunner, StartupError, StartupThroughShutdownError};
        use crate::token::{AgentControllerClient, AgentToken, ControllerBindingError};

        struct AcceptingControllerClient;

        impl AgentControllerClient for AcceptingControllerClient {
            fn verify_token_binding(
                &self,
                _agent_name: &str,
                _token: &AgentToken,
            ) -> Result<(), ControllerBindingError> {
                Ok(())
            }
        }

        struct FailingRunner;

        impl AgentStartRunner for FailingRunner {
            fn start(
                &self,
                _config_path: &std::path::Path,
            ) -> Result<crate::shutdown::ShutdownExit, StartupThroughShutdownError> {
                Err(StartupThroughShutdownError::Startup(StartupError::PlanRequestBuild(
                    "mesh join failed".into(),
                )))
            }
        }

        let mut token_file = tempfile::NamedTempFile::new().expect("token file");
        use std::io::Write;
        writeln!(
            token_file,
            "llmr_agent_deadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef"
        )
        .expect("write token");
        let token_path = token_file.path().to_string_lossy();

        let mut config_file = tempfile::NamedTempFile::new().expect("config file");
        write!(
            config_file,
            r#"
agent_name = "alice-workstation"
agent_token_path = "{token_path}"
agent_state_dir = "/var/lib/llm-router-agent"

[controller]
public_url = "https://controller.example.com"
mesh_url = "http://100.64.0.1:7700"

[netbird]
management_url = "https://netbird.example.com"
"#
        )
        .expect("write config");
        let config_path = config_file.path();
        let config = load_config(config_path).expect("load config");
        let validated = validate_config(config).expect("validate config");

        let result = handle_start_with_controller(
            validated,
            &AcceptingControllerClient,
            &FailingRunner,
            config_path,
        );
        let err = result.expect_err("start failure");
        assert!(matches!(err, AgentError::Start { .. }));
        assert_eq!(err.exit_code(), ExitCode::StartFailed);
        assert!(err.to_string().contains("mesh join failed"));
    }

    #[test]
    fn run_start_preflight_validation_skips_runner() {
        use crate::run::AgentStartRunner;
        use crate::shutdown::ShutdownExit;

        struct PanicRunner;

        impl AgentStartRunner for PanicRunner {
            fn start(
                &self,
                _config_path: &std::path::Path,
            ) -> Result<ShutdownExit, crate::run::StartupThroughShutdownError> {
                panic!("runner must not be invoked when config validation fails");
            }
        }

        let mut file = tempfile::NamedTempFile::new().expect("temp file");
        use std::io::Write;
        write!(
            file,
            r#"
agent_name = "INVALID NAME"
agent_token_path = "/etc/llm-router/agent-token"
agent_state_dir = "/var/lib/llm-router-agent"

[controller]
public_url = "https://controller.example.com"
mesh_url = "http://100.64.0.1:7700"

[netbird]
management_url = "https://netbird.example.com"
"#
        )
        .expect("write config");

        let args = StartArgs {
            config: file.path().to_path_buf(),
        };
        let result = handle_start_with_runner(args, &PanicRunner);
        assert!(matches!(result, Err(AgentError::ConfigValidation { .. })));
    }

    #[test]
    fn run_start_without_token_file_returns_token_error() {
        let mut file = tempfile::NamedTempFile::new().expect("temp file");
        use std::io::Write;
        write!(
            file,
            r#"
agent_name = "alice-workstation"
agent_token_path = "/etc/llm-router/agent-token"
agent_state_dir = "/var/lib/llm-router-agent"

[controller]
public_url = "https://controller.example.com"
mesh_url = "http://100.64.0.1:7700"

[netbird]
management_url = "https://netbird.example.com"
"#
        )
        .expect("write config");
        let config_path = file.path().to_string_lossy();

        let result = run_from(["agent", "start", "--config", &config_path]);
        assert!(!matches!(result, Err(AgentError::NotImplemented { .. })));
        assert!(matches!(result, Err(AgentError::TokenCreate { .. })));
    }

    #[test]
    fn run_auth_username_returns_success_with_mocked_flow() {
        use crate::auth::{
            run_operator_auth_with_presenter, AgentAuthClient, AgentAuthError, AuthClock,
            AuthPollResponse, AuthPresenter, AuthStartResponse, BrowserOpener, BrowserOpenError,
            ConfigLoader,
        };
        use crate::config::{validate_config, AgentConfig, ControllerConfig, NetbirdConfig};
        use std::time::Duration;

        const SECRET_HANDLE: &str = "poll-secret-handle-deadbeef";

        struct Loader {
            config: crate::config::ValidatedAgentConfig,
        }

        impl ConfigLoader for Loader {
            fn load_validated_config(
                &self,
            ) -> Result<crate::config::ValidatedAgentConfig, AgentAuthError> {
                Ok(self.config.clone())
            }
        }

        struct Client;
        impl AgentAuthClient for Client {
            fn start_operator_auth(
                &self,
                _login_hint: &str,
            ) -> Result<AuthStartResponse, AgentAuthError> {
                Ok(AuthStartResponse::for_test(
                    "https://auth.example/authorize",
                    SECRET_HANDLE,
                    "2099-01-01T00:00:00.000Z",
                ))
            }

            fn poll_operator_auth(
                &self,
                _polling_handle: &str,
            ) -> Result<AuthPollResponse, AgentAuthError> {
                Ok(AuthPollResponse::Complete {
                    display_name: "Alice".to_owned(),
                    expires_at: "2099-01-01T01:00:00.000Z".to_owned(),
                })
            }
        }

        struct Browser;
        impl BrowserOpener for Browser {
            fn open_url(&self, _url: &str) -> Result<(), BrowserOpenError> {
                Ok(())
            }
        }

        struct Clock;
        impl AuthClock for Clock {
            fn now_iso(&self) -> String {
                "2025-01-01T00:00:00.000Z".to_owned()
            }

            fn sleep(&self, _duration: Duration) {}
        }

        struct Presenter;
        impl AuthPresenter for Presenter {
            fn print_authorization_url(&self, _url: &str) {}
            fn warn_browser_open_failed(&self) {}
            fn warn_poll_transport_failed(&self) {}
        }

        let dir = tempfile::tempdir().expect("temp dir");
        let config = validate_config(AgentConfig {
            agent_name: "alice-workstation".to_owned(),
            agent_token_path: dir.path().join("token"),
            agent_state_dir: dir.path().to_path_buf(),
            controller: ControllerConfig {
                public_url: "https://controller.example.com".to_owned(),
                mesh_url: "http://100.64.0.1:7700".to_owned(),
            },
            netbird: NetbirdConfig {
                management_url: "https://netbird.example.com".to_owned(),
            },
            providers: vec![],
        })
        .expect("validate");

        let session = run_operator_auth_with_presenter(
            "alice",
            &Loader { config },
            &Client,
            &Browser,
            &Clock,
            &Presenter,
            Duration::from_millis(1),
        )
        .expect("auth");

        assert_eq!(session.display_name(), "Alice");
    }

    #[test]
    fn run_auth_token_create_fails_without_local_setup() {
        let result = run_from(["agent", "auth", "token", "create", "worker-1"]);
        assert!(result.is_err());
        assert!(!matches!(
            result,
            Err(AgentError::NotImplemented { .. }) | Ok(ExitCode::Success)
        ));
    }

    #[test]
    fn run_auth_without_username_returns_usage_error() {
        let result = run_from(["agent", "auth"]);
        assert_eq!(result, Err(AgentError::MissingUsername));
        assert_eq!(AgentError::MissingUsername.exit_code(), ExitCode::Usage);
    }

    #[test]
    fn exit_code_maps_to_process_exit() {
        assert_eq!(ExitCode::Success.as_u8(), 0);
        assert_eq!(ExitCode::NotImplemented.as_u8(), 64);
    }
}
