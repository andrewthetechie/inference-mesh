//! NetBird mesh join adapter with persistent state and reconnect-or-enroll logic.

use std::fmt;
use std::fs;
use std::net::IpAddr;
use std::path::{Path, PathBuf};

use crate::config::ValidatedAgentConfig;
use crate::controller::{AgentController, AgentControllerError};
use crate::token::AgentToken;

/// Errors from the NetBird adapter. Never includes agent tokens or setup keys.
#[derive(Clone, PartialEq, Eq)]
pub enum NetbirdAdapterError {
    Enrollment(AgentControllerError),
    StateRejected,
    Runtime(String),
    InvalidMeshIp,
}

impl fmt::Debug for NetbirdAdapterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Enrollment(err) => f
                .debug_tuple("Enrollment")
                .field(&redact_secrets(&format!("{err:?}")))
                .finish(),
            Self::StateRejected => f.write_str("StateRejected"),
            Self::Runtime(message) => f
                .debug_tuple("Runtime")
                .field(&redact_secrets(message))
                .finish(),
            Self::InvalidMeshIp => f.write_str("InvalidMeshIp"),
        }
    }
}

impl fmt::Display for NetbirdAdapterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Enrollment(err) => {
                write!(
                    f,
                    "netbird enrollment failed: {}",
                    redact_secrets(&err.to_string())
                )
            }
            Self::StateRejected => write!(f, "netbird persisted state was rejected"),
            Self::Runtime(message) => {
                write!(f, "netbird runtime error: {}", redact_secrets(message))
            }
            Self::InvalidMeshIp => write!(f, "netbird status returned an invalid mesh IP"),
        }
    }
}

impl std::error::Error for NetbirdAdapterError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Enrollment(err) => Some(err),
            _ => None,
        }
    }
}

/// Errors from the NetBird runtime boundary. Never includes setup keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetbirdRuntimeError {
    StateRejected,
    Runtime(String),
    InvalidMeshIp(String),
}

impl fmt::Display for NetbirdRuntimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StateRejected => write!(f, "persisted netbird state was rejected"),
            Self::Runtime(message) => write!(f, "{message}"),
            Self::InvalidMeshIp(ip) => write!(f, "invalid mesh IP: {ip}"),
        }
    }
}

impl std::error::Error for NetbirdRuntimeError {}

/// Running NetBird client session handle.
pub trait NetbirdSessionHandle: Send + Sync {
    fn mesh_ip(&self) -> Result<IpAddr, NetbirdRuntimeError>;

    /// Listen on `mesh_port` on the mesh and forward to `target_addr` on the OS network.
    fn start_reverse_proxy(
        &self,
        mesh_port: u16,
        target_addr: &str,
    ) -> Result<(), NetbirdRuntimeError>;
}

/// Fakeable boundary for NetBird reconnect and enrollment startup.
pub trait NetbirdRuntime: Send + Sync {
    fn try_reconnect(
        &self,
        state_dir: &Path,
        management_url: &str,
        device_name: &str,
    ) -> Result<Box<dyn NetbirdSessionHandle>, NetbirdRuntimeError>;

    fn start_with_setup_key(
        &self,
        state_dir: &Path,
        management_url: &str,
        device_name: &str,
        setup_key: &str,
    ) -> Result<Box<dyn NetbirdSessionHandle>, NetbirdRuntimeError>;
}

/// Active NetBird mesh session (adapter-owned handle keeps the client alive).
pub struct NetbirdSession {
    pub mesh_ip: IpAddr,
    _handle: Box<dyn NetbirdSessionHandle>,
}

impl fmt::Debug for NetbirdSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NetbirdSession")
            .field("mesh_ip", &self.mesh_ip)
            .field("handle", &"<session>")
            .finish()
    }
}

impl NetbirdSession {
    /// Start a mesh reverse proxy on `mesh_port` forwarding to `target_addr` (`host:port`).
    pub fn start_reverse_proxy(
        &self,
        mesh_port: u16,
        target_addr: &str,
    ) -> Result<(), NetbirdRuntimeError> {
        self._handle.start_reverse_proxy(mesh_port, target_addr)
    }
}

/// Join or reconnect to the NetBird mesh using persisted state when available.
#[cfg(feature = "embed-netbird")]
pub fn connect_or_enroll(
    config: &ValidatedAgentConfig,
    controller_client: &dyn AgentController,
    token: &AgentToken,
) -> Result<NetbirdSession, NetbirdAdapterError> {
    connect_or_enroll_with_runtime(config, controller_client, token, &EmbedNetbirdRuntime)
}

