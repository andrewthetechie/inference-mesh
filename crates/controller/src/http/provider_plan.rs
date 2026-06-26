//! Provider plan HTTP handler (`POST /provider-plan`).

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use common::{
    validate_model_name, validate_slug, validate_unique_models, NamingError,
    ProviderDesiredConfig, ProviderPlanAssignment, ProviderPlanRejection, ProviderPlanRequest,
    ProviderPlanResponse,
};
use rusqlite::Connection;
use url::Url;

use crate::auth::Clock;
use crate::config::Config;
use crate::litellm::{remove_litellm_models_for_provider, LiteLlmDeleter, ModelRemovalError};
use crate::providers::{PortAllocator, ProviderRepo, ProviderRepoError};
use crate::tokens::{TokenService, TokenVerifyError};

use super::authn;

/// Shared handler dependencies for provider plan routes.
#[derive(Clone)]
pub struct ProviderPlanAppState {
    pub config: Config,
    pub db: Arc<Mutex<Connection>>,
    pub clock: Arc<dyn Clock>,
    pub litellm_deleter: Arc<dyn LiteLlmDeleter>,
}

/// Mount provider plan routes on the mesh-bound Controller interface.
pub fn provider_plan_router(state: ProviderPlanAppState) -> Router {
    Router::new()
        .route("/provider-plan", post(provider_plan))
        .with_state(state)
}

const INVALID_AGENT_NAME_MESSAGE: &str =
    "Agent name must be a lowercase slug using letters, numbers, and single hyphens.";
const INVALID_AGENT_TOKEN_CODE: &str = "invalid_agent_token";
const INVALID_AGENT_TOKEN_MESSAGE: &str = "Agent token is missing, invalid, or revoked.";
const DUPLICATE_PROVIDER_NAMES_MESSAGE: &str =
    "Provider names must be unique within one request.";
const AGENT_NAME_MISMATCH_MESSAGE: &str =
    "Agent token is not valid for the requested agent name.";

#[derive(Debug)]
struct ProviderPlanApiError {
    status: StatusCode,
    code: &'static str,
    message: String,
}

impl ProviderPlanApiError {
    fn invalid_agent_name() -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            code: "invalid_agent_name",
            message: INVALID_AGENT_NAME_MESSAGE.to_owned(),
        }
    }

    fn duplicate_provider_names() -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            code: "duplicate_provider_names",
            message: DUPLICATE_PROVIDER_NAMES_MESSAGE.to_owned(),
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

    fn internal(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            code: "internal_error",
            message: message.into(),
        }
    }
}

