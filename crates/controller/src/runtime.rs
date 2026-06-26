//! Production HTTP runtime factory for the controller.
//!
//! `ModelAvailabilityBoundary`: production uses [`LiteLlmModelAvailabilityRemover`]
//! so agent token revocation synchronously deletes LiteLLM models and clears local
//! availability rows. [`NoopModelAvailabilityRemover`] is reserved for tests only.

use std::fmt;
use std::future::Future;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::Router;
use rusqlite::Connection;
use tokio::net::TcpListener;
use tokio::sync::Notify;

use crate::auth::{
    AuthentikCodeExchanger, AuthentikIdTokenVerifier, Clock, CodeExchanger, IdTokenVerifier,
    OidcError, SystemClock, SystemTokenGenerator, TokenGenerator,
};
use crate::config::Config;
use crate::http::{
    agents_router, auth_router, deregister_router, enroll_router, heartbeat_router,
    provider_plan_router, providers_router, register_router, tokens_router, AgentsAppState,
    AppState, DeregisterAppState, EnrollAppState, HeartbeatAppState, ProviderPlanAppState,
    ProvidersAppState, RegisterAppState, SetupKeyBroker, TokensAppState,
};
use crate::litellm::{
    LiteLlmClient, LiteLlmClientError, LiteLlmDeleter, LiteLlmModelAvailabilityRemover,
    ModelAvailabilityBoundary,
};
use crate::netbird::{NetbirdBroker, NetbirdBrokerError};

/// Composed public and mesh HTTP routers with shared runtime dependencies.
pub struct ControllerHttpRuntime {
    pub public_router: Router,
    pub mesh_router: Router,
    pub db: Arc<Mutex<Connection>>,
    pub litellm: Arc<LiteLlmClient>,
}

/// Error building the controller HTTP runtime.
#[derive(Debug)]
pub enum ControllerRuntimeError {
    LiteLlm(LiteLlmClientError),
    Netbird(NetbirdBrokerError),
    Oidc(OidcError),
}

impl fmt::Display for ControllerRuntimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ControllerRuntimeError::LiteLlm(err) => write!(f, "controller runtime: {err}"),
            ControllerRuntimeError::Netbird(err) => write!(f, "controller runtime: {err}"),
            ControllerRuntimeError::Oidc(err) => write!(f, "controller runtime: {err}"),
        }
    }
}

impl std::error::Error for ControllerRuntimeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ControllerRuntimeError::LiteLlm(err) => Some(err),
            ControllerRuntimeError::Netbird(err) => Some(err),
            ControllerRuntimeError::Oidc(err) => Some(err),
        }
    }
}

/// Build production public and mesh routers with real external boundaries.
pub fn build_controller_http_runtime(
    config: Config,
    conn: Connection,
) -> Result<ControllerHttpRuntime, ControllerRuntimeError> {
    let litellm =
        Arc::new(LiteLlmClient::from_config(&config).map_err(ControllerRuntimeError::LiteLlm)?);
    let broker =
        Arc::new(NetbirdBroker::from_config(&config).map_err(ControllerRuntimeError::Netbird)?);
    let exchanger = Arc::new(
        AuthentikCodeExchanger::from_config(&config).map_err(ControllerRuntimeError::Oidc)?,
    );
    let verifier = Arc::new(
        AuthentikIdTokenVerifier::from_config(&config).map_err(ControllerRuntimeError::Oidc)?,
    );

    Ok(assemble_controller_http_runtime(
        config,
        conn,
        litellm,
        broker,
        exchanger,
        verifier,
    ))
}

