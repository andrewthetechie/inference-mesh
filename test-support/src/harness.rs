use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use agent::{
    check_provider_health_with_client, default_controller_client, graceful_shutdown,
    refresh_provider_health, register_activated_providers, start_proxies,
    startup_until_provider_plan_with_deps, AgentController, CompletedHeartbeatHandle,
    HealthHttpClient, HealthHttpResult, HttpAgentController, RegisteredStartupState,
    ShutdownFlag, StartupThroughRegistrationError,
};
use agent::health::ProviderHealthResult;
use agent::heartbeat::HeartbeatLoopError;
use common::{HeartbeatRequest, ProviderDesiredConfig, ProviderHeartbeat, ProviderPlanRequest};
use controller::{monitor::OfflineMonitor, OfflineScanOutcome, TokenService};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::controller_server::ControllerServer;
use crate::fake_litellm::{FakeLiteLlm, LiteLlmChatError, SharedFakeLiteLlm};
use crate::fake_netbird::{FakeNetBirdBroker, FakeNetbirdRuntime, SharedFakeNetbirdRuntime};
use crate::fake_provider::SharedFakeProvider;
use crate::fake_time::SharedFakeClock;
use crate::fixtures::{
    published_model, SmokeFixtures, DEFAULT_AGENT_NAME, DEFAULT_MODEL, DEFAULT_PROVIDER_NAME,
    SECONDARY_MODEL, SECONDARY_PROVIDER_NAME,
};
use crate::http_log::SharedHttpCallLog;
use crate::inspection::SmokeInspection;
use crate::mesh_routes::SharedMeshRouteTable;

const T0: &str = "2026-06-24T12:00:00.000000Z";

fn smoke_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("smoke runtime")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SmokeMode {
    CiSmoke,
    LocalFullSmoke,
}

/// Cross-component MVP mesh smoke harness.
pub struct SmokeHarness {
    pub mode: SmokeMode,
    pub clock: SharedFakeClock,
    pub routes: SharedMeshRouteTable,
    pub log: SharedHttpCallLog,
    pub litellm: SharedFakeLiteLlm,
    pub netbird_broker: Arc<FakeNetBirdBroker>,
    pub netbird_runtime: SharedFakeNetbirdRuntime,
    pub provider: SharedFakeProvider,
    pub secondary_provider: Option<SharedFakeProvider>,
    pub controller: ControllerServer,
    pub provider_base_url: String,
    pub secondary_provider_base_url: Option<String>,
    pub agent_token: String,
    fixtures: Option<SmokeFixtures>,
    _runtime: Option<tokio::runtime::Runtime>,
    _provider_shutdown: Option<oneshot::Sender<()>>,
    _provider_task: Option<JoinHandle<()>>,
    _secondary_provider_shutdown: Option<oneshot::Sender<()>>,
    _secondary_provider_task: Option<JoinHandle<()>>,
    _litellm_shutdown: Option<oneshot::Sender<()>>,
    _litellm_task: Option<JoinHandle<()>>,
}

impl SmokeHarness {
    pub fn start_ci_smoke() -> Self {
        let runtime = smoke_runtime();
        let mut harness = runtime.block_on(Self::start_async(SmokeMode::CiSmoke, false));
        harness._runtime = Some(runtime);
        harness
    }

    pub fn start_ci_smoke_dual_provider() -> Self {
        let runtime = smoke_runtime();
        let mut harness = runtime.block_on(Self::start_async(SmokeMode::CiSmoke, true));
        harness._runtime = Some(runtime);
        harness
    }

    fn block_on<F: Future>(&self, future: F) -> F::Output {
        self._runtime
            .as_ref()
            .expect("smoke runtime")
            .block_on(future)
    }

