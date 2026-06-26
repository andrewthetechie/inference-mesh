//! Agent deregistration HTTP handler (`POST /deregister`).

use std::sync::{Arc, Mutex};

use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use common::{validate_slug, DeregisterAgentRequest};
use rusqlite::Connection;

use crate::agents::AgentService;
use crate::auth::Clock;
use crate::config::Config;
use crate::litellm::LiteLlmDeleter;
use crate::providers::ProviderRegistrationService;
use crate::tokens::{TokenService, TokenVerifyError};

use super::authn;

/// Shared handler dependencies for agent deregistration routes.
#[derive(Clone)]
pub struct DeregisterAppState {
    pub config: Config,
    pub db: Arc<Mutex<Connection>>,
    pub clock: Arc<dyn Clock>,
    pub litellm: Arc<dyn LiteLlmDeleter>,
}

/// Mount agent deregistration routes on the mesh-bound Controller interface.
pub fn deregister_router(state: DeregisterAppState) -> Router {
    Router::new()
        .route("/deregister", post(deregister))
        .with_state(state)
}

const INVALID_AGENT_NAME_MESSAGE: &str =
    "Agent name must be a lowercase slug using letters, numbers, and single hyphens.";
const INVALID_AGENT_TOKEN_CODE: &str = "invalid_agent_token";
const INVALID_AGENT_TOKEN_MESSAGE: &str = "Agent token is missing, invalid, or revoked.";
const AGENT_NAME_MISMATCH_MESSAGE: &str =
    "Agent token is not valid for the requested agent name.";

#[derive(Debug)]
struct DeregisterApiError {
    status: StatusCode,
    code: &'static str,
    message: String,
}

impl DeregisterApiError {
    fn invalid_agent_name() -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            code: "invalid_agent_name",
            message: INVALID_AGENT_NAME_MESSAGE.to_owned(),
        }
    }

    fn invalid_agent_token() -> Self {
        Self {
            status: StatusCode::UNAUTHORIZED,
            code: INVALID_AGENT_TOKEN_CODE,
            message: INVALID_AGENT_TOKEN_MESSAGE.to_owned(),
        }
    }

    fn agent_name_mismatch() -> Self {
        Self {
            status: StatusCode::FORBIDDEN,
            code: "agent_name_mismatch",
            message: AGENT_NAME_MISMATCH_MESSAGE.to_owned(),
        }
    }

    fn litellm_delete_failed() -> Self {
        Self {
            status: StatusCode::BAD_GATEWAY,
            code: "litellm_delete_failed",
            message: "failed to delete one or more LiteLLM models".to_owned(),
        }
    }

    fn internal(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            code: "internal_error",
            message: message.into(),
        }
    }
}

impl IntoResponse for DeregisterApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(serde_json::json!({
                "error": {
                    "code": self.code,
                    "message": self.message,
                }
            })),
        )
            .into_response()
    }
}

fn map_verify_error(err: TokenVerifyError) -> DeregisterApiError {
    match err {
        TokenVerifyError::InvalidFormat
        | TokenVerifyError::NotFound
        | TokenVerifyError::Revoked => DeregisterApiError::invalid_agent_token(),
        TokenVerifyError::Sqlite(err) => DeregisterApiError::internal(err.to_string()),
    }
}

