//! Reusable harness exercising real agent startup orchestration with fake boundaries.

use std::collections::VecDeque;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{
    DeregisterAgentRequest, EnrollResponse, HeartbeatRequest, ProviderPlanAssignment,
    ProviderPlanRequest, ProviderPlanResponse, RegisterProvidersRequest,
};

use crate::controller::{AgentController, AgentControllerError};
use crate::health::{check_provider_health_with_client, HealthCheckedStartupState};
use crate::heartbeat::{
    run_heartbeat_loop_with_sleeper, ClientProviderHealthChecker, HeartbeatLoopError,
    HeartbeatLoopExit, HeartbeatSleeper, ShutdownSignal, DEFAULT_HEARTBEAT_CADENCE_SECS,
};
use crate::netbird::test_support::FakeNetbirdRuntime;
use crate::proxy::{start_proxies, PlannedStartupState, ProxyStartupState};
use crate::register::{register_activated_providers, RegisteredStartupState};
use crate::run::{
    startup_until_provider_plan_with_deps, StartupError, StartupOrProxyError,
    StartupThroughRegistrationError,
};
use crate::shutdown::{
    graceful_shutdown_with_boundary, CompletedHeartbeatHandle, DeregisterBoundary,
    DeregistrationOutcome, ShutdownError, ShutdownExit, DEFAULT_DEREGISTER_TIMEOUT_SECS,
};
use crate::token::{AgentControllerClient, AgentToken, ControllerBindingError};
use tempfile::{NamedTempFile, TempDir};

pub const VALID_TOKEN: &str =
    "llmr_agent_deadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef";
pub const SECRET_SETUP_KEY: &str = "sk-super-secret-setup-key-12345";
pub const MESH_IP: &str = "100.64.0.42";

/// Ordered startup stages for integration assertions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartupStage {
    Config,
    Token,
    Netbird,
    MeshIp,
    ProviderPlan,
    Proxies,
    Health,
    Register,
    Heartbeat,
    Deregister,
}

/// Controller calls recorded in invocation order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordedControllerCall {
    VerifyTokenBinding,
    Enroll,
    ProviderPlan,
    Register(RegisterProvidersRequest),
    Heartbeat(HeartbeatRequest),
    Deregister(DeregisterAgentRequest),
}

/// Fake controller recording ordered calls and returning deterministic responses.
#[derive(Debug)]
pub struct FakeController {
    calls: Mutex<Vec<RecordedControllerCall>>,
    verify_result: Mutex<Result<(), ControllerBindingError>>,
    enroll_result: Mutex<Result<EnrollResponse, AgentControllerError>>,
    plan_result: Mutex<Result<ProviderPlanResponse, AgentControllerError>>,
    register_result: Mutex<Result<(), AgentControllerError>>,
    heartbeat_results: Mutex<VecDeque<Result<(), AgentControllerError>>>,
    deregister_results: Mutex<VecDeque<Result<(), AgentControllerError>>>,
    last_plan_request: Mutex<Option<ProviderPlanRequest>>,
}