/// Join or reconnect when the `embed-netbird` feature is not enabled.
#[cfg(not(feature = "embed-netbird"))]
pub fn connect_or_enroll(
    _config: &ValidatedAgentConfig,
    _controller_client: &dyn AgentController,
    _token: &AgentToken,
) -> Result<NetbirdSession, NetbirdAdapterError> {
    Err(NetbirdAdapterError::Runtime(
        "netbird-embed is not available; rebuild with --features embed-netbird".into(),
    ))
}

/// Same as [`connect_or_enroll`] but accepts an injectable NetBird runtime (tests).
pub fn connect_or_enroll_with_runtime(
    config: &ValidatedAgentConfig,
    controller_client: &dyn AgentController,
    token: &AgentToken,
    runtime: &dyn NetbirdRuntime,
) -> Result<NetbirdSession, NetbirdAdapterError> {
    let inner = config.inner();
    let state_dir = &inner.agent_state_dir;
    let management_url = &inner.netbird.management_url;
    let device_name = &inner.agent_name;

    let handle = if has_usable_state(state_dir) {
        match runtime.try_reconnect(state_dir, management_url, device_name) {
            Ok(handle) => handle,
            Err(NetbirdRuntimeError::StateRejected) => enroll_and_start(
                runtime,
                controller_client,
                token,
                state_dir,
                management_url,
                device_name,
            )?,
            Err(NetbirdRuntimeError::Runtime(message)) => {
                return Err(NetbirdAdapterError::Runtime(message));
            }
            Err(NetbirdRuntimeError::InvalidMeshIp(_)) => {
                return Err(NetbirdAdapterError::InvalidMeshIp);
            }
        }
    } else {
        enroll_and_start(
            runtime,
            controller_client,
            token,
            state_dir,
            management_url,
            device_name,
        )?
    };

    let mesh_ip = handle.mesh_ip().map_err(map_runtime_error)?;
    Ok(NetbirdSession {
        mesh_ip,
        _handle: handle,
    })
}

fn enroll_and_start(
    runtime: &dyn NetbirdRuntime,
    controller_client: &dyn AgentController,
    token: &AgentToken,
    state_dir: &Path,
    management_url: &str,
    device_name: &str,
) -> Result<Box<dyn NetbirdSessionHandle>, NetbirdAdapterError> {
    let enroll_response = controller_client
        .enroll(device_name, token.expose_plaintext())
        .map_err(NetbirdAdapterError::Enrollment)?;

    runtime
        .start_with_setup_key(
            state_dir,
            management_url,
            device_name,
            &enroll_response.setup_key,
        )
        .map_err(map_runtime_error)
}

fn map_runtime_error(err: NetbirdRuntimeError) -> NetbirdAdapterError {
    match err {
        NetbirdRuntimeError::StateRejected => NetbirdAdapterError::StateRejected,
        NetbirdRuntimeError::Runtime(message) => NetbirdAdapterError::Runtime(message),
        NetbirdRuntimeError::InvalidMeshIp(_) => NetbirdAdapterError::InvalidMeshIp,
    }
}

/// Returns the NetBird state directory under `agent_state_dir`.
pub fn netbird_state_dir(agent_state_dir: &Path) -> PathBuf {
    agent_state_dir.join("netbird")
}

/// Returns paths for persisted NetBird identity files.
pub fn netbird_state_paths(agent_state_dir: &Path) -> (PathBuf, PathBuf) {
    let dir = netbird_state_dir(agent_state_dir);
    (dir.join("config.json"), dir.join("state.json"))
}

/// Whether persisted NetBird identity files exist and are non-empty.
pub fn has_usable_state(agent_state_dir: &Path) -> bool {
    let (config_path, state_path) = netbird_state_paths(agent_state_dir);
    file_has_content(&config_path) && file_has_content(&state_path)
}

fn file_has_content(path: &Path) -> bool {
    fs::metadata(path)
        .ok()
        .filter(|meta| meta.is_file() && meta.len() > 0)
        .is_some()
}

#[cfg_attr(not(feature = "embed-netbird"), allow(dead_code))]
fn ensure_netbird_state_dir(agent_state_dir: &Path) -> Result<PathBuf, NetbirdRuntimeError> {
    let dir = netbird_state_dir(agent_state_dir);
    fs::create_dir_all(&dir).map_err(|e| NetbirdRuntimeError::Runtime(e.to_string()))?;
    Ok(dir)
}

