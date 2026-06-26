//! Operator browser-bootstrap auth flow and local session persistence.

use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::cli::DEFAULT_CONFIG_PATH;
use crate::config::{load_config, validate_config, ValidatedAgentConfig};
use crate::controller::{HttpAgentController, HttpResponse};

/// Default interval between auth poll requests.
pub const DEFAULT_AUTH_POLL_INTERVAL: Duration = Duration::from_secs(2);

/// Filename for the persisted local operator session under `agent_state_dir`.
pub const OPERATOR_SESSION_FILENAME: &str = "operator-session.json";

/// Successful auth-start response from `POST /auth/start`.
#[derive(Clone, PartialEq, Eq, Deserialize)]
pub struct AuthStartResponse {
    pub authorization_url: String,
    polling_handle: String,
    pub expires_at: String,
}

impl AuthStartResponse {
    pub fn polling_handle(&self) -> &str {
        &self.polling_handle
    }

    #[cfg(test)]
    pub fn for_test(
        authorization_url: impl Into<String>,
        polling_handle: impl Into<String>,
        expires_at: impl Into<String>,
    ) -> Self {
        Self {
            authorization_url: authorization_url.into(),
            polling_handle: polling_handle.into(),
            expires_at: expires_at.into(),
        }
    }
}

impl fmt::Debug for AuthStartResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthStartResponse")
            .field("authorization_url", &self.authorization_url)
            .field("polling_handle", &"<redacted>")
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

/// Poll status from `GET /auth/poll/{polling_handle}`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum AuthPollResponse {
    Pending,
    Complete {
        display_name: String,
        expires_at: String,
    },
    Failed,
    Expired,
}

/// Persisted local operator session for later token commands.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredOperatorSession {
    polling_handle: String,
    display_name: String,
    expires_at: String,
}

impl StoredOperatorSession {
    pub fn new(
        polling_handle: impl Into<String>,
        display_name: impl Into<String>,
        expires_at: impl Into<String>,
    ) -> Self {
        Self {
            polling_handle: polling_handle.into(),
            display_name: display_name.into(),
            expires_at: expires_at.into(),
        }
    }

    /// Bearer material for authenticated public Controller requests.
    pub fn expose_bearer(&self) -> &str {
        &self.polling_handle
    }

    pub fn display_name(&self) -> &str {
        &self.display_name
    }

    pub fn expires_at(&self) -> &str {
        &self.expires_at
    }
}

impl fmt::Debug for StoredOperatorSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredOperatorSession")
            .field("polling_handle", &"<redacted>")
            .field("display_name", &self.display_name)
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

impl fmt::Display for StoredOperatorSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "operator session for {} (expires {})",
            self.display_name, self.expires_at
        )
    }
}

/// Errors from operator auth flows. Never includes polling handles or bearer material.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentAuthError {
    AuthStartTransportFailed,
    AuthStartMalformedResponse { status: u16 },
    AuthPollTransportFailed,
    AuthPollMalformedResponse { status: u16 },
    AuthPollUnknownHandle,
    AuthFailed,
    AuthExpired,
    ConfigLoad { message: String },
    SessionPersist { message: String },
    OperatorSessionExpired,
    OperatorSessionRequired,
    TokenCreateTransportFailed,
    TokenRevokeTransportFailed,
    TokenCreateMalformedResponse { status: u16 },
    TokenRevokeMalformedResponse { status: u16 },
    InvalidAgentName { message: String },
    InvalidOperatorSession,
    AgentNameConflict,
    ActiveTokenExists,
    AgentNameNotOwned,
    ActiveTokenNotFound,
}