fn assemble_controller_http_runtime(
    config: Config,
    conn: Connection,
    litellm: Arc<LiteLlmClient>,
    broker: Arc<dyn SetupKeyBroker>,
    exchanger: Arc<dyn CodeExchanger>,
    verifier: Arc<dyn IdTokenVerifier>,
) -> ControllerHttpRuntime {
    let db = Arc::new(Mutex::new(conn));
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let tokens: Arc<dyn TokenGenerator> = Arc::new(SystemTokenGenerator);
    let availability: Arc<dyn ModelAvailabilityBoundary> = Arc::new(
        LiteLlmModelAvailabilityRemover::new(Arc::clone(&litellm) as Arc<dyn LiteLlmDeleter>),
    );

    let auth_state = AppState {
        config: config.clone(),
        db: Arc::clone(&db),
        clock: Arc::clone(&clock),
        exchanger,
        verifier,
        tokens,
    };
    let tokens_state = TokensAppState {
        config: config.clone(),
        db: Arc::clone(&db),
        clock: Arc::clone(&clock),
        availability,
    };
    let agents_state = AgentsAppState {
        config: config.clone(),
        db: Arc::clone(&db),
        clock: Arc::clone(&clock),
        litellm_deleter: Arc::clone(&litellm) as Arc<dyn crate::litellm::LiteLlmDeleter>,
    };
    let providers_state = ProvidersAppState {
        config: config.clone(),
        db: Arc::clone(&db),
        clock: Arc::clone(&clock),
        litellm_deleter: Arc::clone(&litellm) as Arc<dyn crate::litellm::LiteLlmDeleter>,
    };
    let enroll_state = EnrollAppState {
        config: config.clone(),
        db: Arc::clone(&db),
        broker,
    };
    let plan_state = ProviderPlanAppState {
        config: config.clone(),
        db: Arc::clone(&db),
        clock: Arc::clone(&clock),
        litellm_deleter: Arc::clone(&litellm) as Arc<dyn LiteLlmDeleter>,
    };
    let register_state = RegisterAppState {
        config: config.clone(),
        db: Arc::clone(&db),
        clock: Arc::clone(&clock),
        litellm: Arc::clone(&litellm) as Arc<dyn crate::http::LiteLlmRegistrationBoundary>,
    };
    let heartbeat_state = HeartbeatAppState {
        config: config.clone(),
        db: Arc::clone(&db),
        clock: Arc::clone(&clock),
        litellm: Arc::clone(&litellm) as Arc<dyn crate::providers::ProviderHealthLiteLlm>,
    };
    let deregister_state = DeregisterAppState {
        config: config.clone(),
        db: Arc::clone(&db),
        clock: Arc::clone(&clock),
        litellm: Arc::clone(&litellm) as Arc<dyn crate::litellm::LiteLlmDeleter>,
    };

    let public_router = Router::new()
        .merge(auth_router(auth_state))
        .merge(tokens_router(tokens_state))
        .merge(agents_router(agents_state))
        .merge(providers_router(providers_state))
        .merge(enroll_router(enroll_state));

    let mesh_router = Router::new()
        .merge(provider_plan_router(plan_state))
        .merge(register_router(register_state))
        .merge(heartbeat_router(heartbeat_state))
        .merge(deregister_router(deregister_state));

    ControllerHttpRuntime {
        public_router,
        mesh_router,
        db,
        litellm,
    }
}

/// Bound public and mesh TCP listeners ready to serve.
pub struct BoundControllerListeners {
    pub public_addr: SocketAddr,
    pub mesh_addr: SocketAddr,
    public_listener: TcpListener,
    mesh_listener: TcpListener,
}

/// Error binding or serving controller HTTP listeners.
#[derive(Debug)]
pub enum ServeControllerError {
    BindPublic(std::io::Error),
    BindMesh(std::io::Error),
    ServePublic(std::io::Error),
    ServeMesh(std::io::Error),
}

impl fmt::Display for ServeControllerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ServeControllerError::BindPublic(err) => {
                write!(f, "failed to bind public listener: {err}")
            }
            ServeControllerError::BindMesh(err) => {
                write!(f, "failed to bind mesh listener: {err}")
            }
            ServeControllerError::ServePublic(err) => {
                write!(f, "public listener stopped with error: {err}")
            }
            ServeControllerError::ServeMesh(err) => {
                write!(f, "mesh listener stopped with error: {err}")
            }
        }
    }
}

impl std::error::Error for ServeControllerError {}

/// Bind public and mesh listeners. Fails without serving if either bind fails.
pub async fn bind_controller_listeners(
    public_bind: SocketAddr,
    mesh_bind: SocketAddr,
) -> Result<BoundControllerListeners, ServeControllerError> {
    let public_listener = TcpListener::bind(public_bind)
        .await
        .map_err(ServeControllerError::BindPublic)?;
    let public_addr = public_listener
        .local_addr()
        .map_err(ServeControllerError::BindPublic)?;

    let mesh_listener = TcpListener::bind(mesh_bind)
        .await
        .map_err(ServeControllerError::BindMesh)?;
    let mesh_addr = mesh_listener
        .local_addr()
        .map_err(ServeControllerError::BindMesh)?;

    Ok(BoundControllerListeners {
        public_addr,
        mesh_addr,
        public_listener,
        mesh_listener,
    })
}

/// Bind ephemeral loopback listeners for tests (`127.0.0.1:0` for each).
pub async fn bind_ephemeral_loopback_listeners(
) -> Result<BoundControllerListeners, ServeControllerError> {
    bind_controller_listeners(
        "127.0.0.1:0".parse().expect("loopback"),
        "127.0.0.1:0".parse().expect("loopback"),
    )
    .await
}

