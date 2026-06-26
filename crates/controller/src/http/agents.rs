//! Agent name deletion HTTP handler (`DELETE /agents/{agent_name}`).

use std::sync::{Arc, Mutex};

use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::delete,
    Json, Router,
};
use common::validate_slug;
use rusqlite::Connection;

use crate::agents::{AgentService, AgentServiceError};
use crate::auth::Clock;
use crate::config::Config;
use crate::litellm::LiteLlmDeleter;

use super::authn::{self, OperatorSessionError};

/// Shared handler dependencies for agent deletion routes.
#[derive(Clone)]
pub struct AgentsAppState {
    pub config: Config,
    pub db: Arc<Mutex<Connection>>,
    pub clock: Arc<dyn Clock>,
    pub litellm_deleter: Arc<dyn LiteLlmDeleter>,
}

/// Mount agent lifecycle routes on the public HTTPS router.
pub fn agents_router(state: AgentsAppState) -> Router {
    Router::new()
        .route("/agents/{agent_name}", delete(delete_agent))
        .with_state(state)
}

const INVALID_OPERATOR_SESSION_CODE: &str = "invalid_operator_session";
const INVALID_OPERATOR_SESSION_MESSAGE: &str =
    "Operator session is missing, invalid, or expired. Run `agent auth <username>` again.";

#[derive(Debug)]
struct AgentApiError {
    status: StatusCode,
    code: &'static str,
    message: String,
}

impl AgentApiError {
    fn invalid_operator_session() -> Self {
        Self {
            status: StatusCode::UNAUTHORIZED,
            code: INVALID_OPERATOR_SESSION_CODE,
            message: INVALID_OPERATOR_SESSION_MESSAGE.to_owned(),
        }
    }