impl fmt::Display for AgentAuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AuthStartTransportFailed => {
                write!(f, "controller auth-start request failed")
            }
            Self::AuthStartMalformedResponse { status } => write!(
                f,
                "controller auth-start returned a malformed response (HTTP {status})"
            ),
            Self::AuthPollTransportFailed => write!(f, "controller auth-poll request failed"),
            Self::AuthPollMalformedResponse { status } => write!(
                f,
                "controller auth-poll returned a malformed response (HTTP {status})"
            ),
            Self::AuthPollUnknownHandle => write!(f, "controller auth session was not found"),
            Self::AuthFailed => write!(f, "operator authentication failed"),
            Self::AuthExpired => write!(f, "operator authentication session expired"),
            Self::ConfigLoad { message } => f.write_str(message),
            Self::SessionPersist { message } => write!(f, "failed to persist operator session: {message}"),
            Self::OperatorSessionExpired => write!(
                f,
                "local operator session expired; run `agent auth <username>` again"
            ),
            Self::OperatorSessionRequired => write!(
                f,
                "no valid local operator session; run `agent auth <username>` again"
            ),
            Self::TokenCreateTransportFailed => write!(f, "controller agent-token create request failed"),
            Self::TokenRevokeTransportFailed => write!(f, "controller agent-token revoke request failed"),
            Self::TokenCreateMalformedResponse { status } => write!(
                f,
                "controller agent-token create returned a malformed response (HTTP {status})"
            ),
            Self::TokenRevokeMalformedResponse { status } => write!(
                f,
                "controller agent-token revoke returned a malformed response (HTTP {status})"
            ),
            Self::InvalidAgentName { message } => write!(f, "{message}"),
            Self::InvalidOperatorSession => write!(
                f,
                "operator session rejected by controller; run `agent auth <username>` again"
            ),
            Self::AgentNameConflict => write!(
                f,
                "agent name is already reserved by another operator; agent names are globally unique"
            ),
            Self::ActiveTokenExists => write!(
                f,
                "an active agent token already exists for this agent; revoke it before creating a new one"
            ),
            Self::AgentNameNotOwned => write!(
                f,
                "agent name is reserved by another operator"
            ),
            Self::ActiveTokenNotFound => write!(
                f,
                "no active agent token for this agent name"
            ),
        }
    }
}

impl std::error::Error for AgentAuthError {}

/// Loads and validates agent config for auth subcommands.
pub trait ConfigLoader: Send + Sync {
    fn load_validated_config(&self) -> Result<ValidatedAgentConfig, AgentAuthError>;
}

/// Production config loader using the default `agent.toml` path.
#[derive(Debug, Clone)]
pub struct DefaultConfigLoader {
    path: PathBuf,
}

impl DefaultConfigLoader {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn default_path() -> Self {
        Self::new(DEFAULT_CONFIG_PATH)
    }
}

impl ConfigLoader for DefaultConfigLoader {
    fn load_validated_config(&self) -> Result<ValidatedAgentConfig, AgentAuthError> {
        let config = load_config(&self.path).map_err(|err| AgentAuthError::ConfigLoad {
            message: err.to_string(),
        })?;
        validate_config(config).map_err(|err| AgentAuthError::ConfigLoad {
            message: err.to_string(),
        })
    }
}

/// Fakeable boundary for public auth HTTP calls.
pub trait AgentAuthClient: Send + Sync {
    fn start_operator_auth(&self, login_hint: &str) -> Result<AuthStartResponse, AgentAuthError>;

    fn poll_operator_auth(&self, polling_handle: &str) -> Result<AuthPollResponse, AgentAuthError>;
}

impl AgentAuthClient for HttpAgentController {
    fn start_operator_auth(&self, login_hint: &str) -> Result<AuthStartResponse, AgentAuthError> {
        let body = serde_json::json!({ "login_hint": login_hint });
        let body = serde_json::to_string(&body)
            .map_err(|_| AgentAuthError::AuthStartMalformedResponse { status: 0 })?;

        let response = self
            .post_public("/auth/start", &body)
            .map_err(|_| AgentAuthError::AuthStartTransportFailed)?;

        parse_auth_start_response(response)
    }

    fn poll_operator_auth(&self, polling_handle: &str) -> Result<AuthPollResponse, AgentAuthError> {
        let path = format!("/auth/poll/{polling_handle}");
        let response = self
            .get_public(&path)
            .map_err(|_| AgentAuthError::AuthPollTransportFailed)?;

        parse_auth_poll_response(response)
    }
}

/// Plaintext agent token returned exactly once from token create.
#[derive(Clone, PartialEq, Eq)]
pub struct CreatedAgentToken {
    token: String,
}

impl CreatedAgentToken {
    pub fn expose_plaintext(&self) -> &str {
        &self.token
    }

    #[cfg(test)]
    pub fn for_test(token: impl Into<String>) -> Self {
        Self {
            token: token.into(),
        }
    }
}

impl fmt::Debug for CreatedAgentToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreatedAgentToken")
            .field("token", &"<redacted>")
            .finish()
    }
}