    async fn start_async(mode: SmokeMode, dual_provider: bool) -> Self {
        let clock = Arc::new(crate::fake_time::FakeClock::new(T0));
        let routes = Arc::new(crate::mesh_routes::MeshRouteTable::default());
        let log = Arc::new(crate::http_log::HttpCallLog::default());
        let litellm = Arc::new(FakeLiteLlm::new(Arc::clone(&routes), Arc::clone(&log)));
        let netbird_broker = Arc::new(FakeNetBirdBroker::new("setup-key-smoke"));
        let netbird_runtime = Arc::new(FakeNetbirdRuntime::with_default_mesh_ip(Arc::clone(
            &routes,
        )));
        let provider = Arc::new(crate::fake_provider::FakeProvider::new(Arc::clone(&log)));

        let (provider_base_url, provider_task, provider_shutdown) =
            provider.as_ref().clone().spawn().await;

        let (secondary_provider, secondary_provider_base_url, secondary_provider_task, secondary_provider_shutdown) =
            if dual_provider {
                let secondary = Arc::new(crate::fake_provider::FakeProvider::new(Arc::clone(&log)));
                let (url, task, shutdown) = secondary.as_ref().clone().spawn().await;
                secondary.set_healthy(true);
                (Some(secondary), Some(url), Some(task), Some(shutdown))
            } else {
                (None, None, None, None)
            };

        let (_litellm_http_url, litellm_task, litellm_shutdown) =
            litellm.as_ref().clone().spawn_http().await;

        let controller = ControllerServer::spawn(
            Arc::clone(&clock),
            Arc::clone(&litellm),
            netbird_broker.clone(),
            T0,
        )
        .await;

        let operator_id = controller.db.seed_operator("sub-alice", "Alice");
        controller.db.seed_agent(DEFAULT_AGENT_NAME, operator_id);
        let created = TokenService::new(controller.db.connection(), "test-pepper")
            .create_token("sub-alice", DEFAULT_AGENT_NAME)
            .expect("create token");

        let fixtures = if dual_provider {
            let secondary_url = secondary_provider_base_url
                .as_ref()
                .expect("secondary provider url");
            SmokeFixtures::new_dual_provider(
                &controller.public_base_url,
                &controller.mesh_base_url,
                &provider_base_url,
                &format!("{provider_base_url}/health"),
                secondary_url,
                &format!("{secondary_url}/health"),
            )
        } else {
            SmokeFixtures::new(
                &controller.public_base_url,
                &controller.mesh_base_url,
                &provider_base_url,
                &format!("{provider_base_url}/health"),
            )
        };

        let harness = Self {
            mode,
            clock,
            routes,
            log,
            litellm,
            netbird_broker,
            netbird_runtime,
            provider,
            secondary_provider,
            controller,
            provider_base_url,
            secondary_provider_base_url,
            agent_token: created.plaintext_token,
            fixtures: Some(fixtures),
            _runtime: None,
            _provider_shutdown: Some(provider_shutdown),
            _provider_task: Some(provider_task),
            _secondary_provider_shutdown: secondary_provider_shutdown,
            _secondary_provider_task: secondary_provider_task,
            _litellm_shutdown: Some(litellm_shutdown),
            _litellm_task: Some(litellm_task),
        };

        harness.provider.set_healthy(true);
        harness
    }

    pub fn inspection(&self) -> SmokeInspection<'_> {
        SmokeInspection::new(self.controller.db.connection())
    }

    pub fn fixtures(&self) -> &SmokeFixtures {
        self.fixtures.as_ref().expect("fixtures")
    }

    pub fn expected_model_name(&self) -> String {
        published_model(DEFAULT_AGENT_NAME, DEFAULT_PROVIDER_NAME, DEFAULT_MODEL)
    }

    pub fn controller_client(&self) -> HttpAgentController {
        default_controller_client(&agent::ControllerConfig {
            public_url: self.controller.public_base_url.clone(),
            mesh_url: self.controller.mesh_base_url.clone(),
        })
    }

    fn write_token_file(&self) {
        std::fs::write(
            self.fixtures().token_path.as_path(),
            &self.agent_token,
        )
        .expect("write token");
    }

    pub fn start_agent(&mut self) -> Result<AgentSession, StartupThroughRegistrationError> {
        self.write_token_file();
        let config_path = self.fixtures().config_path.clone();
        let controller = self.controller_client();
        let health_client = self.health_client();

        let planned = startup_until_provider_plan_with_deps(
            &config_path,
            &controller,
            &controller,
            self.netbird_runtime.as_ref(),
        )
        .map_err(StartupThroughRegistrationError::from)?;
        let proxy = start_proxies(planned).map_err(StartupThroughRegistrationError::Proxy)?;
        let health = check_provider_health_with_client(proxy, &health_client)
            .map_err(StartupThroughRegistrationError::Health)?;
        let token = health.proxy.planned.token.clone();
        let registered = register_activated_providers(health, &controller, &token)
            .map_err(StartupThroughRegistrationError::Registration)?;

        Ok(AgentSession {
            registered,
            controller,
            token,
            config_path,
            health_client,
        })
    }

    pub fn restart_agent_preserve_state(
        &mut self,
    ) -> Result<AgentSession, StartupThroughRegistrationError> {
        let setup_key_before = self.netbird_broker.setup_key_request_count();
        let reconnect_before = self.netbird_runtime.reconnect_call_count();
        let session = self.start_agent()?;
        assert_eq!(
            self.netbird_broker.setup_key_request_count(),
            setup_key_before,
            "restart must not request a new setup key"
        );
        assert!(
            self.netbird_runtime.reconnect_call_count() > reconnect_before,
            "restart must take reconnect path"
        );
        Ok(session)
    }

    pub fn advance_to_first_heartbeat(&self) {
        self.clock
            .advance_seconds(self.controller.db.connection(), 60);
    }

    pub fn advance_past_offline_timeout(&self) {
        self.clock
            .advance_seconds(self.controller.db.connection(), 181);
    }

    pub fn run_offline_scan(&self) -> OfflineScanOutcome {
        let conn = self.controller.db.connection();
        let monitor = OfflineMonitor::new(&self.controller.config, conn, self.litellm.as_ref());
        monitor
            .run_offline_scan(&self.clock.get())
            .expect("offline scan")
    }

    pub fn trigger_health_transition(&self, healthy: bool) {
        self.provider.set_healthy(healthy);
    }

    pub fn send_heartbeat_tick(&self, session: &AgentSession) -> Result<(), HeartbeatLoopError> {
        let health_results =
            refresh_provider_health(&session.registered.health.proxy, &session.health_client)
                .map_err(HeartbeatLoopError::Health)?;
        let request = build_heartbeat_request(&health_results)?;
        session
            .controller
            .heartbeat(session.token.expose_plaintext(), &request)
            .map_err(HeartbeatLoopError::Controller)
    }

    pub fn chat_via_litellm(
        &self,
        model_name: &str,
    ) -> Result<crate::fake_litellm::LiteLlmChatResponse, LiteLlmChatError> {
        self.block_on(self.litellm.chat_completion(
            model_name,
            serde_json::json!({
                "model": model_name,
                "messages": [{"role": "user", "content": "ping"}]
            }),
        ))
    }

    pub fn graceful_deregister(
        &self,
        session: AgentSession,
    ) -> Result<(), agent::ShutdownError> {
        let shutdown = ShutdownFlag::default();
        shutdown.request();
        let mut handle = CompletedHeartbeatHandle;
        graceful_shutdown(
            Some(session.registered),
            &session.controller,
            &session.token,
            &mut handle,
            Duration::from_secs(5),
        )
        .map(|_| ())
    }

    /// Submit a provider plan that omits named providers while keeping the rest.
    pub fn omit_providers_from_plan(
        &self,
        session: &AgentSession,
        keep: &[&str],
    ) -> Result<(), agent::AgentControllerError> {
        let mut providers = Vec::new();
        if keep.contains(&DEFAULT_PROVIDER_NAME) {
            providers.push(desired_provider_spec(
                DEFAULT_PROVIDER_NAME,
                &self.provider_base_url,
            ));
        }
        if keep.contains(&SECONDARY_PROVIDER_NAME) {
            let secondary_url = self
                .secondary_provider_base_url
                .as_ref()
                .expect("dual-provider harness required");
            providers.push(desired_provider_spec(
                SECONDARY_PROVIDER_NAME,
                secondary_url,
            ));
        }

        let request = ProviderPlanRequest::try_new(DEFAULT_AGENT_NAME.to_owned(), providers)
            .expect("provider plan request");
        session
            .controller
            .request_provider_plan(session.token.expose_plaintext(), &request)?;
        Ok(())
    }

    fn health_client(&self) -> HarnessHealthClient {
        let mut endpoints = HashMap::new();
        endpoints.insert(
            format!("{}/health", self.provider_base_url),
            Arc::clone(&self.provider),
        );
        if let (Some(secondary), Some(base_url)) =
            (&self.secondary_provider, &self.secondary_provider_base_url)
        {
            endpoints.insert(format!("{base_url}/health"), Arc::clone(secondary));
        }
        HarnessHealthClient { endpoints }
    }
}