/// Serve both routers on pre-bound listeners until `shutdown` completes.
pub async fn serve_bound_controller_listeners(
    bound: BoundControllerListeners,
    public_router: Router,
    mesh_router: Router,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<(), ServeControllerError> {
    let notify = Arc::new(Notify::new());
    let shutdown_notify = Arc::clone(&notify);

    tokio::spawn(async move {
        shutdown.await;
        shutdown_notify.notify_waiters();
    });

    let public_shutdown = {
        let notify = Arc::clone(&notify);
        async move {
            notify.notified().await;
        }
    };
    let mesh_shutdown = {
        let notify = Arc::clone(&notify);
        async move {
            notify.notified().await;
        }
    };

    let public_task = tokio::spawn(async move {
        axum::serve(bound.public_listener, public_router)
            .with_graceful_shutdown(public_shutdown)
            .await
            .map_err(ServeControllerError::ServePublic)
    });
    let mesh_task = tokio::spawn(async move {
        axum::serve(bound.mesh_listener, mesh_router)
            .with_graceful_shutdown(mesh_shutdown)
            .await
            .map_err(ServeControllerError::ServeMesh)
    });

    let (public_result, mesh_result) = tokio::join!(public_task, mesh_task);
    public_result.expect("public serve task panicked")?;
    mesh_result.expect("mesh serve task panicked")?;
    Ok(())
}

/// Bind configured addresses and serve both routers until `shutdown` completes.
pub async fn serve_controller_http(
    runtime: ControllerHttpRuntime,
    public_bind: SocketAddr,
    mesh_bind: SocketAddr,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<(), ServeControllerError> {
    let bound = bind_controller_listeners(public_bind, mesh_bind).await?;
    serve_bound_controller_listeners(
        bound,
        runtime.public_router,
        runtime.mesh_router,
        shutdown,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{IdTokenClaims, TokenResponse};
    use crate::netbird::CreatedSetupKey;
    use crate::testutil::{test_config, TestDb};
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use reqwest::StatusCode as HttpStatusCode;
    use serde_json::json;
    use tokio::net::TcpListener;
    use tokio::sync::oneshot;
    use tower::ServiceExt;
    use url::Url;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const ISSUER_SUFFIX: &str = "application/o/controller";

    struct StubExchanger;

    impl CodeExchanger for StubExchanger {
        fn exchange_code(&self, _code: &str) -> Result<TokenResponse, OidcError> {
            Err(OidcError::ExchangeFailed("stub".into()))
        }
    }

    struct StubVerifier;

    impl IdTokenVerifier for StubVerifier {
        fn verify_id_token(
            &self,
            _id_token: &str,
            _expected_nonce: &str,
        ) -> Result<IdTokenClaims, OidcError> {
            Err(OidcError::VerifyFailed("stub".into()))
        }
    }

    struct StubBroker;

    impl SetupKeyBroker for StubBroker {
        fn create_setup_key(
            &self,
            _agent_name: &str,
        ) -> Result<CreatedSetupKey, NetbirdBrokerError> {
            Err(NetbirdBrokerError::InvalidResponse)
        }
    }

    fn build_runtime_for_test(db: &TestDb) -> ControllerHttpRuntime {
        let config = test_config(db.canonical_path());
        let litellm =
            Arc::new(LiteLlmClient::from_config(&config).expect("litellm client"));
        assemble_controller_http_runtime(
            config,
            db.open_second_handle(),
            litellm,
            Arc::new(StubBroker),
            Arc::new(StubExchanger),
            Arc::new(StubVerifier),
        )
    }

    fn issuer_url(mock_server: &MockServer) -> String {
        format!("{}/{}/", mock_server.uri(), ISSUER_SUFFIX)
    }

    async fn mount_oidc_discovery(mock_server: &MockServer, issuer: &str) {
        let issuer_trimmed = issuer.trim_end_matches('/');
        let discovery_path = format!(
            "{}/.well-known/openid-configuration",
            Url::parse(issuer_trimmed)
                .expect("issuer url")
                .path()
                .trim_end_matches('/')
        );
        let jwks_uri = format!("{issuer_trimmed}/jwks/");

        Mock::given(method("GET"))
            .and(path(discovery_path))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "issuer": issuer_trimmed,
                "authorization_endpoint": format!("{issuer_trimmed}/authorize/"),
                "token_endpoint": format!("{issuer_trimmed}/token/"),
                "jwks_uri": jwks_uri,
                "response_types_supported": ["code"],
                "subject_types_supported": ["public"],
                "id_token_signing_alg_values_supported": ["RS256"],
            })))
            .mount(mock_server)
            .await;

        Mock::given(method("GET"))
            .and(path(format!(
                "{}/",
                Url::parse(&jwks_uri)
                    .expect("jwks url")
                    .path()
                    .trim_end_matches('/')
            )))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "keys": [],
            })))
            .mount(mock_server)
            .await;
    }

    async fn post_route(router: Router, uri: &str) -> StatusCode {
        router
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(uri)
                    .header("content-type", "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .expect("request")
            .status()
    }

    #[test]
    fn production_runtime_builds_with_litellm_model_availability_remover() {
        let rt = tokio::runtime::Runtime::new().expect("runtime");
        let mock_server = rt.block_on(MockServer::start());
        let issuer = issuer_url(&mock_server);
        rt.block_on(mount_oidc_discovery(&mock_server, &issuer));

        let db = TestDb::new();
        let mut config = test_config(db.canonical_path());
        config.oidc_issuer_url = issuer;

        build_controller_http_runtime(config, db.open_second_handle())
            .expect("production runtime should build with LiteLlmModelAvailabilityRemover");
    }

    #[tokio::test]
    async fn runtime_routes_auth_start_on_public_not_mesh() {
        let db = TestDb::new();
        let runtime = build_runtime_for_test(&db);

        let public_status = runtime
            .public_router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/auth/start")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"login_hint":"alice"}"#))
                    .unwrap(),
            )
            .await
            .expect("public auth/start")
            .status();
        assert_ne!(public_status, StatusCode::NOT_FOUND);

        let mesh_status = post_route(runtime.mesh_router, "/auth/start").await;
        assert_eq!(mesh_status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn runtime_routes_provider_plan_on_mesh_not_public() {
        let db = TestDb::new();
        let runtime = build_runtime_for_test(&db);

        let mesh_status = post_route(runtime.mesh_router, "/provider-plan").await;
        assert_ne!(mesh_status, StatusCode::NOT_FOUND);

        let public_status = post_route(runtime.public_router, "/provider-plan").await;
        assert_eq!(public_status, StatusCode::NOT_FOUND);
    }

    async fn post_http_status(base_url: &str, route: &str) -> HttpStatusCode {
        reqwest::Client::new()
            .post(format!("{base_url}{route}"))
            .header("content-type", "application/json")
            .body("{}")
            .send()
            .await
            .expect("http request")
            .status()
    }

    /// Regression: bound public and mesh listeners must serve the production router split
    /// (`/auth/start` on public, `/provider-plan` on mesh).
    #[tokio::test]
    async fn serve_ephemeral_listeners_respond_on_correct_routes() {
        let db = TestDb::new();
        let runtime = build_runtime_for_test(&db);
        let bound = bind_ephemeral_loopback_listeners()
            .await
            .expect("bind ephemeral listeners");
        let public_base = format!("http://{}", bound.public_addr);
        let mesh_base = format!("http://{}", bound.mesh_addr);

        let (shutdown_tx, shutdown_rx) = oneshot::channel();
        let serve_task = tokio::spawn(async move {
            serve_bound_controller_listeners(
                bound,
                runtime.public_router,
                runtime.mesh_router,
                async {
                    let _ = shutdown_rx.await;
                },
            )
            .await
        });

        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        assert_ne!(
            post_http_status(&public_base, "/auth/start").await,
            HttpStatusCode::NOT_FOUND
        );
        assert_ne!(
            post_http_status(&mesh_base, "/provider-plan").await,
            HttpStatusCode::NOT_FOUND
        );
        assert_eq!(
            post_http_status(&public_base, "/provider-plan").await,
            HttpStatusCode::NOT_FOUND
        );
        assert_eq!(
            post_http_status(&mesh_base, "/auth/start").await,
            HttpStatusCode::NOT_FOUND
        );

        shutdown_tx.send(()).expect("shutdown");
        serve_task.await.expect("serve task").expect("serve");
    }

    #[tokio::test]
    async fn bind_failure_on_mesh_does_not_leave_partial_serve() {
        let blocker = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("blocker bind");
        let blocked_addr = blocker.local_addr().expect("blocked addr");

        let err = bind_controller_listeners(
            "127.0.0.1:0".parse().expect("loopback"),
            blocked_addr,
        )
        .await;

        assert!(matches!(err, Err(ServeControllerError::BindMesh(_))));
    }
}