async fn deregister(
    State(state): State<DeregisterAppState>,
    headers: HeaderMap,
    Json(body): Json<DeregisterAgentRequest>,
) -> Result<StatusCode, DeregisterApiError> {
    if validate_slug("agent_name", &body.agent_name).is_err() {
        return Err(DeregisterApiError::invalid_agent_name());
    }

    let bearer = authn::extract_bearer_token(&headers)
        .map_err(|_| DeregisterApiError::invalid_agent_token())?;
    let conn = state.db.lock().expect("db lock");

    let verified = TokenService::new(&conn, &state.config.agent_token_pepper)
        .verify_token(&bearer)
        .map_err(map_verify_error)?;

    if verified.agent_name != body.agent_name {
        return Err(DeregisterApiError::agent_name_mismatch());
    }

    let now = state
        .clock
        .now(&conn)
        .map_err(|err| DeregisterApiError::internal(err.to_string()))?;

    let agents = AgentService::new(&conn);
    let registration = ProviderRegistrationService::new(&conn);

    agents
        .deregister_agent(
            verified.agent_id,
            state.litellm.as_ref(),
            &registration,
            &now,
        )
        .map_err(|err| match err {
            crate::agents::AgentServiceError::LiteLlmDeleteFailed(_) => {
                DeregisterApiError::litellm_delete_failed()
            }
            other => DeregisterApiError::internal(other.to_string()),
        })?;

    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::litellm::{LiteLlmClientError, LiteLlmDeleteTarget};
    use crate::providers::{ProviderRepo, PortAllocator};
    use crate::testutil::{test_config, TestDb};
    use crate::tokens::TokenService;
    use crate::FixedClock;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use common::ProviderDesiredConfig;
    use http_body_util::BodyExt;
    use rusqlite::params;
    use serde_json::Value;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tower::ServiceExt;

    const T0: &str = "2026-06-24T12:00:00.000000Z";

    struct MockLiteLlm {
        fail: bool,
        calls: Arc<AtomicUsize>,
        deleted: Arc<Mutex<Vec<LiteLlmDeleteTarget>>>,
    }

    impl MockLiteLlm {
        fn success() -> (Self, Arc<AtomicUsize>, Arc<Mutex<Vec<LiteLlmDeleteTarget>>>) {
            let calls = Arc::new(AtomicUsize::new(0));
            let deleted = Arc::new(Mutex::new(Vec::new()));
            (
                Self {
                    fail: false,
                    calls: Arc::clone(&calls),
                    deleted: Arc::clone(&deleted),
                },
                calls,
                deleted,
            )
        }

        fn failure() -> Self {
            Self {
                fail: true,
                calls: Arc::new(AtomicUsize::new(0)),
                deleted: Arc::new(Mutex::new(Vec::new())),
            }
        }
    }

    impl LiteLlmDeleter for MockLiteLlm {
        fn delete_model(&self, target: LiteLlmDeleteTarget) -> Result<(), LiteLlmClientError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.fail {
                return Err(LiteLlmClientError::Unavailable);
            }
            self.deleted.lock().expect("lock").push(target);
            Ok(())
        }
    }

    fn test_app(db: &TestDb, litellm: Arc<dyn LiteLlmDeleter>) -> Router {
        let config = test_config(db.canonical_path());
        deregister_router(DeregisterAppState {
            config,
            db: Arc::new(Mutex::new(db.open_second_handle())),
            clock: Arc::new(FixedClock::new(T0)),
            litellm,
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

    fn auth_header(token: &str) -> String {
        format!("Bearer {token}")
    }

    fn seed_token(db: &TestDb, oidc_subject: &str, agent_name: &str) -> String {
        TokenService::new(db.connection(), "test-pepper")
            .create_token(oidc_subject, agent_name)
            .expect("create token")
            .plaintext_token
    }

    fn desired_config(name: &str, models: Vec<&str>, mesh_port: u16) -> ProviderDesiredConfig {
        ProviderDesiredConfig::try_new(
            name.to_string(),
            "http://10.0.0.2:11434".to_string(),
            "openai".to_string(),
            models.into_iter().map(str::to_string).collect(),
            Some("http://10.0.0.2:11434/health".to_string()),
            Some("sk-secret".to_string()),
            Some(mesh_port),
        )
        .expect("valid provider config")
    }

    fn seed_provider_plan(db: &TestDb, agent_name: &str, providers: Vec<ProviderDesiredConfig>) {
        ProviderRepo::new(db.connection())
            .upsert_desired_providers(agent_name, &providers, T0)
            .expect("provider plan");

        let config = test_config(db.canonical_path());
        PortAllocator::new(&config, db.connection())
            .plan_ports(agent_name, T0)
            .expect("allocate ports");
    }

    fn activate_provider_with_litellm(
        db: &TestDb,
        agent_id: i64,
        name: &str,
        published_model_name: &str,
        litellm_model_id: &str,
    ) {
        let provider_id: i64 = db
            .connection()
            .query_row(
                "SELECT id FROM providers WHERE agent_id = ?1 AND name = ?2",
                params![agent_id, name],
                |row| row.get(0),
            )
            .expect("provider");

        db.connection()
            .execute(
                "UPDATE providers SET
                    runtime_status = 'active',
                    health_status = 'healthy',
                    mesh_ip = '100.64.0.5',
                    updated_at = ?1
                 WHERE id = ?2",
                params![T0, provider_id],
            )
            .expect("activate provider");

        let provider_model_id: i64 = db
            .connection()
            .query_row(
                "SELECT id FROM provider_models WHERE provider_id = ?1 AND model = 'llama3'",
                [provider_id],
                |row| row.get(0),
            )
            .unwrap_or_else(|_| {
                db.connection()
                    .execute(
                        "INSERT INTO provider_models (provider_id, model) VALUES (?1, 'llama3')",
                        [provider_id],
                    )
                    .expect("provider model");
                db.connection().last_insert_rowid()
            });

        db.connection()
            .execute(
                "INSERT INTO litellm_models (provider_model_id, published_model_name, litellm_model_id, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?4)",
                params![provider_model_id, published_model_name, litellm_model_id, T0],
            )
            .expect("litellm model");
    }

    fn seed_active_provider_with_litellm(
        db: &TestDb,
        agent_id: i64,
        name: &str,
        assigned_mesh_port: i64,
        published_model_name: &str,
        litellm_model_id: &str,
    ) {
        db.connection()
            .execute(
                "INSERT INTO providers (
                    agent_id, name, base_url, litellm_adapter, assigned_mesh_port,
                    desired_active, runtime_status, health_status, mesh_ip, created_at, updated_at
                ) VALUES (?1, ?2, ?3, 'openai', ?4, 1, 'active', 'healthy', '100.64.0.5', ?5, ?5)",
                params![agent_id, name, "http://10.0.0.2:11434", assigned_mesh_port, T0],
            )
            .expect("provider");
        let provider_id = db.connection().last_insert_rowid();
        db.connection()
            .execute(
                "INSERT INTO provider_models (provider_id, model) VALUES (?1, 'llama3')",
                [provider_id],
            )
            .expect("provider model");
        let provider_model_id = db.connection().last_insert_rowid();
        db.connection()
            .execute(
                "INSERT INTO litellm_models (provider_model_id, published_model_name, litellm_model_id, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?4)",
                params![provider_model_id, published_model_name, litellm_model_id, T0],
            )
            .expect("litellm model");
    }

    fn runtime_status(db: &TestDb, agent_id: i64, name: &str) -> String {
        db.connection()
            .query_row(
                "SELECT runtime_status FROM providers WHERE agent_id = ?1 AND name = ?2",
                params![agent_id, name],
                |row| row.get(0),
            )
            .expect("runtime status")
    }

    fn assigned_mesh_port(db: &TestDb, agent_id: i64, name: &str) -> i64 {
        db.connection()
            .query_row(
                "SELECT assigned_mesh_port FROM providers WHERE agent_id = ?1 AND name = ?2",
                params![agent_id, name],
                |row| row.get(0),
            )
            .expect("mesh port")
    }

    fn litellm_model_count(db: &TestDb) -> i64 {
        db.connection()
            .query_row("SELECT COUNT(*) FROM litellm_models", [], |row| row.get(0))
            .expect("count")
    }

    fn provider_count(db: &TestDb) -> i64 {
        db.connection()
            .query_row("SELECT COUNT(*) FROM providers", [], |row| row.get(0))
            .expect("count")
    }

    fn agent_count(db: &TestDb) -> i64 {
        db.connection()
            .query_row("SELECT COUNT(*) FROM agents", [], |row| row.get(0))
            .expect("count")
    }

    fn token_count(db: &TestDb) -> i64 {
        db.connection()
            .query_row("SELECT COUNT(*) FROM agent_tokens", [], |row| row.get(0))
            .expect("count")
    }

    fn deregister_request(agent_name: &str) -> String {
        serde_json::json!({ "agent_name": agent_name }).to_string()
    }

    #[tokio::test]
    async fn deregister_success_returns_204_and_clears_litellm_models() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        seed_provider_plan(
            &db,
            "alice-workstation",
            vec![desired_config("ollama", vec!["llama3"], 21_000)],
        );
        activate_provider_with_litellm(
            &db,
            agent_id,
            "ollama",
            "alice-workstation/ollama/llama3",
            "model-abc123",
        );
        let token = seed_token(&db, "sub-alice", "alice-workstation");
        let (litellm, calls, deleted) = MockLiteLlm::success();
        let app = test_app(&db, Arc::new(litellm));

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/deregister")
                    .header("content-type", "application/json")
                    .header("authorization", auth_header(&token))
                    .body(Body::from(deregister_request("alice-workstation")))
                    .unwrap(),
            )
            .await
            .expect("deregister");

        assert_eq!(resp.status(), StatusCode::NO_CONTENT);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            deleted.lock().expect("lock")[0],
            LiteLlmDeleteTarget::LiteLlmModelId("model-abc123".to_owned())
        );
        assert_eq!(runtime_status(&db, agent_id, "ollama"), "inactive");
        assert_eq!(litellm_model_count(&db), 0);
        assert_eq!(provider_count(&db), 1);
        assert_eq!(assigned_mesh_port(&db, agent_id, "ollama"), 21_000);
        assert_eq!(agent_count(&db), 1);
        assert_eq!(token_count(&db), 1);
    }

    #[tokio::test]
    async fn repeated_deregister_returns_204() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        seed_provider_plan(
            &db,
            "alice-workstation",
            vec![desired_config("ollama", vec!["llama3"], 21_000)],
        );
        activate_provider_with_litellm(
            &db,
            agent_id,
            "ollama",
            "alice-workstation/ollama/llama3",
            "model-abc123",
        );
        let token = seed_token(&db, "sub-alice", "alice-workstation");
        let (litellm, calls, _) = MockLiteLlm::success();
        let app = test_app(&db, Arc::new(litellm));

        for _ in 0..2 {
            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/deregister")
                        .header("content-type", "application/json")
                        .header("authorization", auth_header(&token))
                        .body(Body::from(deregister_request("alice-workstation")))
                        .unwrap(),
                )
                .await
                .expect("deregister");
            assert_eq!(resp.status(), StatusCode::NO_CONTENT);
        }

        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(litellm_model_count(&db), 0);
        assert_eq!(runtime_status(&db, agent_id, "ollama"), "inactive");
    }

    #[tokio::test]
    async fn deregister_litellm_failure_returns_502_without_local_cleanup() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        seed_active_provider_with_litellm(
            &db,
            agent_id,
            "ollama",
            21_000,
            "alice-workstation/ollama/llama3",
            "model-abc123",
        );
        let token = seed_token(&db, "sub-alice", "alice-workstation");
        let app = test_app(&db, Arc::new(MockLiteLlm::failure()));

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/deregister")
                    .header("content-type", "application/json")
                    .header("authorization", auth_header(&token))
                    .body(Body::from(deregister_request("alice-workstation")))
                    .unwrap(),
            )
            .await
            .expect("deregister");

        assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
        assert_eq!(
            json_body(resp).await["error"]["code"],
            "litellm_delete_failed"
        );
        assert_eq!(runtime_status(&db, agent_id, "ollama"), "active");
        assert_eq!(litellm_model_count(&db), 1);
    }

    #[tokio::test]
    async fn deregister_invalid_agent_name_returns_400() {
        let db = TestDb::new();
        db.seed_operator("sub-alice", "Alice");
        let token = seed_token(&db, "sub-alice", "alice-workstation");
        let (litellm, _, _) = MockLiteLlm::success();
        let app = test_app(&db, Arc::new(litellm));

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/deregister")
                    .header("content-type", "application/json")
                    .header("authorization", auth_header(&token))
                    .body(Body::from(deregister_request("Bad_Name")))
                    .unwrap(),
            )
            .await
            .expect("deregister");

        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(json_body(resp).await["error"]["code"], "invalid_agent_name");
    }

    #[tokio::test]
    async fn deregister_missing_bearer_returns_401() {
        let db = TestDb::new();
        let (litellm, _, _) = MockLiteLlm::success();
        let app = test_app(&db, Arc::new(litellm));

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/deregister")
                    .header("content-type", "application/json")
                    .body(Body::from(deregister_request("alice-workstation")))
                    .unwrap(),
            )
            .await
            .expect("deregister");

        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            json_body(resp).await["error"]["code"],
            INVALID_AGENT_TOKEN_CODE
        );
    }

    #[tokio::test]
    async fn deregister_agent_name_mismatch_returns_403() {
        let db = TestDb::new();
        db.seed_operator("sub-alice", "Alice");
        let token = seed_token(&db, "sub-alice", "alice-workstation");
        let (litellm, calls, _) = MockLiteLlm::success();
        let app = test_app(&db, Arc::new(litellm));

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/deregister")
                    .header("content-type", "application/json")
                    .header("authorization", auth_header(&token))
                    .body(Body::from(deregister_request("other-workstation")))
                    .unwrap(),
            )
            .await
            .expect("deregister");

        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            json_body(resp).await["error"]["code"],
            "agent_name_mismatch"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn deregister_unavailable_provider_preserves_status_and_clears_litellm() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        db.connection()
            .execute(
                "INSERT INTO providers (
                    agent_id, name, base_url, litellm_adapter, assigned_mesh_port,
                    desired_active, runtime_status, health_status, created_at, updated_at
                ) VALUES (?1, 'ollama', ?2, 'openai', 21_000, 1, 'unavailable', 'unhealthy', ?3, ?3)",
                params![agent_id, "http://10.0.0.2:11434", T0],
            )
            .expect("provider");
        let provider_id = db.connection().last_insert_rowid();
        db.connection()
            .execute(
                "INSERT INTO provider_models (provider_id, model) VALUES (?1, 'llama3')",
                [provider_id],
            )
            .expect("provider model");
        let provider_model_id = db.connection().last_insert_rowid();
        db.connection()
            .execute(
                "INSERT INTO litellm_models (provider_model_id, published_model_name, litellm_model_id, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?4)",
                params![
                    provider_model_id,
                    "alice-workstation/ollama/llama3",
                    "model-abc123",
                    T0
                ],
            )
            .expect("litellm model");
        let token = seed_token(&db, "sub-alice", "alice-workstation");
        let (litellm, calls, _) = MockLiteLlm::success();
        let app = test_app(&db, Arc::new(litellm));

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/deregister")
                    .header("content-type", "application/json")
                    .header("authorization", auth_header(&token))
                    .body(Body::from(deregister_request("alice-workstation")))
                    .unwrap(),
            )
            .await
            .expect("deregister");

        assert_eq!(resp.status(), StatusCode::NO_CONTENT);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(runtime_status(&db, agent_id, "ollama"), "unavailable");
        assert_eq!(litellm_model_count(&db), 0);
        assert_eq!(assigned_mesh_port(&db, agent_id, "ollama"), 21_000);
    }
}