/// Fakeable boundary for public agent-token HTTP calls.
pub trait AgentTokenClient: Send + Sync {
    fn create_agent_token(
        &self,
        operator_session: &StoredOperatorSession,
        agent_name: &str,
    ) -> Result<CreatedAgentToken, AgentAuthError>;

    fn revoke_agent_token(
        &self,
        operator_session: &StoredOperatorSession,
        agent_name: &str,
    ) -> Result<(), AgentAuthError>;
}

impl AgentTokenClient for HttpAgentController {
    fn create_agent_token(
        &self,
        operator_session: &StoredOperatorSession,
        agent_name: &str,
    ) -> Result<CreatedAgentToken, AgentAuthError> {
        let body = serde_json::json!({ "agent_name": agent_name });
        let body = serde_json::to_string(&body)
            .map_err(|_| AgentAuthError::TokenCreateMalformedResponse { status: 0 })?;

        let response = self
            .post_authenticated_public(operator_session.expose_bearer(), "/agent-tokens", &body)
            .map_err(map_token_create_transport_error)?;

        parse_create_agent_token_response(response)
    }

    fn revoke_agent_token(
        &self,
        operator_session: &StoredOperatorSession,
        agent_name: &str,
    ) -> Result<(), AgentAuthError> {
        let path = format!("/agent-tokens/{agent_name}");
        let response = self
            .delete_authenticated_public(operator_session.expose_bearer(), &path)
            .map_err(map_token_revoke_transport_error)?;

        parse_revoke_agent_token_response(response)
    }
}

fn map_token_create_transport_error(err: crate::controller::AgentControllerError) -> AgentAuthError {
    match err {
        crate::controller::AgentControllerError::TransportError => {
            AgentAuthError::TokenCreateTransportFailed
        }
        other => AgentAuthError::TokenCreateMalformedResponse {
            status: transport_error_status(other),
        },
    }
}

fn map_token_revoke_transport_error(err: crate::controller::AgentControllerError) -> AgentAuthError {
    match err {
        crate::controller::AgentControllerError::TransportError => {
            AgentAuthError::TokenRevokeTransportFailed
        }
        other => AgentAuthError::TokenRevokeMalformedResponse {
            status: transport_error_status(other),
        },
    }
}

fn transport_error_status(err: crate::controller::AgentControllerError) -> u16 {
    match err {
        crate::controller::AgentControllerError::InvalidAgentToken { status }
        | crate::controller::AgentControllerError::AgentNameMismatch { status }
        | crate::controller::AgentControllerError::InvalidRequest { status, .. }
        | crate::controller::AgentControllerError::RegistrationPlanMismatch { status }
        | crate::controller::AgentControllerError::ServerError { status, .. }
        | crate::controller::AgentControllerError::MalformedResponse { status } => status,
        crate::controller::AgentControllerError::TransportError => 0,
    }
}

#[derive(Debug, Deserialize)]
struct TokenApiErrorBody {
    error: TokenApiErrorDetail,
}

#[derive(Debug, Deserialize)]
struct TokenApiErrorDetail {
    code: String,
    message: String,
}

fn parse_create_agent_token_response(
    response: HttpResponse,
) -> Result<CreatedAgentToken, AgentAuthError> {
    let status = response.status;
    if status == 201 {
        return parse_plaintext_agent_token(&response.body, status);
    }
    Err(map_token_api_error(status, &response.body, true))
}

fn parse_revoke_agent_token_response(response: HttpResponse) -> Result<(), AgentAuthError> {
    let status = response.status;
    if status == 204 {
        return Ok(());
    }
    Err(map_token_api_error(status, &response.body, false))
}

fn parse_plaintext_agent_token(body: &str, status: u16) -> Result<CreatedAgentToken, AgentAuthError> {
    let token = body.trim_end_matches(['\n', '\r']);
    if token.starts_with(crate::token::TOKEN_PREFIX)
        && !token.is_empty()
        && !token.contains('\n')
        && token.len() > crate::token::TOKEN_PREFIX.len()
    {
        return Ok(CreatedAgentToken {
            token: token.to_owned(),
        });
    }
    Err(AgentAuthError::TokenCreateMalformedResponse { status })
}

fn map_token_api_error(status: u16, body: &str, is_create: bool) -> AgentAuthError {
    if let Ok(parsed) = serde_json::from_str::<TokenApiErrorBody>(body) {
        return map_token_api_code(status, &parsed.error.code, &parsed.error.message, is_create);
    }

    if is_create {
        AgentAuthError::TokenCreateMalformedResponse { status }
    } else {
        AgentAuthError::TokenRevokeMalformedResponse { status }
    }
}