impl IntoResponse for ProviderPlanApiError {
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

fn map_verify_error(err: TokenVerifyError) -> ProviderPlanApiError {
    match err {
        TokenVerifyError::InvalidFormat
        | TokenVerifyError::NotFound
        | TokenVerifyError::Revoked => ProviderPlanApiError::invalid_agent_token(),
        TokenVerifyError::Sqlite(err) => ProviderPlanApiError::internal(err.to_string()),
    }
}

fn has_duplicate_provider_names(providers: &[ProviderDesiredConfig]) -> bool {
    let mut seen = HashSet::with_capacity(providers.len());
    providers
        .iter()
        .any(|provider| !seen.insert(provider.provider_name.as_str()))
}

fn validate_full_url(field: &str, value: &str) -> Result<(), NamingError> {
    let url = Url::parse(value).map_err(|_| NamingError {
        field: field.to_owned(),
        message: "must be a full URL with scheme and host".to_owned(),
    })?;
    if url.scheme().is_empty() || url.host().is_none() {
        return Err(NamingError {
            field: field.to_owned(),
            message: "must be a full URL with scheme and host".to_owned(),
        });
    }
    Ok(())
}

fn validate_provider_config(
    provider: &ProviderDesiredConfig,
) -> Result<ProviderDesiredConfig, ProviderPlanRejection> {
    validate_slug("provider_name", &provider.provider_name).map_err(|err| ProviderPlanRejection {
        provider_name: provider.provider_name.clone(),
        error: err.to_string(),
    })?;

    validate_full_url("base_url", &provider.base_url).map_err(|err| ProviderPlanRejection {
        provider_name: provider.provider_name.clone(),
        error: err.to_string(),
    })?;

    if let Some(health_url) = &provider.health_url {
        validate_full_url("health_url", health_url).map_err(|err| ProviderPlanRejection {
            provider_name: provider.provider_name.clone(),
            error: err.to_string(),
        })?;
    }

    for model in &provider.models {
        validate_model_name(model).map_err(|err| ProviderPlanRejection {
            provider_name: provider.provider_name.clone(),
            error: err.to_string(),
        })?;
    }

    validate_unique_models(&provider.models).map_err(|err| ProviderPlanRejection {
        provider_name: provider.provider_name.clone(),
        error: err.to_string(),
    })?;

    ProviderDesiredConfig::try_new(
        provider.provider_name.clone(),
        provider.base_url.clone(),
        provider.litellm_adapter.clone(),
        provider.models.clone(),
        provider.health_url.clone(),
        provider.api_key.clone(),
        provider.mesh_port,
    )
    .map_err(|err| ProviderPlanRejection {
        provider_name: provider.provider_name.clone(),
        error: err.to_string(),
    })
}

async fn provider_plan(
    State(state): State<ProviderPlanAppState>,
    headers: HeaderMap,
    Json(body): Json<ProviderPlanRequest>,
) -> Result<Json<ProviderPlanResponse>, ProviderPlanApiError> {
    if validate_slug("agent_name", &body.agent_name).is_err() {
        return Err(ProviderPlanApiError::invalid_agent_name());
    }

    let bearer = authn::extract_bearer_token(&headers)
        .map_err(|_| ProviderPlanApiError::invalid_agent_token())?;
    let conn = state.db.lock().expect("db lock");

    let verified = TokenService::new(&conn, &state.config.agent_token_pepper)
        .verify_token(&bearer)
        .map_err(map_verify_error)?;

    if verified.agent_name != body.agent_name {
        return Err(ProviderPlanApiError::agent_name_mismatch());
    }

    if has_duplicate_provider_names(&body.providers) {
        return Err(ProviderPlanApiError::duplicate_provider_names());
    }

    let mut valid_providers = Vec::new();
    let mut rejections = Vec::new();

    for provider in &body.providers {
        match validate_provider_config(provider) {
            Ok(valid) => valid_providers.push(valid),
            Err(rejection) => rejections.push(rejection),
        }
    }

    let now = state
        .clock
        .now(&conn)
        .map_err(|err| ProviderPlanApiError::internal(err.to_string()))?;

    let upsert_outcome = ProviderRepo::new(&conn)
        .upsert_desired_providers(&body.agent_name, &valid_providers, &now)
        .map_err(map_repo_error)?;

    for provider_id in upsert_outcome.omitted_provider_ids {
        remove_litellm_models_for_provider(&conn, provider_id, state.litellm_deleter.as_ref())
            .map_err(map_model_removal_error)?;
    }

    let port_plan = PortAllocator::new(&state.config, &conn)
        .plan_ports(&body.agent_name, &now)
        .map_err(|err| ProviderPlanApiError::internal(err.to_string()))?;

    let assignments = port_plan
        .assignments
        .into_iter()
        .map(|allocation| ProviderPlanAssignment {
            provider_name: allocation.provider_name,
            mesh_port: allocation.mesh_port,
        })
        .collect();

    rejections.extend(
        port_plan
            .rejections
            .into_iter()
            .map(|rejection| ProviderPlanRejection {
                provider_name: rejection.provider_name,
                error: rejection.error,
            }),
    );

    Ok(Json(ProviderPlanResponse {
        assignments,
        rejections,
        heartbeat_interval_secs: state.config.heartbeat_interval_secs,
    }))
}

fn map_repo_error(err: ProviderRepoError) -> ProviderPlanApiError {
    match err {
        ProviderRepoError::AgentNameNotFound => {
            ProviderPlanApiError::internal("agent name not found")
        }
        ProviderRepoError::ProviderNotFound => {
            ProviderPlanApiError::internal("provider not found")
        }
        ProviderRepoError::DuplicateModels { .. } => {
            ProviderPlanApiError::internal(err.to_string())
        }
        ProviderRepoError::Sqlite(err) => ProviderPlanApiError::internal(err.to_string()),
    }
}

fn map_model_removal_error(err: ModelRemovalError) -> ProviderPlanApiError {
    match err {
        ModelRemovalError::Sqlite(sqlite_err) => {
            ProviderPlanApiError::internal(sqlite_err.to_string())
        }
        ModelRemovalError::LiteLlm(_) => ProviderPlanApiError::internal(
            "LiteLLM model deletion failed while applying provider plan".to_owned(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::litellm::{LiteLlmClientError, LiteLlmDeleteTarget, LiteLlmDeleter};
    use crate::providers::ProviderRepo;
    use crate::testutil::{test_config, TestDb};
    use crate::tokens::TokenService;
    use crate::FixedClock;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use rusqlite::params;
    use serde_json::Value;
    use tower::ServiceExt;

    const T0: &str = "2026-06-24T12:00:00.000000Z";

    struct NoopDeleter;

    impl LiteLlmDeleter for NoopDeleter {
        fn delete_model(&self, _target: LiteLlmDeleteTarget) -> Result<(), LiteLlmClientError> {
            Ok(())
        }
    }

    struct RecordingDeleter {
        deleted: std::sync::Arc<std::sync::Mutex<Vec<LiteLlmDeleteTarget>>>,
    }

    impl RecordingDeleter {
        fn new() -> (Self, std::sync::Arc<std::sync::Mutex<Vec<LiteLlmDeleteTarget>>>) {
            let deleted = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            (
                Self {
                    deleted: std::sync::Arc::clone(&deleted),
                },
                deleted,
            )
        }
    }

    impl LiteLlmDeleter for RecordingDeleter {
        fn delete_model(&self, target: LiteLlmDeleteTarget) -> Result<(), LiteLlmClientError> {
            self.deleted.lock().expect("lock").push(target);
            Ok(())
        }
    }

    fn test_app(db: &TestDb) -> Router {
        test_app_with_deleter(db, Arc::new(NoopDeleter))
    }

    fn test_app_with_deleter(db: &TestDb, deleter: Arc<dyn LiteLlmDeleter>) -> Router {
        let config = test_config(db.canonical_path());
        provider_plan_router(ProviderPlanAppState {
            config,
            db: Arc::new(Mutex::new(db.open_second_handle())),
            clock: Arc::new(FixedClock::new(T0)),
            litellm_deleter: deleter,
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

    fn provider_json(
        name: &str,
        base_url: &str,
        models: &[&str],
        mesh_port: Option<u16>,
    ) -> Value {
        let mut provider = serde_json::json!({
            "provider_name": name,
            "base_url": base_url,
            "litellm_adapter": "openai",
            "models": models,
        });
        if let Some(port) = mesh_port {
            provider["mesh_port"] = serde_json::json!(port);
        }
        provider
    }

    fn plan_request(agent_name: &str, providers: Vec<Value>) -> String {
        serde_json::json!({
            "agent_name": agent_name,
            "providers": providers,
        })
        .to_string()
    }

    fn seed_provider_with_ports(
        db: &TestDb,
        agent_id: i64,
        name: &str,
        assigned_mesh_port: i64,
        desired_active: bool,
    ) {
        db.connection()
            .execute(
                "INSERT INTO providers (
                    agent_id, name, base_url, litellm_adapter, assigned_mesh_port,
                    desired_active, runtime_status, health_status, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'inactive', 'unknown', ?7, ?7)",
                params![
                    agent_id,
                    name,
                    "http://10.0.0.2:11434",
                    "openai",
                    assigned_mesh_port,
                    i64::from(desired_active),
                    T0,
                ],
            )
            .expect("seed provider");
    }

    fn desired_active(db: &TestDb, agent_id: i64, name: &str) -> bool {
        db.connection()
            .query_row(
                "SELECT desired_active FROM providers WHERE agent_id = ?1 AND name = ?2",
                params![agent_id, name],
                |row| row.get::<_, i64>(0),
            )
            .expect("desired_active")
            != 0
    }

    #[tokio::test]
    async fn provider_plan_returns_assignments_200() {
        let db = TestDb::new();
        db.seed_operator("sub-alice", "Alice");
        let token = seed_token(&db, "sub-alice", "alice-workstation");
        let app = test_app(&db);

        let body = plan_request(
            "alice-workstation",
            vec![
                provider_json("alpha", "http://10.0.0.2:11434", &["llama3"], None),
                provider_json("beta", "http://10.0.0.2:8000/v1", &["mistral"], None),
            ],
        );

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/provider-plan")
                    .header("content-type", "application/json")
                    .header("authorization", auth_header(&token))
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .expect("plan");

        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok()),
            Some("application/json")
        );

        let response = json_body(resp).await;
        assert_eq!(response["assignments"].as_array().unwrap().len(), 2);
        assert_eq!(response["rejections"].as_array().unwrap().len(), 0);
        assert_eq!(response["assignments"][0]["provider_name"], "alpha");
        assert_eq!(response["assignments"][0]["mesh_port"], 21_000);
        assert_eq!(response["assignments"][1]["provider_name"], "beta");
        assert_eq!(response["assignments"][1]["mesh_port"], 21_001);
    }

    #[tokio::test]
    async fn provider_plan_invalid_agent_name_returns_400() {
        let db = TestDb::new();
        db.seed_operator("sub-alice", "Alice");
        let token = seed_token(&db, "sub-alice", "alice-workstation");
        let app = test_app(&db);

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/provider-plan")
                    .header("content-type", "application/json")
                    .header("authorization", auth_header(&token))
                    .body(Body::from(plan_request(
                        "Bad_Name",
                        vec![provider_json("ollama", "http://10.0.0.2:11434", &["llama3"], None)],
                    )))
                    .unwrap(),
            )
            .await
            .expect("plan");

        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        let body = json_body(resp).await;
        assert_eq!(body["error"]["code"], "invalid_agent_name");
        assert_eq!(body["error"]["message"], INVALID_AGENT_NAME_MESSAGE);
    }

    #[tokio::test]
    async fn provider_plan_missing_bearer_returns_401() {
        let db = TestDb::new();
        let app = test_app(&db);

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/provider-plan")
                    .header("content-type", "application/json")
                    .body(Body::from(plan_request(
                        "alice-workstation",
                        vec![provider_json("ollama", "http://10.0.0.2:11434", &["llama3"], None)],
                    )))
                    .unwrap(),
            )
            .await
            .expect("plan");

        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        let body = json_body(resp).await;
        assert_eq!(body["error"]["code"], INVALID_AGENT_TOKEN_CODE);
        assert_eq!(body["error"]["message"], INVALID_AGENT_TOKEN_MESSAGE);
    }

    #[tokio::test]
    async fn provider_plan_revoked_token_returns_401() {
        let db = TestDb::new();
        db.seed_operator("sub-alice", "Alice");
        let created = TokenService::new(db.connection(), "test-pepper")
            .create_token("sub-alice", "alice-workstation")
            .expect("create");
        TokenService::new(db.connection(), "test-pepper")
            .revoke_token("sub-alice", "alice-workstation")
            .expect("revoke");

        let app = test_app(&db);
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/provider-plan")
                    .header("content-type", "application/json")
                    .header("authorization", auth_header(&created.plaintext_token))
                    .body(Body::from(plan_request(
                        "alice-workstation",
                        vec![provider_json("ollama", "http://10.0.0.2:11434", &["llama3"], None)],
                    )))
                    .unwrap(),
            )
            .await
            .expect("plan");

        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            json_body(resp).await["error"]["code"],
            INVALID_AGENT_TOKEN_CODE
        );
    }