impl FakeController {
    pub fn new(plan_assignments: Vec<ProviderPlanAssignment>) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            verify_result: Mutex::new(Ok(())),
            enroll_result: Mutex::new(Ok(EnrollResponse {
                setup_key: SECRET_SETUP_KEY.to_owned(),
            })),
            plan_result: Mutex::new(Ok(ProviderPlanResponse {
                assignments: plan_assignments,
                rejections: vec![],
                ..Default::default()
            })),
            register_result: Mutex::new(Ok(())),
            heartbeat_results: Mutex::new(VecDeque::from([Ok(())])),
            deregister_results: Mutex::new(VecDeque::from([Ok(())])),
            last_plan_request: Mutex::new(None),
        }
    }

    pub fn with_verify_result(result: Result<(), ControllerBindingError>) -> Self {
        let controller = Self::new(vec![ProviderPlanAssignment {
            provider_name: "ollama".into(),
            mesh_port: 18080,
        }]);
        controller.set_verify_result(result);
        controller
    }

    pub fn set_verify_result(&self, result: Result<(), ControllerBindingError>) {
        *self.verify_result.lock().expect("lock") = result;
    }

    pub fn set_plan_result(&self, result: Result<ProviderPlanResponse, AgentControllerError>) {
        *self.plan_result.lock().expect("lock") = result;
    }

    pub fn set_plan_assignments(&self, assignments: Vec<ProviderPlanAssignment>) {
        *self.plan_result.lock().expect("lock") = Ok(ProviderPlanResponse {
            assignments,
            rejections: vec![],
            ..Default::default()
        });
    }

    pub fn calls(&self) -> Vec<RecordedControllerCall> {
        self.calls.lock().expect("lock").clone()
    }

    pub fn call_count(&self, kind: fn(&RecordedControllerCall) -> bool) -> usize {
        self.calls().iter().filter(|c| kind(c)).count()
    }

    pub fn last_plan_request(&self) -> ProviderPlanRequest {
        self.last_plan_request
            .lock()
            .expect("lock")
            .clone()
            .expect("provider plan request recorded")
    }

    pub fn last_register_request(&self) -> RegisterProvidersRequest {
        match self.calls().iter().rev().find(|c| {
            matches!(c, RecordedControllerCall::Register(_))
        }) {
            Some(RecordedControllerCall::Register(request)) => request.clone(),
            _ => panic!("register request not recorded"),
        }
    }

    pub fn last_deregister_request(&self) -> DeregisterAgentRequest {
        match self.calls().iter().rev().find(|c| {
            matches!(c, RecordedControllerCall::Deregister(_))
        }) {
            Some(RecordedControllerCall::Deregister(request)) => request.clone(),
            _ => panic!("deregister request not recorded"),
        }
    }

    pub fn heartbeat_requests(&self) -> Vec<HeartbeatRequest> {
        self.calls()
            .iter()
            .filter_map(|call| match call {
                RecordedControllerCall::Heartbeat(request) => Some(request.clone()),
                _ => None,
            })
            .collect()
    }
}

impl AgentController for FakeController {
    fn enroll(
        &self,
        _agent_name: &str,
        _token: &str,
    ) -> Result<EnrollResponse, AgentControllerError> {
        self.calls
            .lock()
            .expect("lock")
            .push(RecordedControllerCall::Enroll);
        self.enroll_result.lock().expect("lock").clone()
    }

    fn request_provider_plan(
        &self,
        _token: &str,
        request: &ProviderPlanRequest,
    ) -> Result<ProviderPlanResponse, AgentControllerError> {
        *self.last_plan_request.lock().expect("lock") = Some(request.clone());
        self.calls
            .lock()
            .expect("lock")
            .push(RecordedControllerCall::ProviderPlan);
        self.plan_result.lock().expect("lock").clone()
    }

    fn register_providers(
        &self,
        _token: &str,
        request: &RegisterProvidersRequest,
    ) -> Result<(), AgentControllerError> {
        self.calls
            .lock()
            .expect("lock")
            .push(RecordedControllerCall::Register(request.clone()));
        self.register_result.lock().expect("lock").clone()
    }

    fn heartbeat(
        &self,
        _token: &str,
        request: &HeartbeatRequest,
    ) -> Result<(), AgentControllerError> {
        self.calls
            .lock()
            .expect("lock")
            .push(RecordedControllerCall::Heartbeat(request.clone()));
        let mut results = self.heartbeat_results.lock().expect("lock");
        if results.len() > 1 {
            results.pop_front().unwrap_or(Ok(()))
        } else {
            results.front().cloned().unwrap_or(Ok(()))
        }
    }

    fn deregister(
        &self,
        _token: &str,
        request: &DeregisterAgentRequest,
    ) -> Result<(), AgentControllerError> {
        self.calls
            .lock()
            .expect("lock")
            .push(RecordedControllerCall::Deregister(request.clone()));
        self.deregister_results
            .lock()
            .expect("lock")
            .pop_front()
            .unwrap_or(Ok(()))
    }
}

impl AgentControllerClient for FakeController {
    fn verify_token_binding(
        &self,
        _agent_name: &str,
        _token: &AgentToken,
    ) -> Result<(), ControllerBindingError> {
        self.calls
            .lock()
            .expect("lock")
            .push(RecordedControllerCall::VerifyTokenBinding);
        self.verify_result.lock().expect("lock").clone()
    }
}

/// Cooperative shutdown signal for heartbeat tests.
#[derive(Debug, Default)]
pub struct FakeShutdown {
    requested: AtomicBool,
}

impl FakeShutdown {
    pub fn request(&self) {
        self.requested.store(true, Ordering::SeqCst);
    }
}