fn map_token_api_code(status: u16, code: &str, message: &str, is_create: bool) -> AgentAuthError {
    match (status, code) {
        (400, "invalid_agent_name") => AgentAuthError::InvalidAgentName {
            message: message.to_owned(),
        },
        (401, "invalid_operator_session") => AgentAuthError::InvalidOperatorSession,
        (403, "agent_name_not_owned") => AgentAuthError::AgentNameNotOwned,
        (404, "active_token_not_found") => AgentAuthError::ActiveTokenNotFound,
        (409, "agent_name_conflict") => AgentAuthError::AgentNameConflict,
        (409, "active_token_exists") => AgentAuthError::ActiveTokenExists,
        (400, _) => AgentAuthError::InvalidAgentName {
            message: message.to_owned(),
        },
        (_, _) if status == 401 => AgentAuthError::InvalidOperatorSession,
        (_, _) if status == 403 => AgentAuthError::AgentNameNotOwned,
        (_, _) if status == 404 => AgentAuthError::ActiveTokenNotFound,
        (_, _) if status == 409 && code == "agent_name_conflict" => AgentAuthError::AgentNameConflict,
        (_, _) if status == 409 && code == "active_token_exists" => AgentAuthError::ActiveTokenExists,
        _ if is_create => AgentAuthError::TokenCreateMalformedResponse { status },
        _ => AgentAuthError::TokenRevokeMalformedResponse { status },
    }
}

/// Load a non-expired local operator session for token commands.
pub fn load_validated_operator_session(
    config_loader: &dyn ConfigLoader,
    clock: &dyn AuthClock,
) -> Result<StoredOperatorSession, AgentAuthError> {
    let config = config_loader.load_validated_config()?;
    let session = load_operator_session(&config.inner().agent_state_dir).map_err(|err| {
        match err {
            AgentAuthError::SessionPersist { .. } => AgentAuthError::OperatorSessionRequired,
            other => other,
        }
    })?;

    if is_at_or_after(clock.now_iso(), session.expires_at()) {
        return Err(AgentAuthError::OperatorSessionExpired);
    }

    Ok(session)
}

/// Run `agent auth token create <agent-name>`.
pub fn run_create_agent_token(
    agent_name: &str,
    config_loader: &dyn ConfigLoader,
    controller_client: &dyn AgentTokenClient,
    clock: &dyn AuthClock,
) -> Result<CreatedAgentToken, AgentAuthError> {
    let session = load_validated_operator_session(config_loader, clock)?;
    controller_client.create_agent_token(&session, agent_name)
}

/// Run `agent auth token revoke <agent-name>`.
pub fn run_revoke_agent_token(
    agent_name: &str,
    config_loader: &dyn ConfigLoader,
    controller_client: &dyn AgentTokenClient,
    clock: &dyn AuthClock,
) -> Result<(), AgentAuthError> {
    let session = load_validated_operator_session(config_loader, clock)?;
    controller_client.revoke_agent_token(&session, agent_name)
}

/// User-visible token command output (stdout/stderr).
pub trait TokenPresenter: Send + Sync {
    fn print_created_token(&self, token: &str);
}

/// Production presenter writing the created token to stdout.
#[derive(Debug, Default, Clone, Copy)]
pub struct StdTokenPresenter;

impl TokenPresenter for StdTokenPresenter {
    fn print_created_token(&self, token: &str) {
        println!("{token}");
    }
}

fn parse_auth_start_response(response: HttpResponse) -> Result<AuthStartResponse, AgentAuthError> {
    let status = response.status;
    if (200..300).contains(&status) {
        serde_json::from_str(&response.body)
            .map_err(|_| AgentAuthError::AuthStartMalformedResponse { status })
    } else {
        Err(AgentAuthError::AuthStartMalformedResponse { status })
    }
}

fn parse_auth_poll_response(response: HttpResponse) -> Result<AuthPollResponse, AgentAuthError> {
    let status = response.status;
    if status == 404 {
        return Err(AgentAuthError::AuthPollUnknownHandle);
    }
    if (200..300).contains(&status) {
        serde_json::from_str(&response.body)
            .map_err(|_| AgentAuthError::AuthPollMalformedResponse { status })
    } else {
        Err(AgentAuthError::AuthPollMalformedResponse { status })
    }
}