#[cfg_attr(not(test), allow(dead_code))]
fn parse_mesh_ip(ip: &str) -> Result<IpAddr, NetbirdRuntimeError> {
    let address = ip.split_once('/').map_or(ip, |(address, _)| address);
    address
        .parse()
        .map_err(|_| NetbirdRuntimeError::InvalidMeshIp(redact_secrets(ip)))
}

#[cfg_attr(not(test), allow(dead_code))]
fn redact_secrets(message: &str) -> String {
    redact_uuids(&redact_prefixed(message))
}

/// Redacts known secret prefixes (agent tokens, `sk-` style keys).
fn redact_prefixed(message: &str) -> String {
    let mut redacted = message.to_owned();
    for prefix in ["sk-", "llmr_agent_"] {
        while let Some(start) = redacted.find(prefix) {
            let end = redacted[start..]
                .find(|c: char| c.is_whitespace() || c == '"' || c == '\'' || c == ')')
                .map(|offset| start + offset)
                .unwrap_or(redacted.len());
            redacted.replace_range(start..end, "<redacted>");
        }
    }
    redacted
}

/// Redacts UUID-shaped tokens. NetBird setup keys are UUIDs, so masking the
/// canonical `8-4-4-4-12` hex form keeps them out of logs and error strings even
/// when they carry no recognizable prefix.
fn redact_uuids(message: &str) -> String {
    let bytes = message.as_bytes();
    let mut out = String::with_capacity(message.len());
    let mut i = 0;
    while i < bytes.len() {
        if is_uuid_at(bytes, i) {
            out.push_str("<redacted>");
            i += UUID_LEN;
            continue;
        }
        // Copy a single UTF-8 character (non-ASCII bytes never start a UUID match).
        let mut len = 1;
        while i + len < bytes.len() && !message.is_char_boundary(i + len) {
            len += 1;
        }
        out.push_str(&message[i..i + len]);
        i += len;
    }
    out
}

const UUID_LEN: usize = 36;

fn is_uuid_at(bytes: &[u8], start: usize) -> bool {
    const DASH_OFFSETS: [usize; 4] = [8, 13, 18, 23];
    if start + UUID_LEN > bytes.len() {
        return false;
    }
    for (offset, &byte) in bytes[start..start + UUID_LEN].iter().enumerate() {
        if DASH_OFFSETS.contains(&offset) {
            if byte != b'-' {
                return false;
            }
        } else if !byte.is_ascii_hexdigit() {
            return false;
        }
    }
    // Reject matches embedded in a longer hex run so we redact whole tokens only.
    if start > 0 && bytes[start - 1].is_ascii_hexdigit() {
        return false;
    }
    if start + UUID_LEN < bytes.len() && bytes[start + UUID_LEN].is_ascii_hexdigit() {
        return false;
    }
    true
}

#[cfg(feature = "embed-netbird")]
mod embed_impl {
    use std::net::IpAddr;
    use std::path::Path;

    use netbird_embed::{Client, ClientOptions};

    use super::{
        ensure_netbird_state_dir, parse_mesh_ip, redact_secrets, NetbirdRuntime,
        NetbirdRuntimeError, NetbirdSessionHandle,
    };

    fn classify_start_error(message: &str) -> NetbirdRuntimeError {
        let lower = message.to_ascii_lowercase();
        if lower.contains("enroll")
            || lower.contains("identity")
            || lower.contains("rejected")
            || lower.contains("auth")
            || lower.contains("setup key")
        {
            NetbirdRuntimeError::StateRejected
        } else {
            NetbirdRuntimeError::Runtime(redact_secrets(message))
        }
    }

    struct EmbedSessionHandle {
        client: Client,
    }

    impl NetbirdSessionHandle for EmbedSessionHandle {
        fn mesh_ip(&self) -> Result<IpAddr, NetbirdRuntimeError> {
            let status = self
                .client
                .status()
                .map_err(|e| NetbirdRuntimeError::Runtime(redact_secrets(&format!("{e:?}"))))?;
            parse_mesh_ip(&status.ip)
        }

        fn start_reverse_proxy(
            &self,
            mesh_port: u16,
            target_addr: &str,
        ) -> Result<(), NetbirdRuntimeError> {
            self.client
                .start_reverse_proxy(mesh_port, target_addr)
                .map_err(|e| NetbirdRuntimeError::Runtime(redact_secrets(&format!("{e:?}"))))
        }
    }