    #[tokio::test]
    async fn provider_plan_agent_name_mismatch_returns_403() {
        let db = TestDb::new();
        db.seed_operator("sub-alice", "Alice");
        let token = seed_token(&db, "sub-alice", "alice-workstation");
        let app = test_app(&db);

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/provider-plan")
                    .header("content-type", "application/json")
                    .header("authorization", auth_header(&token))
                    .body(Body::from(plan_request(
                        "other-workstation",
                        vec![provider_json("ollama", "http://10.0.0.2:11434", &["llama3"], None)],
                    )))
                    .unwrap(),
            )
            .await
            .expect("plan");

        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        let body = json_body(resp).await;
        assert_eq!(body["error"]["code"], "agent_name_mismatch");
        assert_eq!(body["error"]["message"], AGENT_NAME_MISMATCH_MESSAGE);
    }

    #[tokio::test]
    async fn provider_plan_duplicate_provider_names_returns_400() {
        let db = TestDb::new();
        db.seed_operator("sub-alice", "Alice");
        let token = seed_token(&db, "sub-alice", "alice-workstation");
        let app = test_app(&db);

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/provider-plan")
                    .header("content-type", "application/json")
                    .header("authorization", auth_header(&token))
                    .body(Body::from(plan_request(
                        "alice-workstation",
                        vec![
                            provider_json("ollama", "http://10.0.0.2:11434", &["llama3"], None),
                            provider_json("ollama", "http://10.0.0.2:8000/v1", &["mistral"], None),
                        ],
                    )))
                    .unwrap(),
            )
            .await
            .expect("plan");

        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        let body = json_body(resp).await;
        assert_eq!(body["error"]["code"], "duplicate_provider_names");
        assert_eq!(body["error"]["message"], DUPLICATE_PROVIDER_NAMES_MESSAGE);
    }

    #[tokio::test]
    async fn provider_plan_invalid_provider_name_is_rejection() {
        let db = TestDb::new();
        db.seed_operator("sub-alice", "Alice");
        let token = seed_token(&db, "sub-alice", "alice-workstation");
        let app = test_app(&db);

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/provider-plan")
                    .header("content-type", "application/json")
                    .header("authorization", auth_header(&token))
                    .body(Body::from(plan_request(
                        "alice-workstation",
                        vec![provider_json("Bad_Name", "http://10.0.0.2:11434", &["llama3"], None)],
                    )))
                    .unwrap(),
            )
            .await
            .expect("plan");

        assert_eq!(resp.status(), StatusCode::OK);
        let body = json_body(resp).await;
        assert_eq!(body["assignments"].as_array().unwrap().len(), 0);
        assert_eq!(body["rejections"].as_array().unwrap().len(), 1);
        assert_eq!(body["rejections"][0]["provider_name"], "Bad_Name");
    }

    #[tokio::test]
    async fn provider_plan_invalid_base_url_is_rejection() {
        let db = TestDb::new();
        db.seed_operator("sub-alice", "Alice");
        let token = seed_token(&db, "sub-alice", "alice-workstation");
        let app = test_app(&db);

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/provider-plan")
                    .header("content-type", "application/json")
                    .header("authorization", auth_header(&token))
                    .body(Body::from(plan_request(
                        "alice-workstation",
                        vec![provider_json("ollama", "not-a-url", &["llama3"], None)],
                    )))
                    .unwrap(),
            )
            .await
            .expect("plan");

        assert_eq!(resp.status(), StatusCode::OK);
        let body = json_body(resp).await;
        assert_eq!(body["rejections"][0]["provider_name"], "ollama");
        assert!(
            body["rejections"][0]["error"]
                .as_str()
                .unwrap()
                .contains("base_url")
        );
    }

    #[tokio::test]
    async fn provider_plan_invalid_health_url_is_rejection() {
        let db = TestDb::new();
        db.seed_operator("sub-alice", "Alice");
        let token = seed_token(&db, "sub-alice", "alice-workstation");
        let app = test_app(&db);

        let mut provider =
            provider_json("ollama", "http://10.0.0.2:11434", &["llama3"], None);
        provider["health_url"] = serde_json::json!("relative/path");

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/provider-plan")
                    .header("content-type", "application/json")
                    .header("authorization", auth_header(&token))
                    .body(Body::from(plan_request("alice-workstation", vec![provider])))
                    .unwrap(),
            )
            .await
            .expect("plan");

        assert_eq!(resp.status(), StatusCode::OK);
        let body = json_body(resp).await;
        assert_eq!(body["rejections"][0]["provider_name"], "ollama");
        assert!(
            body["rejections"][0]["error"]
                .as_str()
                .unwrap()
                .contains("health_url")
        );
    }

    #[tokio::test]
    async fn provider_plan_duplicate_models_is_rejection() {
        let db = TestDb::new();
        db.seed_operator("sub-alice", "Alice");
        let token = seed_token(&db, "sub-alice", "alice-workstation");
        let app = test_app(&db);

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/provider-plan")
                    .header("content-type", "application/json")
                    .header("authorization", auth_header(&token))
                    .body(Body::from(plan_request(
                        "alice-workstation",
                        vec![provider_json(
                            "ollama",
                            "http://10.0.0.2:11434",
                            &["llama3", "llama3"],
                            None,
                        )],
                    )))
                    .unwrap(),
            )
            .await
            .expect("plan");

        assert_eq!(resp.status(), StatusCode::OK);
        let body = json_body(resp).await;
        assert_eq!(body["rejections"][0]["provider_name"], "ollama");
        assert!(
            body["rejections"][0]["error"]
                .as_str()
                .unwrap()
                .contains("duplicate")
        );
    }

    #[tokio::test]
    async fn provider_plan_pinned_port_conflict_is_rejection() {
        let db = TestDb::new();
        db.seed_operator("sub-alice", "Alice");
        let token = seed_token(&db, "sub-alice", "alice-workstation");
        let app = test_app(&db);

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/provider-plan")
                    .header("content-type", "application/json")
                    .header("authorization", auth_header(&token))
                    .body(Body::from(plan_request(
                        "alice-workstation",
                        vec![
                            provider_json("ollama", "http://10.0.0.2:11434", &["llama3"], Some(21_020)),
                            provider_json("vllm", "http://10.0.0.2:8000/v1", &["mistral"], Some(21_020)),
                        ],
                    )))
                    .unwrap(),
            )
            .await
            .expect("plan");

        assert_eq!(resp.status(), StatusCode::OK);
        let body = json_body(resp).await;
        assert_eq!(body["assignments"].as_array().unwrap().len(), 1);
        assert_eq!(body["rejections"].as_array().unwrap().len(), 1);
        assert_eq!(body["rejections"][0]["provider_name"], "vllm");
        assert!(
            body["rejections"][0]["error"]
                .as_str()
                .unwrap()
                .contains("conflict")
        );
    }

    #[tokio::test]
    async fn provider_plan_range_exhaustion_is_rejection() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        seed_provider_with_ports(&db, agent_id, "reserved-a", 21_000, false);
        seed_provider_with_ports(&db, agent_id, "reserved-b", 21_001, false);
        let token = seed_token(&db, "sub-alice", "alice-workstation");

        let mut config = test_config(db.canonical_path());
        config.mesh_port_start = 21_000;
        config.mesh_port_end = 21_001;
        let app = provider_plan_router(ProviderPlanAppState {
            config,
            db: Arc::new(Mutex::new(db.open_second_handle())),
            clock: Arc::new(FixedClock::new(T0)),
            litellm_deleter: Arc::new(NoopDeleter),
        });

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/provider-plan")
                    .header("content-type", "application/json")
                    .header("authorization", auth_header(&token))
                    .body(Body::from(plan_request(
                        "alice-workstation",
                        vec![provider_json("ollama", "http://10.0.0.2:11434", &["llama3"], None)],
                    )))
                    .unwrap(),
            )
            .await
            .expect("plan");

        assert_eq!(resp.status(), StatusCode::OK);
        let body = json_body(resp).await;
        assert_eq!(body["assignments"].as_array().unwrap().len(), 0);
        assert_eq!(body["rejections"].as_array().unwrap().len(), 1);
        assert_eq!(body["rejections"][0]["provider_name"], "ollama");
        assert!(
            body["rejections"][0]["error"]
                .as_str()
                .unwrap()
                .contains("exhausted")
        );
    }

    #[tokio::test]
    async fn provider_plan_omitted_provider_is_deactivated() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        seed_provider_with_ports(&db, agent_id, "vllm", 21_011, true);
        let token = seed_token(&db, "sub-alice", "alice-workstation");
        let app = test_app(&db);

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/provider-plan")
                    .header("content-type", "application/json")
                    .header("authorization", auth_header(&token))
                    .body(Body::from(plan_request(
                        "alice-workstation",
                        vec![provider_json("ollama", "http://10.0.0.2:11434", &["llama3"], None)],
                    )))
                    .unwrap(),
            )
            .await
            .expect("plan");

        assert_eq!(resp.status(), StatusCode::OK);
        assert!(!desired_active(&db, agent_id, "vllm"));
        assert!(desired_active(&db, agent_id, "ollama"));
    }

    #[tokio::test]
    async fn provider_plan_inactive_omitted_provider_blocks_port_reuse() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        seed_provider_with_ports(&db, agent_id, "vllm", 21_000, false);
        let token = seed_token(&db, "sub-alice", "alice-workstation");
        let app = test_app(&db);

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/provider-plan")
                    .header("content-type", "application/json")
                    .header("authorization", auth_header(&token))
                    .body(Body::from(plan_request(
                        "alice-workstation",
                        vec![provider_json("ollama", "http://10.0.0.2:11434", &["llama3"], None)],
                    )))
                    .unwrap(),
            )
            .await
            .expect("plan");

        assert_eq!(resp.status(), StatusCode::OK);
        let body = json_body(resp).await;
        assert_eq!(body["assignments"][0]["mesh_port"], 21_001);
    }

    #[tokio::test]
    async fn provider_plan_mixed_assignment_and_rejection() {
        let db = TestDb::new();
        db.seed_operator("sub-alice", "Alice");
        let token = seed_token(&db, "sub-alice", "alice-workstation");
        let app = test_app(&db);

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/provider-plan")
                    .header("content-type", "application/json")
                    .header("authorization", auth_header(&token))
                    .body(Body::from(plan_request(
                        "alice-workstation",
                        vec![
                            provider_json("ollama", "http://10.0.0.2:11434", &["llama3"], None),
                            provider_json("Bad_Name", "http://10.0.0.2:8000/v1", &["mistral"], None),
                        ],
                    )))
                    .unwrap(),
            )
            .await
            .expect("plan");

        assert_eq!(resp.status(), StatusCode::OK);
        let body = json_body(resp).await;
        assert_eq!(body["assignments"].as_array().unwrap().len(), 1);
        assert_eq!(body["rejections"].as_array().unwrap().len(), 1);
        assert_eq!(body["assignments"][0]["provider_name"], "ollama");
        assert_eq!(body["rejections"][0]["provider_name"], "Bad_Name");
    }

    #[tokio::test]
    async fn provider_plan_does_not_create_litellm_models() {
        let db = TestDb::new();
        db.seed_operator("sub-alice", "Alice");
        let token = seed_token(&db, "sub-alice", "alice-workstation");
        let app = test_app(&db);

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/provider-plan")
                    .header("content-type", "application/json")
                    .header("authorization", auth_header(&token))
                    .body(Body::from(plan_request(
                        "alice-workstation",
                        vec![provider_json("ollama", "http://10.0.0.2:11434", &["llama3"], None)],
                    )))
                    .unwrap(),
            )
            .await
            .expect("plan");

        assert_eq!(resp.status(), StatusCode::OK);

        let count: i64 = db
            .connection()
            .query_row("SELECT COUNT(*) FROM litellm_pending_removals", [], |row| {
                row.get(0)
            })
            .unwrap_or(0);
        assert_eq!(count, 0);

        let stored = ProviderRepo::new(db.connection())
            .list_desired_providers("alice-workstation")
            .expect("list");
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].runtime_status, "inactive");
    }

    #[allow(clippy::too_many_arguments)]
    fn seed_provider_with_litellm(
        db: &TestDb,
        agent_id: i64,
        provider_name: &str,
        model: &str,
        assigned_mesh_port: i64,
        published_model_name: &str,
        litellm_model_id: &str,
        desired_active: bool,
    ) -> i64 {
        db.connection()
            .execute(
                "INSERT INTO providers (
                    agent_id, name, base_url, litellm_adapter, assigned_mesh_port,
                    desired_active, runtime_status, health_status, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'active', 'healthy', ?7, ?7)",
                params![
                    agent_id,
                    provider_name,
                    "http://10.0.0.2:11434",
                    "openai",
                    assigned_mesh_port,
                    i64::from(desired_active),
                    T0,
                ],
            )
            .expect("seed provider");
        let provider_id = db.connection().last_insert_rowid();
        db.connection()
            .execute(
                "INSERT INTO provider_models (provider_id, model) VALUES (?1, ?2)",
                params![provider_id, model],
            )
            .expect("seed model");
        let provider_model_id = db.connection().last_insert_rowid();
        db.connection()
            .execute(
                "INSERT INTO litellm_models (provider_model_id, published_model_name, litellm_model_id)
                 VALUES (?1, ?2, ?3)",
                params![provider_model_id, published_model_name, litellm_model_id],
            )
            .expect("seed litellm model");
        provider_id
    }

    fn litellm_model_count_for_provider(db: &TestDb, provider_name: &str) -> i64 {
        db.connection()
            .query_row(
                "SELECT COUNT(*)
                 FROM litellm_models lm
                 INNER JOIN provider_models pm ON pm.id = lm.provider_model_id
                 INNER JOIN providers p ON p.id = pm.provider_id
                 WHERE p.name = ?1",
                [provider_name],
                |row| row.get(0),
            )
            .expect("litellm count")
    }

    fn assigned_mesh_port(db: &TestDb, agent_id: i64, provider_name: &str) -> i64 {
        db.connection()
            .query_row(
                "SELECT assigned_mesh_port FROM providers WHERE agent_id = ?1 AND name = ?2",
                params![agent_id, provider_name],
                |row| row.get(0),
            )
            .expect("mesh port")
    }

    #[tokio::test]
    async fn provider_plan_omitted_provider_removes_litellm_models() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        seed_provider_with_litellm(
            &db,
            agent_id,
            "ollama",
            "llama3",
            21_010,
            "alice-workstation/ollama/llama3",
            "litellm-ollama-id",
            true,
        );
        let vllm_port = 21_011;
        seed_provider_with_litellm(
            &db,
            agent_id,
            "vllm-a",
            "llama3-70b",
            vllm_port,
            "alice-workstation/vllm-a/llama3-70b",
            "litellm-vllm-id",
            true,
        );
        let token = seed_token(&db, "sub-alice", "alice-workstation");
        let (deleter, deleted) = RecordingDeleter::new();
        let app = test_app_with_deleter(&db, Arc::new(deleter));

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/provider-plan")
                    .header("content-type", "application/json")
                    .header("authorization", auth_header(&token))
                    .body(Body::from(plan_request(
                        "alice-workstation",
                        vec![provider_json("ollama", "http://10.0.0.2:11434", &["llama3"], None)],
                    )))
                    .unwrap(),
            )
            .await
            .expect("plan");

        assert_eq!(resp.status(), StatusCode::OK);
        assert!(!desired_active(&db, agent_id, "vllm-a"));
        assert!(desired_active(&db, agent_id, "ollama"));
        assert_eq!(assigned_mesh_port(&db, agent_id, "vllm-a"), vllm_port);
        assert_eq!(litellm_model_count_for_provider(&db, "vllm-a"), 0);

        let deleted_targets = deleted.lock().expect("lock");
        assert_eq!(deleted_targets.len(), 1);
        assert_eq!(
            deleted_targets[0],
            LiteLlmDeleteTarget::LiteLlmModelId("litellm-vllm-id".to_owned())
        );
    }
}