/// Opens the authorization URL in the operator's browser.
pub trait BrowserOpener: Send + Sync {
    fn open_url(&self, url: &str) -> Result<(), BrowserOpenError>;
}

/// Browser open failure (non-fatal for the auth flow).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrowserOpenError {
    Unavailable,
    Failed,
}

/// Production browser opener using platform-specific commands.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemBrowserOpener;

impl BrowserOpener for SystemBrowserOpener {
    fn open_url(&self, url: &str) -> Result<(), BrowserOpenError> {
        open_url_in_system_browser(url)
    }
}

/// Clock and sleep boundary for auth polling.
pub trait AuthClock: Send + Sync {
    fn now_iso(&self) -> String;

    fn sleep(&self, duration: Duration);
}

/// Production clock using UTC ISO-8601 timestamps.
#[derive(Debug, Default, Clone, Copy)]
pub struct StdAuthClock;

impl AuthClock for StdAuthClock {
    fn now_iso(&self) -> String {
        humantime_utc_now()
    }

    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

/// User-visible auth output (stdout/stderr).
pub trait AuthPresenter: Send + Sync {
    fn print_authorization_url(&self, url: &str);

    fn warn_browser_open_failed(&self);

    fn warn_poll_transport_failed(&self);
}

/// Production presenter writing to stdout/stderr.
#[derive(Debug, Default, Clone, Copy)]
pub struct StdAuthPresenter;

impl AuthPresenter for StdAuthPresenter {
    fn print_authorization_url(&self, url: &str) {
        println!("{url}");
    }

    fn warn_browser_open_failed(&self) {
        warn!("could not open browser; copy the authorization URL to continue");
    }

    fn warn_poll_transport_failed(&self) {
        warn!("auth poll request failed; retrying");
    }
}

/// Path to the local operator session file under `agent_state_dir`.
pub fn operator_session_path(state_dir: &Path) -> PathBuf {
    state_dir.join(OPERATOR_SESSION_FILENAME)
}

/// Load a persisted operator session from `agent_state_dir`.
pub fn load_operator_session(state_dir: &Path) -> Result<StoredOperatorSession, AgentAuthError> {
    let path = operator_session_path(state_dir);
    let contents = fs::read_to_string(&path).map_err(|source| AgentAuthError::SessionPersist {
        message: format!("read {}: {source}", path.display()),
    })?;
    serde_json::from_str(&contents).map_err(|source| AgentAuthError::SessionPersist {
        message: format!("parse {}: {source}", path.display()),
    })
}

/// Persist an operator session atomically with restrictive permissions.
pub fn save_operator_session(
    state_dir: &Path,
    session: &StoredOperatorSession,
) -> Result<(), AgentAuthError> {
    fs::create_dir_all(state_dir).map_err(|source| AgentAuthError::SessionPersist {
        message: format!("create {}: {source}", state_dir.display()),
    })?;

    let path = operator_session_path(state_dir);
    let tmp_path = state_dir.join(format!("{OPERATOR_SESSION_FILENAME}.tmp"));

    let json = serde_json::to_string_pretty(session).map_err(|source| AgentAuthError::SessionPersist {
        message: source.to_string(),
    })?;

    write_secret_file(&tmp_path, &json)?;
    fs::rename(&tmp_path, &path).map_err(|source| AgentAuthError::SessionPersist {
        message: format!("rename {}: {source}", path.display()),
    })?;

    Ok(())
}

fn write_secret_file(path: &Path, contents: &str) -> Result<(), AgentAuthError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;

        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)
            .map_err(|source| AgentAuthError::SessionPersist {
                message: format!("open {}: {source}", path.display()),
            })?;
        file.write_all(contents.as_bytes())
            .map_err(|source| AgentAuthError::SessionPersist {
                message: format!("write {}: {source}", path.display()),
            })?;
        Ok(())
    }

    #[cfg(not(unix))]
    {
        fs::write(path, contents).map_err(|source| AgentAuthError::SessionPersist {
            message: format!("write {}: {source}", path.display()),
        })
    }
}

/// Run the full `agent auth <username>` flow.
pub fn run_operator_auth(
    login_hint: &str,
    config_loader: &dyn ConfigLoader,
    controller_client: &dyn AgentAuthClient,
    browser_opener: &dyn BrowserOpener,
    clock: &dyn AuthClock,
) -> Result<StoredOperatorSession, AgentAuthError> {
    run_operator_auth_with_presenter(
        login_hint,
        config_loader,
        controller_client,
        browser_opener,
        clock,
        &StdAuthPresenter,
        DEFAULT_AUTH_POLL_INTERVAL,
    )
}

