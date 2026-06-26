//! Controller lifecycle integration tests: token, enroll, provider-plan, register,
//! deregister, offline timeout, and health reconciliation composed with real SQLite
//! and HTTP handlers plus fake OIDC, NetBird, and LiteLLM boundaries.

use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use common::{published_model_name, ProviderHealth};
use controller::auth::AuthStore;
use controller::http::{
    deregister_router, enroll_router, provider_plan_router, register_router, tokens_router,
    DeregisterAppState, EnrollAppState, LiteLlmModelRegistrar, LiteLlmRegistrationBoundary,
    ProviderPlanAppState, RegisterAppState, SetupKeyBroker, TokensAppState,
};
use controller::litellm::{
    CreatedLiteLlmModel, LiteLlmClientError, LiteLlmDeleteTarget, LiteLlmDeleter,
    LiteLlmModelAvailabilityRemover, LiteLlmModelPayload,
};
use controller::monitor::{record_agent_heartbeat, OfflineMonitor};
use controller::providers::{
    reconcile_provider_health, ProviderHealthLiteLlm, ProviderHealthTransition,
};
use controller::testutil::{test_env_map, TestDb};
use controller::{Config, FixedClock};
use http_body_util::BodyExt;
use rusqlite::params;
use serde_json::Value;
use tower::ServiceExt;

const T0: &str = "2026-06-24T12:00:00.000000Z";
const MESH_IP: &str = "100.64.0.5";
const SETUP_KEY: &str = "nb-setup-key-lifecycle-test";
const OIDC_SUBJECT: &str = "sub-lifecycle-operator";
const OPERATOR_DISPLAY: &str = "Lifecycle Operator";
const OFFLINE_TIMEOUT_SECS: u64 = 180;

static AGENT_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn unique_agent_name() -> String {
    format!(
        "lifecycle-agent-{}",
        AGENT_COUNTER.fetch_add(1, Ordering::SeqCst)
    )
}

fn lifecycle_config(db: &TestDb) -> Config {
    let mut env = test_env_map(db.canonical_path().to_string_lossy().into_owned());
    env.insert("CONTROLLER_HEARTBEAT_INTERVAL_SECS".into(), "60".into());
    env.insert("CONTROLLER_OFFLINE_TIMEOUT_SECS".into(), OFFLINE_TIMEOUT_SECS.to_string());
    env.insert("CONTROLLER_MONITOR_INTERVAL_SECS".into(), "60".into());
    Config::from_env_map(env).expect("lifecycle config")
}

// --- Fake NetBird broker ---

struct FakeNetbirdBroker {
    calls: Arc<AtomicUsize>,
    last_agent_name: Arc<Mutex<Option<String>>>,
}

impl FakeNetbirdBroker {
    fn new() -> Self {
        Self {
            calls: Arc::new(AtomicUsize::new(0)),
            last_agent_name: Arc::new(Mutex::new(None)),
        }
    }

    fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn last_agent_name(&self) -> Option<String> {
        self.last_agent_name.lock().expect("lock").clone()
    }
}

impl SetupKeyBroker for FakeNetbirdBroker {
    fn create_setup_key(
        &self,
        agent_name: &str,
    ) -> Result<controller::netbird::CreatedSetupKey, controller::netbird::NetbirdBrokerError>
    {
        self.calls.fetch_add(1, Ordering::SeqCst);
        *self.last_agent_name.lock().expect("lock") = Some(agent_name.to_owned());
        Ok(controller::netbird::CreatedSetupKey {
            setup_key: SETUP_KEY.to_owned(),
        })
    }
}

// --- Fake LiteLLM admin API ---

#[derive(Debug, Clone, PartialEq, Eq)]
enum LiteLlmRecordedCall {
    Create(LiteLlmModelPayload),
    Delete(LiteLlmDeleteTarget),
}

struct FakeLiteLlm {
    calls: Mutex<Vec<LiteLlmRecordedCall>>,
    create_counter: AtomicUsize,
    deleted_targets: Mutex<HashSet<String>>,
}