impl ShutdownSignal for FakeShutdown {
    fn is_shutdown_requested(&self) -> bool {
        self.requested.load(Ordering::SeqCst)
    }
}

/// Deterministic heartbeat sleeper that stops after N cadence ticks or on shutdown.
#[derive(Debug, Default)]
pub struct FakeTimeSleeper {
    sleeps: Mutex<Vec<Duration>>,
    stop_after: Mutex<Option<usize>>,
}

impl FakeTimeSleeper {
    pub fn stop_after_ticks(ticks: usize) -> Self {
        Self {
            sleeps: Mutex::new(Vec::new()),
            stop_after: Mutex::new(Some(ticks)),
        }
    }

    pub fn sleeps(&self) -> Vec<Duration> {
        self.sleeps.lock().expect("lock").clone()
    }
}

impl HeartbeatSleeper for FakeTimeSleeper {
    fn sleep(&self, duration: Duration, shutdown: &dyn ShutdownSignal) -> bool {
        self.sleeps.lock().expect("lock").push(duration);
        if shutdown.is_shutdown_requested() {
            return true;
        }
        if let Some(stop_after) = *self.stop_after.lock().expect("lock") {
            return self.sleeps.lock().expect("lock").len() >= stop_after;
        }
        false
    }
}

/// Injectable deregister boundary with deterministic timeout behavior (no wall clock).
#[derive(Debug, Default)]
pub struct FakeDeregisterBoundary {
    delays: Mutex<VecDeque<Duration>>,
    results: Mutex<VecDeque<Result<(), AgentControllerError>>>,
    recorded_timeouts: Mutex<Vec<Duration>>,
}

impl FakeDeregisterBoundary {
    pub fn with_result(result: Result<(), AgentControllerError>) -> Self {
        Self {
            delays: Mutex::new(VecDeque::new()),
            results: Mutex::new(VecDeque::from([result])),
            recorded_timeouts: Mutex::new(Vec::new()),
        }
    }

    pub fn with_delay_result(delay: Duration, result: Result<(), AgentControllerError>) -> Self {
        Self {
            delays: Mutex::new(VecDeque::from([delay])),
            results: Mutex::new(VecDeque::from([result])),
            recorded_timeouts: Mutex::new(Vec::new()),
        }
    }

    pub fn recorded_timeouts(&self) -> Vec<Duration> {
        self.recorded_timeouts.lock().expect("lock").clone()
    }
}

impl DeregisterBoundary for FakeDeregisterBoundary {
    fn deregister_with_timeout(
        &self,
        controller: &dyn AgentController,
        token: &str,
        request: &DeregisterAgentRequest,
        timeout: Duration,
    ) -> Result<(), AgentControllerError> {
        self.recorded_timeouts
            .lock()
            .expect("lock")
            .push(timeout);
        let delay = self
            .delays
            .lock()
            .expect("lock")
            .pop_front()
            .unwrap_or(Duration::ZERO);
        if delay > timeout {
            return Err(AgentControllerError::TransportError);
        }
        let result = self
            .results
            .lock()
            .expect("lock")
            .pop_front()
            .unwrap_or(Ok(()));
        if result.is_ok() {
            controller.deregister(token, request)?;
        }
        result
    }
}

/// Fixture and orchestration harness for agent startup integration tests.
pub struct StartupHarness {
    pub state_dir: TempDir,
    pub config_file: NamedTempFile,
    pub token_file: NamedTempFile,
    pub controller: Arc<FakeController>,
    pub netbird: Arc<FakeNetbirdRuntime>,
    pub health_client: Arc<crate::health::test_support::FakeHealthClient>,
    pub stages: Mutex<Vec<StartupStage>>,
    agent_name: String,
}

impl StartupHarness {
    pub fn baseline() -> Self {
        Self::with_providers(
            "alice-workstation",
            r#"
[[provider]]
name = "ollama"
base_url = "http://10.10.0.29:11434"
litellm_adapter = "openai"
models = ["llama3"]
"#,
            vec![ProviderPlanAssignment {
                provider_name: "ollama".into(),
                mesh_port: 18080,
            }],
        )
    }