pub struct AgentSession {
    pub registered: RegisteredStartupState,
    pub controller: HttpAgentController,
    pub token: agent::token::AgentToken,
    pub config_path: PathBuf,
    health_client: HarnessHealthClient,
}

fn build_heartbeat_request(
    health_results: &[ProviderHealthResult],
) -> Result<HeartbeatRequest, HeartbeatLoopError> {
    let providers = health_results
        .iter()
        .map(|result| {
            ProviderHeartbeat::try_new(result.provider_name.clone(), result.health.clone())
        })
        .collect::<Result<Vec<_>, _>>()
        .map_err(|err| HeartbeatLoopError::RequestBuild(err.to_string()))?;
    HeartbeatRequest::try_new(DEFAULT_AGENT_NAME.to_owned(), providers)
        .map_err(|err| HeartbeatLoopError::RequestBuild(err.to_string()))
}

#[derive(Clone)]
struct HarnessHealthClient {
    endpoints: HashMap<String, SharedFakeProvider>,
}

impl HealthHttpClient for HarnessHealthClient {
    fn get(&self, url: &str, _timeout_ms: u64) -> HealthHttpResult {
        let Some(provider) = self.endpoints.get(url) else {
            return HealthHttpResult::NetworkError {
                message: format!("unexpected health url: {url}"),
            };
        };
        if provider.is_healthy() {
            HealthHttpResult::Success { status_code: 200 }
        } else {
            HealthHttpResult::HttpError { status_code: 503 }
        }
    }
}

fn desired_provider_spec(provider_name: &str, base_url: &str) -> ProviderDesiredConfig {
    let (models, health_url) = match provider_name {
        DEFAULT_PROVIDER_NAME => (vec![DEFAULT_MODEL.to_owned()], format!("{base_url}/health")),
        SECONDARY_PROVIDER_NAME => (
            vec![SECONDARY_MODEL.to_owned()],
            format!("{base_url}/health"),
        ),
        other => panic!("unknown provider {other}"),
    };
    ProviderDesiredConfig::try_new(
        provider_name.to_owned(),
        format!("{base_url}/v1"),
        "openai".to_owned(),
        models,
        Some(health_url),
        None,
        None,
    )
    .expect("desired provider spec")
}
