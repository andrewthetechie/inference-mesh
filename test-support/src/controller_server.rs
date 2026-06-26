use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::Router;
use controller::http::LiteLlmRegistrationBoundary;
use controller::litellm::LiteLlmDeleter;
use controller::providers::ProviderHealthLiteLlm;
use controller::{
    deregister_router, enroll_router, heartbeat_router, provider_plan_router, register_router,
    Config, DeregisterAppState, EnrollAppState, HeartbeatAppState, ProviderPlanAppState,
    RegisterAppState, SetupKeyBroker,
};
use rusqlite::Connection;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::fake_litellm::SharedFakeLiteLlm;
use crate::fake_time::SharedFakeClock;
use crate::inspection::SmokeDb;

/// In-process controller HTTP server with real router wiring and fake external boundaries.
///
/// Smoke tests compose mesh routers directly (not `build_controller_http_runtime`) so CI can
/// run without OIDC discovery. Production dual-listener serving is covered in
/// `crates/controller/src/runtime.rs`.
pub struct ControllerServer {
    pub db: SmokeDb,
    pub public_base_url: String,
    pub mesh_base_url: String,
    pub config: Config,
    db_shared: Arc<Mutex<Connection>>,
    _handle: JoinHandle<()>,
    _shutdown: oneshot::Sender<()>,
}

impl ControllerServer {
    pub async fn spawn(
        clock: SharedFakeClock,
        litellm: SharedFakeLiteLlm,
        broker: Arc<dyn SetupKeyBroker>,
        now: &str,
    ) -> Self {
        let db = SmokeDb::new();
        db.seed_healthy_reconciliation(now);
        let db_shared = db.shared_connection();

        let mut env = smoke_controller_env(db.path());
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind controller");
        let addr = listener.local_addr().expect("local addr");
        let base_url = format!("http://{addr}");
        env.insert("CONTROLLER_PUBLIC_BASE_URL".to_owned(), base_url.clone());
        let config = Config::from_env_map(env).expect("controller config");

        let litellm_reg: Arc<dyn LiteLlmRegistrationBoundary> = litellm.clone();
        let litellm_del: Arc<dyn LiteLlmDeleter> = litellm.clone();
        let litellm_health: Arc<dyn ProviderHealthLiteLlm> = litellm.clone();

        let register_state = RegisterAppState {
            config: config.clone(),
            db: Arc::clone(&db_shared),
            clock: Arc::clone(&clock) as Arc<dyn controller::auth::Clock>,
            litellm: litellm_reg,
        };
        let deregister_state = DeregisterAppState {
            config: config.clone(),
            db: Arc::clone(&db_shared),
            clock: Arc::clone(&clock) as Arc<dyn controller::auth::Clock>,
            litellm: litellm_del,
        };
        let heartbeat_state = HeartbeatAppState {
            config: config.clone(),
            db: Arc::clone(&db_shared),
            clock: Arc::clone(&clock) as Arc<dyn controller::auth::Clock>,
            litellm: litellm_health,
        };
        let plan_state = ProviderPlanAppState {
            config: config.clone(),
            db: Arc::clone(&db_shared),
            clock: Arc::clone(&clock) as Arc<dyn controller::auth::Clock>,
            litellm_deleter: Arc::clone(&litellm) as Arc<dyn LiteLlmDeleter>,
        };
        let enroll_state = EnrollAppState {
            config: config.clone(),
            db: Arc::clone(&db_shared),
            broker,
        };

        let app = Router::new()
            .merge(enroll_router(enroll_state))
            .merge(provider_plan_router(plan_state))
            .merge(register_router(register_state))
            .merge(heartbeat_router(heartbeat_state))
            .merge(deregister_router(deregister_state));

        let (shutdown_tx, shutdown_rx) = oneshot::channel();
        let handle = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = shutdown_rx.await;
                })
                .await
                .expect("serve controller");
        });

        Self {
            db,
            public_base_url: base_url.clone(),
            mesh_base_url: base_url,
            config,
            db_shared,
            _handle: handle,
            _shutdown: shutdown_tx,
        }
    }

    pub fn connection(&self) -> Arc<Mutex<Connection>> {
        Arc::clone(&self.db_shared)
    }
}

fn smoke_controller_env(sqlite_path: &std::path::Path) -> HashMap<String, String> {
    HashMap::from([
        (
            "CONTROLLER_SQLITE_PATH".to_owned(),
            sqlite_path.to_string_lossy().into_owned(),
        ),
        (
            "CONTROLLER_PUBLIC_BIND_ADDR".to_owned(),
            "127.0.0.1:8443".to_owned(),
        ),
        (
            "CONTROLLER_MESH_BIND_ADDR".to_owned(),
            "127.0.0.1:9443".to_owned(),
        ),
        (
            "CONTROLLER_PUBLIC_BASE_URL".to_owned(),
            "http://controller.test.example".to_owned(),
        ),
        (
            "CONTROLLER_LITELLM_ADMIN_URL".to_owned(),
            "http://litellm.test.example".to_owned(),
        ),
        (
            "CONTROLLER_LITELLM_ADMIN_KEY".to_owned(),
            "test-litellm-key".to_owned(),
        ),
        (
            "CONTROLLER_NETBIRD_MANAGEMENT_URL".to_owned(),
            "https://netbird.test.example".to_owned(),
        ),
        (
            "CONTROLLER_NETBIRD_MANAGEMENT_TOKEN".to_owned(),
            "test-netbird-token".to_owned(),
        ),
        (
            "CONTROLLER_OIDC_ISSUER_URL".to_owned(),
            "https://auth.test.example/application/o/controller/".to_owned(),
        ),
        (
            "CONTROLLER_OIDC_CLIENT_ID".to_owned(),
            "test-client-id".to_owned(),
        ),
        (
            "CONTROLLER_OIDC_CLIENT_SECRET".to_owned(),
            "test-oidc-secret".to_owned(),
        ),
        (
            "CONTROLLER_OIDC_CALLBACK_URL".to_owned(),
            "https://controller.test.example/auth/callback".to_owned(),
        ),
        (
            "CONTROLLER_AGENT_TOKEN_PEPPER".to_owned(),
            "test-pepper".to_owned(),
        ),
        ("CONTROLLER_MESH_PORT_START".to_owned(), "21000".to_owned()),
        ("CONTROLLER_MESH_PORT_END".to_owned(), "21999".to_owned()),
        (
            "CONTROLLER_HEARTBEAT_INTERVAL_SECS".to_owned(),
            "60".to_owned(),
        ),
        (
            "CONTROLLER_OFFLINE_TIMEOUT_SECS".to_owned(),
            "180".to_owned(),
        ),
        (
            "CONTROLLER_MONITOR_INTERVAL_SECS".to_owned(),
            "60".to_owned(),
        ),
        (
            "CONTROLLER_GRACEFUL_DEREGISTRATION_TIMEOUT_SECS".to_owned(),
            "10".to_owned(),
        ),
    ])
}

/// Fixed clock alias kept for compatibility with controller unit tests.
pub use controller::FixedClock as ControllerFixedClock;