    fn client_options(
        netbird_dir: &Path,
        management_url: &str,
        device_name: &str,
        setup_key: Option<&str>,
    ) -> ClientOptions {
        ClientOptions {
            setup_key: setup_key.map(str::to_owned),
            management_url: Some(management_url.to_owned()),
            device_name: Some(device_name.to_owned()),
            config_path: Some(
                netbird_dir
                    .join("config.json")
                    .to_string_lossy()
                    .into_owned(),
            ),
            state_path: Some(
                netbird_dir
                    .join("state.json")
                    .to_string_lossy()
                    .into_owned(),
            ),
            ..Default::default()
        }
    }

    /// Production NetBird runtime backed by `netbird-embed`.
    #[derive(Debug, Default, Clone, Copy)]
    pub struct EmbedNetbirdRuntime;

    impl NetbirdRuntime for EmbedNetbirdRuntime {
        fn try_reconnect(
            &self,
            state_dir: &Path,
            management_url: &str,
            device_name: &str,
        ) -> Result<Box<dyn NetbirdSessionHandle>, NetbirdRuntimeError> {
            let netbird_dir = ensure_netbird_state_dir(state_dir)?;
            let opts = client_options(&netbird_dir, management_url, device_name, None);
            let client = Client::new(opts)
                .map_err(|e| NetbirdRuntimeError::Runtime(redact_secrets(&format!("{e:?}"))))?;
            client.start().map_err(|e| {
                let message = format!("{e:?}");
                classify_start_error(&message)
            })?;
            Ok(Box::new(EmbedSessionHandle { client }))
        }

        fn start_with_setup_key(
            &self,
            state_dir: &Path,
            management_url: &str,
            device_name: &str,
            setup_key: &str,
        ) -> Result<Box<dyn NetbirdSessionHandle>, NetbirdRuntimeError> {
            let netbird_dir = ensure_netbird_state_dir(state_dir)?;
            let opts = client_options(&netbird_dir, management_url, device_name, Some(setup_key));
            let client = Client::new(opts)
                .map_err(|e| NetbirdRuntimeError::Runtime(redact_secrets(&format!("{e:?}"))))?;
            client.start().map_err(|e| {
                let message = format!("{e:?}");
                classify_start_error(&message)
            })?;
            Ok(Box::new(EmbedSessionHandle { client }))
        }
    }
}

#[cfg(feature = "embed-netbird")]
pub use embed_impl::EmbedNetbirdRuntime;

/// Placeholder when `embed-netbird` is disabled (tests and CI without CGO/Go).
#[cfg(not(feature = "embed-netbird"))]
#[derive(Debug, Default, Clone, Copy)]
pub struct EmbedNetbirdRuntime;

/// Test doubles for NetBird runtime (shared with `run` and `proxy` startup tests).
#[cfg(any(test, debug_assertions))]
pub mod test_support {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// Shared reverse-proxy recording and failure simulation for fake sessions.
    #[derive(Debug, Default)]
    pub struct FakeProxyState {
        pub reverse_proxy_calls: Mutex<Vec<(u16, String)>>,
        pub fail_mesh_port: Mutex<Option<u16>>,
        pub fail_all: Mutex<bool>,
    }

    pub struct FakeSessionHandle {
        mesh_ip: IpAddr,
        status_ip: Option<String>,
        proxy_state: Arc<FakeProxyState>,
    }

    impl FakeSessionHandle {
        pub fn new(mesh_ip: IpAddr, proxy_state: Arc<FakeProxyState>) -> Self {
            Self {
                mesh_ip,
                status_ip: None,
                proxy_state,
            }
        }

        pub fn with_status_ip(
            mesh_ip: IpAddr,
            status_ip: Option<String>,
            proxy_state: Arc<FakeProxyState>,
        ) -> Self {
            Self {
                mesh_ip,
                status_ip,
                proxy_state,
            }
        }
    }

    impl NetbirdSessionHandle for FakeSessionHandle {
        fn mesh_ip(&self) -> Result<IpAddr, NetbirdRuntimeError> {
            if let Some(ip) = &self.status_ip {
                return parse_mesh_ip(ip);
            }
            Ok(self.mesh_ip)
        }

        fn start_reverse_proxy(
            &self,
            mesh_port: u16,
            target_addr: &str,
        ) -> Result<(), NetbirdRuntimeError> {
            self.proxy_state
                .reverse_proxy_calls
                .lock()
                .expect("lock")
                .push((mesh_port, target_addr.to_owned()));

            if *self.proxy_state.fail_all.lock().expect("lock") {
                return Err(NetbirdRuntimeError::Runtime(format!(
                    "reverse proxy bind failed on mesh port {mesh_port}"
                )));
            }

            if self
                .proxy_state
                .fail_mesh_port
                .lock()
                .expect("lock")
                .is_some_and(|port| port == mesh_port)
            {
                return Err(NetbirdRuntimeError::Runtime(format!(
                    "reverse proxy bind failed on mesh port {mesh_port}"
                )));
            }

            Ok(())
        }
    }