impl FakeLiteLlm {
    fn new() -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            create_counter: AtomicUsize::new(0),
            deleted_targets: Mutex::new(HashSet::new()),
        }
    }

    fn recorded_calls(&self) -> Vec<LiteLlmRecordedCall> {
        self.calls.lock().expect("lock").clone()
    }

    fn create_calls(&self) -> Vec<LiteLlmModelPayload> {
        self.recorded_calls()
            .into_iter()
            .filter_map(|call| match call {
                LiteLlmRecordedCall::Create(payload) => Some(payload),
                _ => None,
            })
            .collect()
    }

    fn delete_calls(&self) -> Vec<LiteLlmDeleteTarget> {
        self.recorded_calls()
            .into_iter()
            .filter_map(|call| match call {
                LiteLlmRecordedCall::Delete(target) => Some(target),
                _ => None,
            })
            .collect()
    }

    fn next_litellm_id(&self) -> String {
        let idx = self.create_counter.fetch_add(1, Ordering::SeqCst);
        format!("litellm-model-id-{idx}")
    }

    fn target_key(target: &LiteLlmDeleteTarget) -> String {
        match target {
            LiteLlmDeleteTarget::PublishedModelName(name) => format!("name:{name}"),
            LiteLlmDeleteTarget::LiteLlmModelId(id) => format!("id:{id}"),
        }
    }
}

impl LiteLlmModelRegistrar for FakeLiteLlm {
    fn create_model(
        &self,
        payload: &LiteLlmModelPayload,
    ) -> Result<CreatedLiteLlmModel, LiteLlmClientError> {
        self.calls
            .lock()
            .expect("lock")
            .push(LiteLlmRecordedCall::Create(payload.clone()));
        Ok(CreatedLiteLlmModel {
            published_model_name: payload.model_name.clone(),
            litellm_model_id: Some(self.next_litellm_id()),
        })
    }
}

impl LiteLlmDeleter for FakeLiteLlm {
    fn delete_model(&self, target: LiteLlmDeleteTarget) -> Result<(), LiteLlmClientError> {
        self.calls
            .lock()
            .expect("lock")
            .push(LiteLlmRecordedCall::Delete(target.clone()));
        // Delete-missing is success (issue 020 contract).
        let key = Self::target_key(&target);
        let mut deleted = self.deleted_targets.lock().expect("lock");
        if deleted.contains(&key) {
            return Ok(());
        }
        deleted.insert(key);
        Ok(())
    }
}

impl ProviderHealthLiteLlm for FakeLiteLlm {
    fn create_model(
        &self,
        payload: &LiteLlmModelPayload,
    ) -> Result<CreatedLiteLlmModel, LiteLlmClientError> {
        LiteLlmModelRegistrar::create_model(self, payload)
    }
}

// --- Integration harness ---

struct BaselineState {
    models: Vec<String>,
    mesh_port: u16,
    agent_token: String,
}

struct LifecycleHarness {
    db: TestDb,
    config: Config,
    netbird: Arc<FakeNetbirdBroker>,
    litellm: Arc<FakeLiteLlm>,
    app: Router,
}

impl LifecycleHarness {
    fn new() -> Self {
        let db = TestDb::new();
        let config = lifecycle_config(&db);
        let clock: Arc<dyn controller::Clock> = Arc::new(FixedClock::new(T0));
        let netbird = Arc::new(FakeNetbirdBroker::new());
        let litellm = Arc::new(FakeLiteLlm::new());
        let db_handle = Arc::new(Mutex::new(db.open_second_handle()));

        seed_healthy_reconciliation(&db);

        let tokens = tokens_router(TokensAppState {
            config: config.clone(),
            db: Arc::clone(&db_handle),
            clock: Arc::clone(&clock),
            availability: Arc::new(LiteLlmModelAvailabilityRemover::new(
                Arc::clone(&litellm) as Arc<dyn LiteLlmDeleter>,
            )),
        });
        let enroll = enroll_router(EnrollAppState {
            config: config.clone(),
            db: Arc::clone(&db_handle),
            broker: Arc::clone(&netbird) as Arc<dyn SetupKeyBroker>,
        });
        let provider_plan = provider_plan_router(ProviderPlanAppState {
            config: config.clone(),
            db: Arc::clone(&db_handle),
            clock: Arc::clone(&clock),
            litellm_deleter: Arc::clone(&litellm) as Arc<dyn LiteLlmDeleter>,
        });
        let register = register_router(RegisterAppState {
            config: config.clone(),
            db: Arc::clone(&db_handle),
            clock: Arc::clone(&clock),
            litellm: Arc::clone(&litellm) as Arc<dyn LiteLlmRegistrationBoundary>,
        });
        let deregister = deregister_router(DeregisterAppState {
            config: config.clone(),
            db: Arc::clone(&db_handle),
            clock: Arc::clone(&clock),
            litellm: Arc::clone(&litellm) as Arc<dyn LiteLlmDeleter>,
        });

        let app = Router::new()
            .merge(tokens)
            .merge(enroll)
            .merge(provider_plan)
            .merge(register)
            .merge(deregister);

        Self {
            db,
            config,
            netbird,
            litellm,
            app,
        }
    }