    pub fn with_providers(
        agent_name: &str,
        providers_toml: &str,
        plan_assignments: Vec<ProviderPlanAssignment>,
    ) -> Self {
        let state_dir = TempDir::new().expect("state dir");
        let token_file = write_token(VALID_TOKEN);
        let config_file = write_config(
            state_dir.path(),
            token_file.path(),
            agent_name,
            providers_toml,
        );
        Self {
            state_dir,
            config_file,
            token_file,
            controller: Arc::new(FakeController::new(plan_assignments)),
            netbird: Arc::new(FakeNetbirdRuntime::new(
                MESH_IP.parse().expect("mesh ip"),
            )),
            health_client: Arc::new(crate::health::test_support::FakeHealthClient::new()),
            stages: Mutex::new(Vec::new()),
            agent_name: agent_name.to_owned(),
        }
    }

    pub fn with_name_mismatch() -> Self {
        let harness = Self::baseline();
        harness.controller.set_verify_result(Err(ControllerBindingError::AgentNameMismatch));
        harness
    }

    pub fn with_two_providers() -> Self {
        Self::with_providers(
            "alice-workstation",
            r#"
[[provider]]
name = "first"
base_url = "http://10.0.0.1:1"
litellm_adapter = "openai"
models = ["a"]

[[provider]]
name = "second"
base_url = "http://10.0.0.2:2/v1"
litellm_adapter = "openai"
models = ["b"]
"#,
            vec![
                ProviderPlanAssignment {
                    provider_name: "first".into(),
                    mesh_port: 18080,
                },
                ProviderPlanAssignment {
                    provider_name: "second".into(),
                    mesh_port: 18081,
                },
            ],
        )
    }

    pub fn config_path(&self) -> &Path {
        self.config_file.path()
    }

    pub fn state_path(&self) -> &Path {
        self.state_dir.path()
    }

    pub fn record_stage(&self, stage: StartupStage) {
        self.stages.lock().expect("lock").push(stage);
    }

    pub fn recorded_stages(&self) -> Vec<StartupStage> {
        self.stages.lock().expect("lock").clone()
    }

    pub fn write_persistent_netbird_state(&self) {
        FakeNetbirdRuntime::write_state_files(self.state_dir.path());
    }

    pub fn startup_until_planned(&self) -> Result<PlannedStartupState, StartupError> {
        self.record_stage(StartupStage::Config);
        let planned = startup_until_provider_plan_with_deps(
            self.config_path(),
            self.controller.as_ref(),
            self.controller.as_ref(),
            self.netbird.as_ref(),
        )?;
        self.record_stage(StartupStage::Token);
        self.record_stage(StartupStage::Netbird);
        self.record_stage(StartupStage::MeshIp);
        self.record_stage(StartupStage::ProviderPlan);
        Ok(planned)
    }

    pub fn startup_until_proxies(&self) -> Result<ProxyStartupState, StartupOrProxyError> {
        let planned = self
            .startup_until_planned()
            .map_err(StartupOrProxyError::Startup)?;
        let proxy = start_proxies(planned).map_err(StartupOrProxyError::Proxy)?;
        self.record_stage(StartupStage::Proxies);
        Ok(proxy)
    }

    pub fn startup_until_health(
        &self,
    ) -> Result<HealthCheckedStartupState, StartupThroughRegistrationError> {
        let proxy = self.startup_until_proxies().map_err(|err| match err {
            StartupOrProxyError::Startup(startup) => StartupThroughRegistrationError::Startup(startup),
            StartupOrProxyError::Proxy(proxy) => StartupThroughRegistrationError::Proxy(proxy),
        })?;
        let health = check_provider_health_with_client(proxy, self.health_client.as_ref())
            .map_err(StartupThroughRegistrationError::Health)?;
        self.record_stage(StartupStage::Health);
        Ok(health)
    }

    pub fn startup_until_registration(
        &self,
    ) -> Result<RegisteredStartupState, StartupThroughRegistrationError> {
        let health = self.startup_until_health()?;
        let token = health.proxy.planned.token.clone();
        let registered =
            register_activated_providers(health, self.controller.as_ref(), &token)
                .map_err(StartupThroughRegistrationError::Registration)?;
        self.record_stage(StartupStage::Register);
        Ok(registered)
    }

    pub fn run_heartbeat_ticks(
        &self,
        registered: RegisteredStartupState,
        ticks: usize,
    ) -> Result<HeartbeatLoopExit, HeartbeatLoopError> {
        let health_checker =
            ClientProviderHealthChecker::new(self.health_client.as_ref());
        let sleeper = FakeTimeSleeper::stop_after_ticks(ticks + 1);
        let shutdown = FakeShutdown::default();
        let exit = run_heartbeat_loop_with_sleeper(
            registered,
            self.controller.as_ref(),
            &health_checker,
            Duration::from_secs(DEFAULT_HEARTBEAT_CADENCE_SECS),
            &shutdown,
            &sleeper,
        )?;
        if ticks > 0 {
            self.record_stage(StartupStage::Heartbeat);
        }
        Ok(exit)
    }