    /// Build a [`NetbirdSession`] with a fake handle for unit tests.
    pub fn netbird_session_for_test(
        mesh_ip: IpAddr,
        handle: Box<dyn NetbirdSessionHandle>,
    ) -> NetbirdSession {
        NetbirdSession {
            mesh_ip,
            _handle: handle,
        }
    }

    /// Configurable fake NetBird runtime for unit tests (no real NetBird or HTTP).
    pub struct FakeNetbirdRuntime {
        mesh_ip: IpAddr,
        reject_reconnect: Mutex<bool>,
        reconnect_calls: Mutex<usize>,
        start_calls: Mutex<Vec<RedactedSetupKey>>,
        status_ip: Mutex<Option<String>>,
        proxy_state: Arc<FakeProxyState>,
    }

    #[derive(Clone, PartialEq, Eq)]
    pub struct RedactedSetupKey(pub String);

    impl fmt::Debug for RedactedSetupKey {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("<redacted>")
        }
    }

    impl FakeNetbirdRuntime {
        pub fn new(mesh_ip: IpAddr) -> Self {
            Self {
                mesh_ip,
                reject_reconnect: Mutex::new(false),
                reconnect_calls: Mutex::new(0),
                start_calls: Mutex::new(Vec::new()),
                status_ip: Mutex::new(None),
                proxy_state: Arc::new(FakeProxyState::default()),
            }
        }

        pub fn proxy_state(&self) -> Arc<FakeProxyState> {
            Arc::clone(&self.proxy_state)
        }

        pub fn reverse_proxy_calls(&self) -> Vec<(u16, String)> {
            self.proxy_state
                .reverse_proxy_calls
                .lock()
                .expect("lock")
                .clone()
        }

        pub fn fail_reverse_proxy_on_port(&self, mesh_port: u16) {
            *self.proxy_state.fail_mesh_port.lock().expect("lock") = Some(mesh_port);
        }

        pub fn fail_all_reverse_proxies(&self) {
            *self.proxy_state.fail_all.lock().expect("lock") = true;
        }

        pub fn fake_session(&self) -> NetbirdSession {
            let status_ip = self.status_ip.lock().expect("lock").clone();
            netbird_session_for_test(
                self.mesh_ip,
                Box::new(FakeSessionHandle::with_status_ip(
                    self.mesh_ip,
                    status_ip,
                    Arc::clone(&self.proxy_state),
                )),
            )
        }

        pub fn reject_reconnect(&self) {
            *self.reject_reconnect.lock().expect("lock") = true;
        }

        pub fn set_status_ip(&self, ip: impl Into<String>) {
            *self.status_ip.lock().expect("lock") = Some(ip.into());
        }

        pub fn reconnect_call_count(&self) -> usize {
            *self.reconnect_calls.lock().expect("lock")
        }

        pub fn start_call_count(&self) -> usize {
            self.start_calls.lock().expect("lock").len()
        }

        pub fn last_setup_key_redacted(&self) -> RedactedSetupKey {
            self.start_calls
                .lock()
                .expect("lock")
                .last()
                .cloned()
                .expect("start called")
        }

        pub fn write_state_files(state_dir: &Path) {
            let dir = netbird_state_dir(state_dir);
            fs::create_dir_all(&dir).expect("create netbird dir");
            fs::write(dir.join("config.json"), r#"{"identity":"stored"}"#).expect("config");
            fs::write(dir.join("state.json"), r#"{"peer":"stored"}"#).expect("state");
        }
    }

    impl NetbirdRuntime for FakeNetbirdRuntime {
        fn try_reconnect(
            &self,
            state_dir: &Path,
            _management_url: &str,
            _device_name: &str,
        ) -> Result<Box<dyn NetbirdSessionHandle>, NetbirdRuntimeError> {
            *self.reconnect_calls.lock().expect("lock") += 1;

            if *self.reject_reconnect.lock().expect("lock") {
                return Err(NetbirdRuntimeError::StateRejected);
            }

            if !has_usable_state(state_dir) {
                return Err(NetbirdRuntimeError::StateRejected);
            }

            Ok(Box::new(FakeSessionHandle::with_status_ip(
                self.mesh_ip,
                self.status_ip.lock().expect("lock").clone(),
                Arc::clone(&self.proxy_state),
            )))
        }

        fn start_with_setup_key(
            &self,
            state_dir: &Path,
            _management_url: &str,
            _device_name: &str,
            setup_key: &str,
        ) -> Result<Box<dyn NetbirdSessionHandle>, NetbirdRuntimeError> {
            self.start_calls
                .lock()
                .expect("lock")
                .push(RedactedSetupKey(setup_key.to_owned()));
            FakeNetbirdRuntime::write_state_files(state_dir);
            Ok(Box::new(FakeSessionHandle::with_status_ip(
                self.mesh_ip,
                self.status_ip.lock().expect("lock").clone(),
                Arc::clone(&self.proxy_state),
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{FakeNetbirdRuntime, RedactedSetupKey};
    use super::*;
    use std::sync::Mutex;

    use common::EnrollResponse;
    use tempfile::TempDir;

    use crate::config::{
        validate_config, AgentConfig, ControllerConfig, NetbirdConfig, ProviderConfig,
    };
    use crate::token::agent_token_for_test;

    const SECRET_TOKEN: &str =
        "llmr_agent_deadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef";
    const SECRET_SETUP_KEY: &str = "sk-super-secret-setup-key-12345";
    // Real NetBird setup keys are UUIDs with no recognizable prefix.
    const UUID_SETUP_KEY: &str = "A616097E-FB3A-4C0E-9F2B-1D2E3F4A5B6C";
    const MESH_IP: &str = "100.64.0.42";

    struct RecordingController {
        enroll_calls: Mutex<Vec<String>>,
        result: Result<EnrollResponse, AgentControllerError>,
    }

    impl RecordingController {
        fn success() -> Self {
            Self {
                enroll_calls: Mutex::new(Vec::new()),
                result: Ok(EnrollResponse {
                    setup_key: SECRET_SETUP_KEY.to_owned(),
                }),
            }
        }

        fn failing(err: AgentControllerError) -> Self {
            Self {
                enroll_calls: Mutex::new(Vec::new()),
                result: Err(err),
            }
        }

        fn enroll_call_count(&self) -> usize {
            self.enroll_calls.lock().expect("lock").len()
        }
    }

    impl AgentController for RecordingController {
        fn enroll(
            &self,
            agent_name: &str,
            token: &str,
        ) -> Result<EnrollResponse, AgentControllerError> {
            self.enroll_calls
                .lock()
                .expect("lock")
                .push(format!("{agent_name}:{token}"));
            self.result.clone()
        }

        fn request_provider_plan(
            &self,
            _token: &str,
            _request: &common::ProviderPlanRequest,
        ) -> Result<common::ProviderPlanResponse, AgentControllerError> {
            unimplemented!("not used in netbird tests")
        }

        fn register_providers(
            &self,
            _token: &str,
            _request: &common::RegisterProvidersRequest,
        ) -> Result<(), AgentControllerError> {
            unimplemented!("not used in netbird tests")
        }

        fn heartbeat(
            &self,
            _token: &str,
            _request: &common::HeartbeatRequest,
        ) -> Result<(), AgentControllerError> {
            unimplemented!("not used in netbird tests")
        }

        fn deregister(
            &self,
            _token: &str,
            _request: &common::DeregisterAgentRequest,
        ) -> Result<(), AgentControllerError> {
            unimplemented!("not used in netbird tests")
        }
    }

    fn test_config(state_dir: &Path) -> ValidatedAgentConfig {
        validate_config(AgentConfig {
            agent_name: "alice-workstation".to_owned(),
            agent_token_path: PathBuf::from("/etc/llm-router/agent-token"),
            agent_state_dir: state_dir.to_path_buf(),
            controller: ControllerConfig {
                public_url: "https://controller.example.com".to_owned(),
                mesh_url: "http://100.64.0.1:7700".to_owned(),
            },
            netbird: NetbirdConfig {
                management_url: "https://netbird.example.com".to_owned(),
            },
            providers: vec![ProviderConfig {
                name: "ollama".to_owned(),
                base_url: "http://10.10.0.29:11434".to_owned(),
                litellm_adapter: "openai".to_owned(),
                models: vec!["llama3".into()],
                health_url: None,
                api_key: None,
                mesh_port: None,
            }],
        })
        .expect("validate config")
    }

    #[test]
    fn fresh_enrollment_calls_controller_and_starts_with_setup_key() {
        let state_dir = TempDir::new().expect("temp dir");
        let config = test_config(state_dir.path());
        let controller = RecordingController::success();
        let runtime = FakeNetbirdRuntime::new(MESH_IP.parse().expect("ip"));
        let token = agent_token_for_test(SECRET_TOKEN);

        let session = connect_or_enroll_with_runtime(&config, &controller, &token, &runtime)
            .expect("connect");

        assert_eq!(session.mesh_ip, MESH_IP.parse::<IpAddr>().unwrap());
        assert_eq!(controller.enroll_call_count(), 1);
        assert_eq!(runtime.reconnect_call_count(), 0);
        assert_eq!(runtime.start_call_count(), 1);
        assert_eq!(
            runtime.last_setup_key_redacted(),
            RedactedSetupKey(SECRET_SETUP_KEY.to_owned())
        );
        assert!(has_usable_state(state_dir.path()));
    }

    #[test]
    fn restart_with_existing_state_skips_enroll() {
        let state_dir = TempDir::new().expect("temp dir");
        FakeNetbirdRuntime::write_state_files(state_dir.path());

        let config = test_config(state_dir.path());
        let controller = RecordingController::success();
        let runtime = FakeNetbirdRuntime::new(MESH_IP.parse().expect("ip"));
        let token = agent_token_for_test(SECRET_TOKEN);

        let session = connect_or_enroll_with_runtime(&config, &controller, &token, &runtime)
            .expect("reconnect");

        assert_eq!(session.mesh_ip, MESH_IP.parse::<IpAddr>().unwrap());
        assert_eq!(controller.enroll_call_count(), 0);
        assert_eq!(runtime.reconnect_call_count(), 1);
        assert_eq!(runtime.start_call_count(), 0);
    }

    #[test]
    fn rejected_state_triggers_re_enrollment() {
        let state_dir = TempDir::new().expect("temp dir");
        FakeNetbirdRuntime::write_state_files(state_dir.path());

        let config = test_config(state_dir.path());
        let controller = RecordingController::success();
        let runtime = FakeNetbirdRuntime::new(MESH_IP.parse().expect("ip"));
        runtime.reject_reconnect();
        let token = agent_token_for_test(SECRET_TOKEN);

        let session = connect_or_enroll_with_runtime(&config, &controller, &token, &runtime)
            .expect("re-enroll");

        assert_eq!(session.mesh_ip, MESH_IP.parse::<IpAddr>().unwrap());
        assert_eq!(controller.enroll_call_count(), 1);
        assert_eq!(runtime.reconnect_call_count(), 1);
        assert_eq!(runtime.start_call_count(), 1);
    }

    #[test]
    fn status_mesh_ip_extraction_from_runtime_status() {
        let state_dir = TempDir::new().expect("temp dir");
        FakeNetbirdRuntime::write_state_files(state_dir.path());

        let config = test_config(state_dir.path());
        let controller = RecordingController::success();
        let runtime = FakeNetbirdRuntime::new("10.0.0.1".parse().expect("fallback"));
        runtime.set_status_ip(MESH_IP);
        let token = agent_token_for_test(SECRET_TOKEN);

        let session = connect_or_enroll_with_runtime(&config, &controller, &token, &runtime)
            .expect("connect");

        assert_eq!(session.mesh_ip, MESH_IP.parse::<IpAddr>().unwrap());
    }

    #[test]
    fn enrollment_failure_is_distinct_error() {
        let state_dir = TempDir::new().expect("temp dir");
        let config = test_config(state_dir.path());
        let controller =
            RecordingController::failing(AgentControllerError::InvalidAgentToken { status: 401 });
        let runtime = FakeNetbirdRuntime::new(MESH_IP.parse().expect("ip"));
        let token = agent_token_for_test(SECRET_TOKEN);

        let err = connect_or_enroll_with_runtime(&config, &controller, &token, &runtime)
            .expect_err("enroll failed");

        assert!(matches!(
            err,
            NetbirdAdapterError::Enrollment(AgentControllerError::InvalidAgentToken {
                status: 401
            })
        ));
        assert_eq!(runtime.start_call_count(), 0);
    }

    #[test]
    fn invalid_mesh_ip_maps_to_distinct_error() {
        let state_dir = TempDir::new().expect("temp dir");
        FakeNetbirdRuntime::write_state_files(state_dir.path());

        let config = test_config(state_dir.path());
        let controller = RecordingController::success();
        let runtime = FakeNetbirdRuntime::new(MESH_IP.parse().expect("ip"));
        runtime.set_status_ip("not-an-ip");
        let token = agent_token_for_test(SECRET_TOKEN);

        let err = connect_or_enroll_with_runtime(&config, &controller, &token, &runtime)
            .expect_err("invalid ip");

        assert_eq!(err, NetbirdAdapterError::InvalidMeshIp);
    }

    #[test]
    fn cidr_mesh_ip_status_uses_address_portion() {
        let parsed = parse_mesh_ip("100.115.246.215/16").expect("cidr mesh ip");

        assert_eq!(
            parsed,
            "100.115.246.215".parse::<IpAddr>().expect("plain mesh ip")
        );
    }

    #[test]
    fn setup_key_and_token_redaction_in_debug_and_errors() {
        let state_dir = TempDir::new().expect("temp dir");
        let config = test_config(state_dir.path());
        let controller = RecordingController::success();
        let runtime = FakeNetbirdRuntime::new(MESH_IP.parse().expect("ip"));
        let token = agent_token_for_test(SECRET_TOKEN);

        connect_or_enroll_with_runtime(&config, &controller, &token, &runtime).expect("connect");

        let setup_debug = format!("{:?}", runtime.last_setup_key_redacted());
        assert!(!setup_debug.contains(SECRET_SETUP_KEY));
        assert!(setup_debug.contains("<redacted>"));

        let token_debug = format!("{token:?}");
        let token_display = token.to_string();
        assert!(!token_debug.contains(SECRET_TOKEN));
        assert!(!token_display.contains(SECRET_TOKEN));

        let enrollment_err = NetbirdAdapterError::Enrollment(AgentControllerError::ServerError {
            status: 502,
            code: "netbird_unavailable".to_owned(),
            message: format!("failed with token {SECRET_TOKEN}"),
        });
        let err_display = enrollment_err.to_string();
        let err_debug = format!("{enrollment_err:?}");
        assert!(!err_display.contains(SECRET_TOKEN));
        assert!(!err_debug.contains(SECRET_TOKEN));

        let runtime_err =
            NetbirdAdapterError::Runtime(format!("start failed setup_key={SECRET_SETUP_KEY}"));
        let redacted = redact_secrets(&format!("{runtime_err:?}"));
        assert!(!redacted.contains(SECRET_SETUP_KEY));
    }

    #[test]
    fn redact_secrets_masks_uuid_setup_keys() {
        // A NetBird setup key surfacing in a runtime error must be redacted even
        // though it has no `sk-`/`llmr_agent_` prefix.
        let message = format!("netbird start failed: setup key {UUID_SETUP_KEY} rejected");
        let redacted = redact_secrets(&message);

        assert!(
            !redacted.contains(UUID_SETUP_KEY),
            "uuid setup key leaked: {redacted}"
        );
        assert!(redacted.contains("<redacted>"));
        // Case-insensitive form is also masked.
        let lower = UUID_SETUP_KEY.to_ascii_lowercase();
        assert!(!redact_secrets(&lower).contains(&lower));
        // Surrounding diagnostic text is preserved.
        assert!(redacted.contains("netbird start failed"));
        assert!(redacted.contains("rejected"));
    }

    #[test]
    fn redact_secrets_preserves_non_secret_text() {
        let message = "mesh ip 100.64.0.42 bound on port 9443";
        assert_eq!(redact_secrets(message), message);
    }

    #[test]
    fn has_usable_state_requires_both_identity_files() {
        let state_dir = TempDir::new().expect("temp dir");
        assert!(!has_usable_state(state_dir.path()));

        let dir = netbird_state_dir(state_dir.path());
        fs::create_dir_all(&dir).expect("mkdir");
        fs::write(dir.join("config.json"), "{}").expect("config only");
        assert!(!has_usable_state(state_dir.path()));

        fs::write(dir.join("state.json"), "{}").expect("state");
        assert!(has_usable_state(state_dir.path()));

        fs::write(dir.join("config.json"), "").expect("empty config");
        assert!(!has_usable_state(state_dir.path()));
    }

    #[test]
    fn netbird_state_paths_under_agent_state_dir() {
        let (config_path, state_path) = netbird_state_paths(Path::new("/var/lib/llm-router-agent"));
        assert_eq!(
            config_path,
            PathBuf::from("/var/lib/llm-router-agent/netbird/config.json")
        );
        assert_eq!(
            state_path,
            PathBuf::from("/var/lib/llm-router-agent/netbird/state.json")
        );
    }
}
