//! Agent heartbeat HTTP handler (`POST /heartbeat`).

use std::sync::{Arc, Mutex};

use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use common::{validate_slug, HeartbeatRequest};
use rusqlite::Connection;

use crate::auth::Clock;
use crate::config::Config;
use crate::providers::{reconcile_provider_health, ProviderHealthError, ProviderHealthLiteLlm};
use crate::tokens::{TokenService, TokenVerifyError};

use super::authn;

/// Shared handler dependencies for agent heartbeat routes.
#[derive(Clone)]
pub struct HeartbeatAppState {
    pub config: Config,
    pub db: Arc<Mutex<Connection>>,
    pub clock: Arc<dyn Clock>,
    pub litellm: Arc<dyn ProviderHealthLiteLlm>,
}

/// Mount agent heartbeat routes on the mesh-bound Controller interface.
pub fn heartbeat_router(state: HeartbeatAppState) -> Router {
    Router::new()
        .route("/heartbeat", post(heartbeat))
        .with_state(state)
}

const INVALID_AGENT_NAME_MESSAGE: &str =
    "Agent name must be a lowercase slug using letters, numbers, and single hyphens.";
const INVALID_AGENT_TOKEN_CODE: &str = "invalid_agent_token";
const INVALID_AGENT_TOKEN_MESSAGE: &str = "Agent token is missing, invalid, or revoked.";
const AGENT_NAME_MISMATCH_MESSAGE: &str =
    "Agent token is not valid for the requested agent name.";

#[derive(Debug)]
struct HeartbeatApiError {
    status: StatusCode,
    code: &'static str,
    message: String,
}

impl HeartbeatApiError {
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

    fn internal(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            code: "internal_error",
            message: message.into(),
        }
    }
}

impl IntoResponse for HeartbeatApiError {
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

fn map_verify_error(err: TokenVerifyError) -> HeartbeatApiError {
    match err {
        TokenVerifyError::InvalidFormat
        | TokenVerifyError::NotFound
        | TokenVerifyError::Revoked => HeartbeatApiError::invalid_agent_token(),
        TokenVerifyError::Sqlite(err) => HeartbeatApiError::internal(err.to_string()),
    }
}

fn map_health_error(err: ProviderHealthError) -> HeartbeatApiError {
    match err {
        ProviderHealthError::AgentNameNotFound | ProviderHealthError::ProviderNotFound => {
            HeartbeatApiError {
                status: StatusCode::CONFLICT,
                code: "heartbeat_plan_mismatch",
                message: err.to_string(),
            }
        }
        ProviderHealthError::LiteLlmCreate(_)
        | ProviderHealthError::LiteLlmDelete(_)
        | ProviderHealthError::Rollback(_) => HeartbeatApiError {
            status: StatusCode::BAD_GATEWAY,
            code: "litellm_unavailable",
            message: err.to_string(),
        },
        other => HeartbeatApiError::internal(other.to_string()),
    }
}

async fn heartbeat(
    State(state): State<HeartbeatAppState>,
    headers: HeaderMap,
    Json(body): Json<HeartbeatRequest>,
) -> Result<StatusCode, HeartbeatApiError> {
    if validate_slug("agent_name", &body.agent_name).is_err() {
        return Err(HeartbeatApiError::invalid_agent_name());
    }

    let bearer = authn::extract_bearer_token(&headers)
        .map_err(|_| HeartbeatApiError::invalid_agent_token())?;
    let conn = state.db.lock().expect("db lock");

    let verified = TokenService::new(&conn, &state.config.agent_token_pepper)
        .verify_token(&bearer)
        .map_err(map_verify_error)?;

    if verified.agent_name != body.agent_name {
        return Err(HeartbeatApiError::agent_name_mismatch());
    }

    let now = state
        .clock
        .now(&conn)
        .map_err(|err| HeartbeatApiError::internal(err.to_string()))?;

    for provider in &body.providers {
        reconcile_provider_health(
            &conn,
            state.litellm.as_ref(),
            &body.agent_name,
            &provider.provider_name,
            &provider.health,
            &now,
        )
        .map_err(map_health_error)?;
    }

    Ok(StatusCode::NO_CONTENT)
}