pub(crate) fn run_operator_auth_with_presenter(
    login_hint: &str,
    config_loader: &dyn ConfigLoader,
    controller_client: &dyn AgentAuthClient,
    browser_opener: &dyn BrowserOpener,
    clock: &dyn AuthClock,
    presenter: &dyn AuthPresenter,
    poll_interval: Duration,
) -> Result<StoredOperatorSession, AgentAuthError> {
    let config = config_loader.load_validated_config()?;
    let state_dir = config.inner().agent_state_dir.clone();

    let start = controller_client.start_operator_auth(login_hint)?;

    presenter.print_authorization_url(&start.authorization_url);
    if browser_opener.open_url(&start.authorization_url).is_err() {
        presenter.warn_browser_open_failed();
    }

    let polling_handle = start.polling_handle().to_owned();
    let session_expires_at = start.expires_at.clone();

    loop {
        if is_at_or_after(clock.now_iso(), &session_expires_at) {
            return Err(AgentAuthError::AuthExpired);
        }

        match controller_client.poll_operator_auth(&polling_handle) {
            Ok(AuthPollResponse::Pending) => {
                clock.sleep(poll_interval);
            }
            Ok(AuthPollResponse::Complete {
                display_name,
                expires_at,
            }) => {
                let session = StoredOperatorSession::new(
                    polling_handle,
                    display_name,
                    expires_at,
                );
                save_operator_session(&state_dir, &session)?;
                return Ok(session);
            }
            Ok(AuthPollResponse::Failed) => return Err(AgentAuthError::AuthFailed),
            Ok(AuthPollResponse::Expired) => return Err(AgentAuthError::AuthExpired),
            Err(AgentAuthError::AuthPollTransportFailed) => {
                presenter.warn_poll_transport_failed();
                clock.sleep(poll_interval);
            }
            Err(err @ AgentAuthError::AuthPollUnknownHandle)
            | Err(err @ AgentAuthError::AuthPollMalformedResponse { .. }) => return Err(err),
            Err(err) => return Err(err),
        }
    }
}

fn is_at_or_after(now: String, deadline: &str) -> bool {
    now.as_str() >= deadline
}

fn humantime_utc_now() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};

    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = duration.as_secs();
    let millis = duration.subsec_millis();

    let days_since_epoch = secs / 86_400;
    let mut remaining = secs % 86_400;
    let hours = remaining / 3_600;
    remaining %= 3_600;
    let minutes = remaining / 60;
    let seconds = remaining % 60;

    let mut year = 1970;
    let mut days = days_since_epoch;
    loop {
        let days_in_year = if is_leap_year(year) { 366 } else { 365 };
        if days < days_in_year {
            break;
        }
        days -= days_in_year;
        year += 1;
    }

    let month_lengths = if is_leap_year(year) {
        [31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31]
    } else {
        [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31]
    };

    let mut month = 1;
    for &month_len in &month_lengths {
        if days < month_len {
            break;
        }
        days -= month_len;
        month += 1;
    }
    let day = days + 1;

    format!(
        "{year:04}-{month:02}-{day:02}T{hours:02}:{minutes:02}:{seconds:02}.{millis:03}Z"
    )
}

fn is_leap_year(year: u64) -> bool {
    (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400)
}

fn open_url_in_system_browser(url: &str) -> Result<(), BrowserOpenError> {
    #[cfg(target_os = "macos")]
    let status = std::process::Command::new("open").arg(url).status();
    #[cfg(all(unix, not(target_os = "macos")))]
    let status = std::process::Command::new("xdg-open").arg(url).status();
    #[cfg(windows)]
    let status = std::process::Command::new("cmd")
        .args(["/C", "start", "", url])
        .status();
    #[cfg(not(any(target_os = "macos", unix, windows)))]
    let status: Result<std::process::ExitStatus, _> = Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "browser open unsupported",
    ));

    match status {
        Ok(exit) if exit.success() => Ok(()),
        Ok(_) => Err(BrowserOpenError::Failed),
        Err(_) => Err(BrowserOpenError::Unavailable),
    }
}


#[cfg(test)]
mod tests;