    fn seed_completed_operator_session(&self, polling_handle: &str) {
        let store = AuthStore::new(self.db.connection());
        store
            .create_pending_session(
                "lifecycle-operator",
                polling_handle,
                "oidc-state-lifecycle",
                "oidc-nonce-lifecycle",
                T0,
            )
            .expect("pending session");
        store
            .complete("oidc-state-lifecycle", OIDC_SUBJECT, OPERATOR_DISPLAY, T0)
            .expect("complete session");
    }

    async fn create_agent_token(&self, polling_handle: &str, agent_name: &str) -> String {
        let resp = self
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/agent-tokens")
                    .header("content-type", "application/json")
                    .header("authorization", format!("Bearer {polling_handle}"))
                    .body(Body::from(
                        serde_json::json!({ "agent_name": agent_name }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .expect("create token");
        assert_eq!(resp.status(), StatusCode::CREATED);
        let bytes = resp.into_body().collect().await.expect("body").to_bytes();
        String::from_utf8(bytes.to_vec()).expect("token utf8")
    }

    async fn enroll(&self, agent_name: &str, agent_token: &str) -> Value {
        let resp = self
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/enroll")
                    .header("content-type", "application/json")
                    .header("authorization", format!("Bearer {agent_token}"))
                    .body(Body::from(
                        serde_json::json!({ "agent_name": agent_name }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .expect("enroll");
        assert_eq!(resp.status(), StatusCode::OK);
        json_body(resp).await
    }

    async fn provider_plan(&self, agent_name: &str, agent_token: &str, providers: Value) -> Value {
        let resp = self
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/provider-plan")
                    .header("content-type", "application/json")
                    .header("authorization", format!("Bearer {agent_token}"))
                    .body(Body::from(
                        serde_json::json!({
                            "agent_name": agent_name,
                            "providers": providers,
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .expect("provider plan");
        assert_eq!(resp.status(), StatusCode::OK);
        json_body(resp).await
    }

    async fn register(
        &self,
        agent_name: &str,
        agent_token: &str,
        mesh_port: u16,
        provider_name: &str,
        models: &[&str],
    ) {
        let provider = serde_json::json!({
            "provider_name": provider_name,
            "mesh_port": mesh_port,
            "litellm_adapter": "openai",
            "models": models,
            "health": { "healthy": true },
            "activation_status": "Active",
        });
        let resp = self
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/register")
                    .header("content-type", "application/json")
                    .header("authorization", format!("Bearer {agent_token}"))
                    .body(Body::from(
                        serde_json::json!({
                            "agent_name": agent_name,
                            "mesh_ip": MESH_IP,
                            "providers": [provider],
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .expect("register");
        assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    }

    async fn deregister(&self, agent_name: &str, agent_token: &str) -> StatusCode {
        let resp = self
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/deregister")
                    .header("content-type", "application/json")
                    .header("authorization", format!("Bearer {agent_token}"))
                    .body(Body::from(
                        serde_json::json!({ "agent_name": agent_name }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .expect("deregister");
        resp.status()
    }

    async fn revoke_token(&self, polling_handle: &str, agent_name: &str) -> StatusCode {
        let resp = self
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri(format!("/agent-tokens/{agent_name}"))
                    .header("authorization", format!("Bearer {polling_handle}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("revoke token");
        resp.status()
    }

    fn run_offline_scan(&self, now: &str) -> controller::monitor::OfflineScanOutcome {
        OfflineMonitor::new(&self.config, self.db.connection(), self.litellm.as_ref())
            .run_offline_scan(now)
            .expect("offline scan")
    }

    fn reconcile_health(
        &self,
        agent_name: &str,
        provider_name: &str,
        healthy: bool,
        now: &str,
    ) -> controller::providers::ProviderHealthOutcome {
        let health = ProviderHealth {
            healthy,
            status_message: if healthy {
                None
            } else {
                Some("provider unreachable".to_owned())
            },
        };
        reconcile_provider_health(
            self.db.connection(),
            self.litellm.as_ref(),
            agent_name,
            provider_name,
            &health,
            now,
        )
        .expect("reconcile health")
    }

    async fn setup_registered_baseline(
        &self,
        agent_name: &str,
        provider_name: &str,
        models: &[&str],
    ) -> BaselineState {
        let polling_handle = format!("poll-{agent_name}");
        self.seed_completed_operator_session(&polling_handle);
        let agent_token = self.create_agent_token(&polling_handle, agent_name).await;

        let enroll_body = self.enroll(agent_name, &agent_token).await;
        assert_eq!(enroll_body["setup_key"], SETUP_KEY);
        assert_eq!(self.netbird.call_count(), 1);
        assert_eq!(self.netbird.last_agent_name().as_deref(), Some(agent_name));

        let provider_specs: Vec<Value> = vec![provider_json(provider_name, models)];
        let first_plan = self
            .provider_plan(agent_name, &agent_token, Value::Array(provider_specs.clone()))
            .await;
        let mesh_port = first_plan["assignments"][0]["mesh_port"]
            .as_u64()
            .expect("mesh port") as u16;

        let second_plan = self
            .provider_plan(agent_name, &agent_token, Value::Array(provider_specs))
            .await;
        assert_eq!(
            second_plan["assignments"][0]["mesh_port"].as_u64(),
            Some(mesh_port as u64),
            "repeated provider-plan must preserve mesh port"
        );

        self.register(agent_name, &agent_token, mesh_port, provider_name, models)
            .await;

        let create_calls = self.litellm.create_calls();
        assert_eq!(create_calls.len(), models.len());
        for model in models {
            let published = published_model_name(agent_name, provider_name, model);
            assert!(
                create_calls
                    .iter()
                    .any(|payload| payload.model_name == published),
                "expected LiteLLM create for {published}"
            );
        }

        record_agent_heartbeat(self.db.connection(), agent_name, T0).expect("heartbeat");

        BaselineState {
            models: models.iter().map(|m| (*m).to_owned()).collect(),
            mesh_port,
            agent_token,
        }
    }

    fn litellm_rows(&self, agent_name: &str) -> Vec<(String, String)> {
        let conn = self.db.connection();
        let mut stmt = conn
            .prepare(
                "SELECT lm.published_model_name, lm.litellm_model_id
                 FROM litellm_models lm
                 INNER JOIN provider_models pm ON pm.id = lm.provider_model_id
                 INNER JOIN providers p ON p.id = pm.provider_id
                 INNER JOIN agents a ON a.id = p.agent_id
                 WHERE a.agent_name = ?1
                 ORDER BY lm.published_model_name",
            )
            .expect("stmt");
        stmt.query_map([agent_name], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
            .expect("query")
            .collect::<Result<Vec<_>, _>>()
            .expect("rows")
    }

    fn assigned_mesh_port(&self, agent_name: &str, provider_name: &str) -> i64 {
        self.db
            .connection()
            .query_row(
                "SELECT p.assigned_mesh_port
                 FROM providers p
                 INNER JOIN agents a ON a.id = p.agent_id
                 WHERE a.agent_name = ?1 AND p.name = ?2",
                params![agent_name, provider_name],
                |row| row.get::<_, i64>(0),
            )
            .expect("mesh port")
    }

    fn provider_runtime_status(&self, agent_name: &str, provider_name: &str) -> String {
        self.db
            .connection()
            .query_row(
                "SELECT p.runtime_status
                 FROM providers p
                 INNER JOIN agents a ON a.id = p.agent_id
                 WHERE a.agent_name = ?1 AND p.name = ?2",
                params![agent_name, provider_name],
                |row| row.get::<_, String>(0),
            )
            .expect("runtime status")
    }

    fn agent_token_count(&self) -> i64 {
        self.db
            .connection()
            .query_row("SELECT COUNT(*) FROM agent_tokens", [], |row| row.get::<_, i64>(0))
            .expect("token count")
    }

    fn agent_count(&self) -> i64 {
        self.db
            .connection()
            .query_row("SELECT COUNT(*) FROM agents", [], |row| row.get::<_, i64>(0))
            .expect("agent count")
    }

    fn provider_count(&self) -> i64 {
        self.db
            .connection()
            .query_row("SELECT COUNT(*) FROM providers", [], |row| row.get::<_, i64>(0))
            .expect("provider count")
    }

    fn desired_active(&self, agent_name: &str, provider_name: &str) -> bool {
        self.db
            .connection()
            .query_row(
                "SELECT p.desired_active
                 FROM providers p
                 INNER JOIN agents a ON a.id = p.agent_id
                 WHERE a.agent_name = ?1 AND p.name = ?2",
                params![agent_name, provider_name],
                |row| row.get::<_, i64>(0),
            )
            .expect("desired_active")
            != 0
    }

    fn litellm_rows_for_provider(&self, agent_name: &str, provider_name: &str) -> Vec<(String, String)> {
        let conn = self.db.connection();
        let mut stmt = conn
            .prepare(
                "SELECT lm.published_model_name, lm.litellm_model_id
                 FROM litellm_models lm
                 INNER JOIN provider_models pm ON pm.id = lm.provider_model_id
                 INNER JOIN providers p ON p.id = pm.provider_id
                 INNER JOIN agents a ON a.id = p.agent_id
                 WHERE a.agent_name = ?1 AND p.name = ?2
                 ORDER BY lm.published_model_name",
            )
            .expect("stmt");
        stmt.query_map(params![agent_name, provider_name], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
            .expect("query")
            .collect::<Result<Vec<_>, _>>()
            .expect("rows")
    }
}

fn seed_healthy_reconciliation(db: &TestDb) {
    db.connection()
        .execute(
            "INSERT INTO reconciliation_state (status, last_success_at, updated_at)
             VALUES ('healthy', ?1, ?1)",
            [T0],
        )
        .expect("seed reconciliation");
}

fn provider_json(name: &str, models: &[&str]) -> Value {
    serde_json::json!({
        "provider_name": name,
        "base_url": "http://10.0.0.2:11434",
        "litellm_adapter": "openai",
        "models": models,
        "api_key": "sk-secret",
        "health_url": "http://10.0.0.2:11434/health",
    })
}

async fn json_body(response: axum::response::Response) -> Value {
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    serde_json::from_slice(&bytes).expect("json body")
}

#[tokio::test]
async fn revoke_token_removes_models() {
    let harness = LifecycleHarness::new();
    let agent_name = unique_agent_name();
    let provider_name = "ollama";
    let models = ["llama3"];

    let baseline = harness
        .setup_registered_baseline(&agent_name, provider_name, &models)
        .await;

    assert_eq!(harness.litellm_rows(&agent_name).len(), 1);
    let mesh_port_before = harness.assigned_mesh_port(&agent_name, provider_name);
    let agent_count_before = harness.agent_count();
    let delete_calls_before = harness.litellm.delete_calls().len();

    let polling_handle = format!("poll-{agent_name}");
    assert_eq!(
        harness.revoke_token(&polling_handle, &agent_name).await,
        StatusCode::NO_CONTENT
    );

    assert_eq!(harness.litellm.delete_calls().len(), delete_calls_before + 1);
    assert_eq!(harness.litellm_rows(&agent_name).len(), 0);

    let published = published_model_name(&agent_name, provider_name, "llama3");
    assert!(
        harness
            .litellm
            .delete_calls()
            .iter()
            .any(|target| matches!(
                target,
                LiteLlmDeleteTarget::PublishedModelName(name) if name == &published
            ) || matches!(
                target,
                LiteLlmDeleteTarget::LiteLlmModelId(_)
            )),
        "expected LiteLLM delete for {published}"
    );

    assert_eq!(harness.agent_count(), agent_count_before);
    assert_eq!(
        harness.assigned_mesh_port(&agent_name, provider_name),
        mesh_port_before
    );
    assert_eq!(
        harness.provider_runtime_status(&agent_name, provider_name),
        "inactive"
    );

    let _ = baseline;
}

#[tokio::test]
async fn register_then_deregister() {
    let harness = LifecycleHarness::new();
    let agent_name = unique_agent_name();
    let provider_name = "ollama";
    let models = ["llama3", "mistral"];

    let baseline = harness
        .setup_registered_baseline(&agent_name, provider_name, &models)
        .await;

    let rows_before = harness.litellm_rows(&agent_name);
    assert_eq!(rows_before.len(), models.len());
    assert!(rows_before.iter().all(|(_, id)| !id.is_empty()));

    let mesh_port_before = harness.assigned_mesh_port(&agent_name, provider_name);

    assert_eq!(
        harness
            .deregister(&agent_name, &baseline.agent_token)
            .await,
        StatusCode::NO_CONTENT
    );

    assert_eq!(harness.litellm_rows(&agent_name).len(), 0);
    assert_eq!(harness.litellm.delete_calls().len(), models.len());
    assert_eq!(
        harness.provider_runtime_status(&agent_name, provider_name),
        "inactive"
    );
    assert_eq!(
        harness.assigned_mesh_port(&agent_name, provider_name),
        mesh_port_before
    );
    assert_eq!(harness.agent_count(), 1);
    assert_eq!(harness.agent_token_count(), 1);
    assert_eq!(harness.provider_count(), 1);

    // Repeated deregister remains harmless.
    assert_eq!(
        harness
            .deregister(&agent_name, &baseline.agent_token)
            .await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(harness.litellm.delete_calls().len(), models.len());
    assert_eq!(harness.litellm_rows(&agent_name).len(), 0);
}

#[tokio::test]
async fn register_then_timeout_cleanup() {
    let harness = LifecycleHarness::new();
    let agent_name = unique_agent_name();
    let provider_name = "ollama";
    let models = ["llama3"];

    let baseline = harness
        .setup_registered_baseline(&agent_name, provider_name, &models)
        .await;

    // Heartbeat recorded at T0 during baseline; scan at T0 must not take the agent offline.
    let before_cutoff = harness.run_offline_scan(T0);
    assert_eq!(before_cutoff.stale_agents_found, 0);
    assert_eq!(harness.litellm_rows(&agent_name).len(), 1);

    // Advance injected time past the 180s offline timeout without a fresh heartbeat.
    let after_cutoff = harness.run_offline_scan("2026-06-24T12:04:00.000000Z");
    assert_eq!(after_cutoff.stale_agents_found, 1);
    assert_eq!(after_cutoff.agents_taken_offline, vec![agent_name.clone()]);
    assert_eq!(harness.litellm_rows(&agent_name).len(), 0);
    assert_eq!(harness.litellm.delete_calls().len(), 1);
    assert_eq!(
        harness.provider_runtime_status(&agent_name, provider_name),
        "unavailable"
    );
    assert_eq!(
        harness.assigned_mesh_port(&agent_name, provider_name),
        baseline.mesh_port as i64
    );

    let repeated = harness.run_offline_scan("2026-06-24T12:05:00.000000Z");
    assert_eq!(repeated.stale_agents_found, 0);
    assert_eq!(harness.litellm.delete_calls().len(), 1);
    assert_eq!(harness.litellm_rows(&agent_name).len(), 0);
}

#[tokio::test]
async fn register_then_unhealthy_delete_then_healthy_recreate() {
    let harness = LifecycleHarness::new();
    let agent_name = unique_agent_name();
    let provider_name = "ollama";
    let models = ["llama3", "mistral"];

    let baseline = harness
        .setup_registered_baseline(&agent_name, provider_name, &models)
        .await;

    let ids_before: Vec<String> = harness
        .litellm_rows(&agent_name)
        .into_iter()
        .map(|(_, id)| id)
        .collect();
    assert_eq!(ids_before.len(), models.len());

    let mesh_port_before = harness.assigned_mesh_port(&agent_name, provider_name);
    let delete_calls_before = harness.litellm.delete_calls().len();

    let unhealthy = harness.reconcile_health(
        &agent_name,
        provider_name,
        false,
        "2026-06-24T12:02:00.000000Z",
    );
    assert_eq!(unhealthy.transition, ProviderHealthTransition::Delete);
    assert_eq!(harness.litellm_rows(&agent_name).len(), 0);
    assert_eq!(harness.litellm.delete_calls().len(), delete_calls_before + models.len());
    assert_eq!(
        harness.provider_runtime_status(&agent_name, provider_name),
        "unavailable"
    );
    assert_eq!(
        harness.assigned_mesh_port(&agent_name, provider_name),
        mesh_port_before
    );

    let repeated_unhealthy = harness.reconcile_health(
        &agent_name,
        provider_name,
        false,
        "2026-06-24T12:03:00.000000Z",
    );
    assert_eq!(repeated_unhealthy.transition, ProviderHealthTransition::NoOp);
    assert_eq!(harness.litellm.create_calls().len(), models.len());

    let create_calls_before = harness.litellm.create_calls().len();
    let healthy = harness.reconcile_health(
        &agent_name,
        provider_name,
        true,
        "2026-06-24T12:04:00.000000Z",
    );
    assert_eq!(healthy.transition, ProviderHealthTransition::Create);
    assert_eq!(harness.litellm_rows(&agent_name).len(), models.len());
    assert_eq!(harness.litellm.create_calls().len(), create_calls_before + models.len());

    let ids_after: Vec<String> = harness
        .litellm_rows(&agent_name)
        .into_iter()
        .map(|(_, id)| id)
        .collect();
    assert_eq!(ids_after.len(), models.len());
    assert_ne!(ids_after, ids_before, "healthy recovery must refresh LiteLLM ids");

    for model in &baseline.models {
        let published = published_model_name(&agent_name, provider_name, model);
        assert!(
            harness
                .litellm_rows(&agent_name)
                .iter()
                .any(|(name, _)| name == &published)
        );
    }

    let repeated_healthy = harness.reconcile_health(
        &agent_name,
        provider_name,
        true,
        "2026-06-24T12:05:00.000000Z",
    );
    assert_eq!(repeated_healthy.transition, ProviderHealthTransition::NoOp);
    assert_eq!(harness.litellm.create_calls().len(), create_calls_before + models.len());
}

#[tokio::test]
async fn provider_plan_omitted_provider_removes_litellm_models() {
    let harness = LifecycleHarness::new();
    let agent_name = "alice-workstation";
    let polling_handle = "poll-alice-workstation";
    harness.seed_completed_operator_session(polling_handle);
    let agent_token = harness.create_agent_token(polling_handle, agent_name).await;
    harness.enroll(agent_name, &agent_token).await;

    let both_providers = serde_json::json!([
        provider_json("ollama", &["llama3"]),
        provider_json("vllm-a", &["llama3-70b"]),
    ]);
    let first_plan = harness
        .provider_plan(agent_name, &agent_token, both_providers.clone())
        .await;
    let ollama_port = first_plan["assignments"]
        .as_array()
        .expect("assignments")
        .iter()
        .find(|assignment| assignment["provider_name"] == "ollama")
        .and_then(|assignment| assignment["mesh_port"].as_u64())
        .expect("ollama port") as u16;
    let vllm_port = first_plan["assignments"]
        .as_array()
        .expect("assignments")
        .iter()
        .find(|assignment| assignment["provider_name"] == "vllm-a")
        .and_then(|assignment| assignment["mesh_port"].as_u64())
        .expect("vllm port") as u16;

    harness
        .register(agent_name, &agent_token, ollama_port, "ollama", &["llama3"])
        .await;
    harness
        .register(
            agent_name,
            &agent_token,
            vllm_port,
            "vllm-a",
            &["llama3-70b"],
        )
        .await;

    assert_eq!(harness.litellm_rows_for_provider(agent_name, "vllm-a").len(), 1);
    let delete_calls_before = harness.litellm.delete_calls().len();

    let ollama_only = serde_json::json!([provider_json("ollama", &["llama3"])]);
    harness
        .provider_plan(agent_name, &agent_token, ollama_only)
        .await;

    assert!(!harness.desired_active(agent_name, "vllm-a"));
    assert!(harness.desired_active(agent_name, "ollama"));
    assert_eq!(
        harness.assigned_mesh_port(agent_name, "vllm-a"),
        vllm_port as i64
    );
    assert_eq!(harness.litellm_rows_for_provider(agent_name, "vllm-a").len(), 0);
    assert_eq!(harness.litellm.delete_calls().len(), delete_calls_before + 1);

    let vllm_published = published_model_name(agent_name, "vllm-a", "llama3-70b");
    let delete_calls = harness.litellm.delete_calls();
    let delete_target = delete_calls.last().expect("delete call");
    let matches_expected = match delete_target {
        LiteLlmDeleteTarget::LiteLlmModelId(_) => true,
        LiteLlmDeleteTarget::PublishedModelName(name) => name == &vllm_published,
    };
    assert!(
        matches_expected,
        "expected LiteLLM delete by id or published name fallback"
    );
}