    fn invalid_agent_name(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            code: "invalid_agent_name",
            message: message.into(),
        }
    }

    fn agent_name_not_found() -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            code: "agent_name_not_found",
            message: "agent name not found".to_owned(),
        }
    }

    fn agent_name_not_owned() -> Self {
        Self {
            status: StatusCode::FORBIDDEN,
            code: "agent_name_not_owned",
            message: "agent name is reserved by another operator".to_owned(),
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

impl IntoResponse for AgentApiError {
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

fn map_delete_error(err: AgentServiceError) -> AgentApiError {
    match err {
        AgentServiceError::InvalidAgentName(naming_err) => {
            AgentApiError::invalid_agent_name(naming_err.to_string())
        }
        AgentServiceError::AgentNameNotFound => AgentApiError::agent_name_not_found(),
        AgentServiceError::AgentNameNotOwned => AgentApiError::agent_name_not_owned(),
        AgentServiceError::LiteLlmDeleteFailed(_) => AgentApiError::litellm_delete_failed(),
        other => AgentApiError::internal(other.to_string()),
    }
}

async fn delete_agent(
    State(state): State<AgentsAppState>,
    headers: HeaderMap,
    Path(agent_name): Path<String>,
) -> Result<StatusCode, AgentApiError> {
    if let Err(naming_err) = validate_slug("agent_name", &agent_name) {
        return Err(AgentApiError::invalid_agent_name(naming_err.to_string()));
    }

    let bearer = authn::extract_bearer_token(&headers)
        .map_err(|_| AgentApiError::invalid_operator_session())?;
    let conn = state.db.lock().expect("db lock");
    let oidc_subject = authn::resolve_operator_oidc_subject(&conn, state.clock.as_ref(), &bearer)
        .map_err(|err| match err {
            OperatorSessionError::InvalidSession => AgentApiError::invalid_operator_session(),
            OperatorSessionError::Internal(message) => AgentApiError::internal(message),
        })?;

    AgentService::new(&conn)
        .delete_agent(&oidc_subject, &agent_name, state.litellm_deleter.as_ref())
        .map_err(map_delete_error)?;

    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::AuthStore;
    use crate::litellm::{LiteLlmClientError, LiteLlmDeleteTarget};
    use crate::testutil::{test_config, TestDb};
    use crate::tokens::TokenService;
    use crate::FixedClock;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use rusqlite::params;
    use std::sync::Mutex;
    use tower::ServiceExt;

    const T0: &str = "2025-06-01T12:00:00.000000Z";

    struct RecordingDeleter {
        deleted: Arc<Mutex<Vec<LiteLlmDeleteTarget>>>,
        fail_on: Option<LiteLlmDeleteTarget>,
    }

    impl RecordingDeleter {
        fn new() -> (Self, Arc<Mutex<Vec<LiteLlmDeleteTarget>>>) {
            let deleted = Arc::new(Mutex::new(Vec::new()));
            (
                Self {
                    deleted: Arc::clone(&deleted),
                    fail_on: None,
                },
                deleted,
            )
        }

        fn failing_on(target: LiteLlmDeleteTarget) -> Self {
            Self {
                deleted: Arc::new(Mutex::new(Vec::new())),
                fail_on: Some(target),
            }
        }
    }

    impl LiteLlmDeleter for RecordingDeleter {
        fn delete_model(&self, target: LiteLlmDeleteTarget) -> Result<(), LiteLlmClientError> {
            if self.fail_on.as_ref() == Some(&target) {
                return Err(LiteLlmClientError::Unavailable);
            }
            self.deleted.lock().expect("lock").push(target);
            Ok(())
        }
    }

    fn complete_session(db: &TestDb, polling_handle: &str, oidc_subject: &str) {
        let store = AuthStore::new(db.connection());
        store
            .create_pending_session("alice", polling_handle, "state-1", "nonce-1", T0)
            .expect("create session");
        store
            .complete("state-1", oidc_subject, "Alice", T0)
            .expect("complete session");
    }

    fn test_app(db: &TestDb, deleter: Arc<dyn LiteLlmDeleter>) -> Router {
        let config = test_config(db.canonical_path());
        agents_router(AgentsAppState {
            config,
            db: Arc::new(Mutex::new(db.open_second_handle())),
            clock: Arc::new(FixedClock::new(T0)),
            litellm_deleter: deleter,
        })
    }

    async fn json_body(response: axum::response::Response) -> serde_json::Value {
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes();
        serde_json::from_slice(&bytes).expect("json body")
    }

    fn auth_header(handle: &str) -> String {
        format!("Bearer {handle}")
    }

    fn seed_provider_stack(
        db: &TestDb,
        agent_id: i64,
        published_model_name: &str,
        litellm_model_id: &str,
    ) {
        db.connection()
            .execute(
                "INSERT INTO providers (
                    agent_id, name, base_url, litellm_adapter, runtime_status, health_status
                ) VALUES (?1, 'ollama', 'http://127.0.0.1:11434', 'openai', 'inactive', 'unknown')",
                [agent_id],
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
                "INSERT INTO litellm_models (provider_model_id, published_model_name, litellm_model_id)
                 VALUES (?1, ?2, ?3)",
                params![provider_model_id, published_model_name, litellm_model_id],
            )
            .expect("litellm model");
    }

    fn count_rows(db: &TestDb, table: &str) -> i64 {
        db.connection()
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| row.get(0))
            .expect("count")
    }

    fn operator_id(db: &TestDb, oidc_subject: &str) -> i64 {
        db.connection()
            .query_row(
                "SELECT id FROM operators WHERE oidc_subject = ?1",
                [oidc_subject],
                |row| row.get(0),
            )
            .expect("operator id")
    }

    #[tokio::test]
    async fn delete_agent_returns_204_and_cascades_local_state() {
        let db = TestDb::new();
        complete_session(&db, "poll-alice", "sub-alice");
        let operator_id = operator_id(&db, "sub-alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        TokenService::new(db.connection(), "test-pepper")
            .create_token("sub-alice", "alice-workstation")
            .expect("token");
        seed_provider_stack(
            &db,
            agent_id,
            "alice-workstation/ollama/llama3",
            "model-abc123",
        );

        let (deleter, deleted) = RecordingDeleter::new();
        let app = test_app(&db, Arc::new(deleter));

        let resp = app
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri("/agents/alice-workstation")
                    .header("authorization", auth_header("poll-alice"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("delete");

        assert_eq!(resp.status(), StatusCode::NO_CONTENT);
        assert_eq!(count_rows(&db, "agents"), 0);
        assert_eq!(count_rows(&db, "agent_tokens"), 0);
        assert_eq!(count_rows(&db, "providers"), 0);
        assert_eq!(count_rows(&db, "litellm_models"), 0);

        let deleted = deleted.lock().expect("lock");
        assert_eq!(deleted.len(), 1);
        assert_eq!(
            deleted[0],
            LiteLlmDeleteTarget::LiteLlmModelId("model-abc123".to_owned())
        );
    }

    #[tokio::test]
    async fn delete_agent_missing_bearer_returns_401() {
        let db = TestDb::new();
        let (deleter, _) = RecordingDeleter::new();
        let app = test_app(&db, Arc::new(deleter));

        let resp = app
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri("/agents/alice-workstation")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("delete");

        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            json_body(resp).await["error"]["code"],
            "invalid_operator_session"
        );
    }

    #[tokio::test]
    async fn delete_agent_invalid_agent_name_returns_400() {
        let db = TestDb::new();
        complete_session(&db, "poll-alice", "sub-alice");
        let (deleter, _) = RecordingDeleter::new();
        let app = test_app(&db, Arc::new(deleter));

        let resp = app
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri("/agents/Bad_Name")
                    .header("authorization", auth_header("poll-alice"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("delete");

        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            json_body(resp).await["error"]["code"],
            "invalid_agent_name"
        );
    }

    #[tokio::test]
    async fn delete_agent_wrong_owner_returns_403() {
        let db = TestDb::new();
        let alice_id = db.seed_operator("sub-alice", "Alice");
        db.seed_operator("sub-bob", "Bob");
        db.seed_agent("alice-workstation", alice_id);
        complete_session(&db, "poll-bob", "sub-bob");

        let (deleter, deleted) = RecordingDeleter::new();
        let app = test_app(&db, Arc::new(deleter));

        let resp = app
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri("/agents/alice-workstation")
                    .header("authorization", auth_header("poll-bob"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("delete");

        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            json_body(resp).await["error"]["code"],
            "agent_name_not_owned"
        );
        assert_eq!(count_rows(&db, "agents"), 1);
        assert!(deleted.lock().expect("lock").is_empty());
    }

    #[tokio::test]
    async fn delete_agent_unknown_agent_returns_404() {
        let db = TestDb::new();
        complete_session(&db, "poll-alice", "sub-alice");
        let (deleter, _) = RecordingDeleter::new();
        let app = test_app(&db, Arc::new(deleter));

        let resp = app
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri("/agents/missing-agent")
                    .header("authorization", auth_header("poll-alice"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("delete");

        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            json_body(resp).await["error"]["code"],
            "agent_name_not_found"
        );
    }

    #[tokio::test]
    async fn delete_agent_litellm_failure_returns_502_without_local_delete() {
        let db = TestDb::new();
        complete_session(&db, "poll-alice", "sub-alice");
        let operator_id = operator_id(&db, "sub-alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        seed_provider_stack(
            &db,
            agent_id,
            "alice-workstation/ollama/llama3",
            "model-abc123",
        );

        let deleter = Arc::new(RecordingDeleter::failing_on(
            LiteLlmDeleteTarget::LiteLlmModelId("model-abc123".to_owned()),
        ));
        let app = test_app(&db, deleter);

        let resp = app
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri("/agents/alice-workstation")
                    .header("authorization", auth_header("poll-alice"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("delete");

        assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
        assert_eq!(
            json_body(resp).await["error"]["code"],
            "litellm_delete_failed"
        );
        assert_eq!(count_rows(&db, "agents"), 1);
        assert_eq!(count_rows(&db, "litellm_models"), 1);
    }
}