    pub fn graceful_shutdown(
        &self,
        registered: RegisteredStartupState,
        boundary: &FakeDeregisterBoundary,
    ) -> Result<ShutdownExit, ShutdownError> {
        let token = registered.health.proxy.planned.token.clone();
        let mut handle = CompletedHeartbeatHandle;
        let exit = graceful_shutdown_with_boundary(
            Some(registered),
            self.controller.as_ref(),
            &token,
            &mut handle,
            Duration::from_secs(DEFAULT_DEREGISTER_TIMEOUT_SECS),
            boundary,
        )?;
        if matches!(
            exit.deregistration,
            DeregistrationOutcome::Succeeded | DeregistrationOutcome::FailedBestEffort { .. }
        ) {
            self.record_stage(StartupStage::Deregister);
        }
        Ok(exit)
    }

    pub fn assert_startup_order(&self) {
        let stages = self.recorded_stages();
        let expected = [
            StartupStage::Config,
            StartupStage::Token,
            StartupStage::Netbird,
            StartupStage::MeshIp,
            StartupStage::ProviderPlan,
            StartupStage::Proxies,
            StartupStage::Health,
            StartupStage::Register,
        ];
        for (idx, stage) in expected.iter().enumerate() {
            assert_eq!(
                stages.get(idx),
                Some(stage),
                "startup stage mismatch at index {idx}: got {stages:?}"
            );
        }
    }

    pub fn assert_no_runtime_calls_after_token_failure(&self) {
        let calls = self.controller.calls();
        assert_eq!(
            calls,
            vec![RecordedControllerCall::VerifyTokenBinding],
            "only token verification should run"
        );
        assert_eq!(self.netbird.start_call_count(), 0);
        assert_eq!(self.netbird.reconnect_call_count(), 0);
        assert!(self.netbird.reverse_proxy_calls().is_empty());
    }

    pub fn rebuild_config_with_stale_mesh_port(&mut self, stale_mesh_port: u16) {
        let stale_providers = format!(
            r#"
[[provider]]
name = "ollama"
base_url = "http://10.10.0.29:11434"
litellm_adapter = "openai"
models = ["llama3"]
mesh_port = {stale_mesh_port}
"#
        );
        let token_file = write_token(VALID_TOKEN);
        let config_file = write_config(
            self.state_dir.path(),
            token_file.path(),
            &self.agent_name,
            &stale_providers,
        );
        self.token_file = token_file;
        self.config_file = config_file;
    }
}

pub fn write_config(
    state_dir: &Path,
    token_path: &Path,
    agent_name: &str,
    providers_toml: &str,
) -> NamedTempFile {
    let contents = format!(
        r#"
agent_name = "{agent_name}"
agent_token_path = "{}"
agent_state_dir = "{}"

[controller]
public_url = "https://controller.example.com"
mesh_url = "http://100.64.0.1:7700"

[netbird]
management_url = "https://netbird.example.com"
{providers_toml}
"#,
        token_path.display(),
        state_dir.display(),
    );
    let mut file = NamedTempFile::new().expect("temp config");
    file.write_all(contents.as_bytes()).expect("write config");
    file
}

pub fn write_token(contents: &str) -> NamedTempFile {
    let mut file = NamedTempFile::new().expect("temp token");
    file.write_all(contents.as_bytes()).expect("write token");
    file
}

pub fn is_enroll_call(call: &RecordedControllerCall) -> bool {
    matches!(call, RecordedControllerCall::Enroll)
}

pub fn is_provider_plan_call(call: &RecordedControllerCall) -> bool {
    matches!(call, RecordedControllerCall::ProviderPlan)
}

pub fn is_register_call(call: &RecordedControllerCall) -> bool {
    matches!(call, RecordedControllerCall::Register(_))
}

pub fn is_heartbeat_call(call: &RecordedControllerCall) -> bool {
    matches!(call, RecordedControllerCall::Heartbeat(_))
}

pub fn is_deregister_call(call: &RecordedControllerCall) -> bool {
    matches!(call, RecordedControllerCall::Deregister(_))
}
