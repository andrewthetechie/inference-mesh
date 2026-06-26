//! Provider registration HTTP handler (`POST /register`).

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::str::FromStr;
use std::sync::{Arc, Mutex};

use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use common::{validate_slug, ActivatedProvider, RegisterProvidersRequest};
use rusqlite::Connection;

use crate::auth::Clock;
use crate::config::Config;
use crate::reconciler::{is_registration_allowed, registration_degraded_message};
use crate::litellm::{
    build_model_payloads, rollback_provider_registration, CreatedLiteLlmModel, LiteLlmClient,
    LiteLlmClientError, LiteLlmDeleter, LiteLlmModelPayload,
    ModelPayloadProvider, ProviderRollbackContext, RollbackTrigger,
};
use crate::providers::{
    ProviderRegistrationService, ProviderRepo, ProviderRegistrationError,
    RegistrationPlanMismatch, RegisteredProviderState, StoredProvider,
};
use crate::tokens::{TokenService, TokenVerifyError};

use super::authn;

/// Boundary for LiteLLM model creation (mockable in tests).
pub trait LiteLlmModelRegistrar: Send + Sync {
    fn create_model(
        &self,
        payload: &LiteLlmModelPayload,
    ) -> Result<CreatedLiteLlmModel, LiteLlmClientError>;
}

impl LiteLlmModelRegistrar for LiteLlmClient {
    fn create_model(
        &self,
        payload: &LiteLlmModelPayload,
    ) -> Result<CreatedLiteLlmModel, LiteLlmClientError> {
        LiteLlmClient::create_model(self, payload)
    }
}

/// Combined LiteLLM boundary for registration create and rollback delete.
pub trait LiteLlmRegistrationBoundary: LiteLlmModelRegistrar + LiteLlmDeleter {}

impl<T> LiteLlmRegistrationBoundary for T where T: LiteLlmModelRegistrar + LiteLlmDeleter {}

/// Shared handler dependencies for provider registration routes.
#[derive(Clone)]
pub struct RegisterAppState {
    pub config: Config,
    pub db: Arc<Mutex<Connection>>,
    pub clock: Arc<dyn Clock>,
    pub litellm: Arc<dyn LiteLlmRegistrationBoundary>,
}

/// Mount provider registration routes on the mesh-bound Controller interface.
pub fn register_router(state: RegisterAppState) -> Router {
    Router::new()
        .route("/register", post(register))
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
const MALFORMED_MESH_IP_MESSAGE: &str = "mesh_ip must be a valid IP address.";
const REGISTRATION_PLAN_MISMATCH_MESSAGE: &str =
    "One or more providers are unknown or have a mesh port mismatch with the provider plan.";
const RECONCILIATION_DEGRADED_CODE: &str = "reconciliation_degraded";

#[derive(Debug)]
struct RegisterApiError {
    status: StatusCode,
    code: &'static str,
    message: String,
}

impl RegisterApiError {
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

    fn malformed_mesh_ip() -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            code: "malformed_mesh_ip",
            message: MALFORMED_MESH_IP_MESSAGE.to_owned(),
        }
    }

    fn invalid_provider(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            code: "invalid_provider",
            message: message.into(),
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

    fn registration_plan_mismatch(detail: impl Into<String>) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            code: "registration_plan_mismatch",
            message: format!("{REGISTRATION_PLAN_MISMATCH_MESSAGE} {}", detail.into()),
        }
    }

    fn reconciliation_degraded() -> Self {
        Self {
            status: StatusCode::SERVICE_UNAVAILABLE,
            code: RECONCILIATION_DEGRADED_CODE,
            message: registration_degraded_message().to_owned(),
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

impl IntoResponse for RegisterApiError {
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

fn map_verify_error(err: TokenVerifyError) -> RegisterApiError {
    match err {
        TokenVerifyError::InvalidFormat
        | TokenVerifyError::NotFound
        | TokenVerifyError::Revoked => RegisterApiError::invalid_agent_token(),
        TokenVerifyError::Sqlite(err) => RegisterApiError::internal(err.to_string()),
    }
}

fn has_duplicate_provider_names(providers: &[ActivatedProvider]) -> bool {
    let mut seen = HashSet::with_capacity(providers.len());
    providers
        .iter()
        .any(|provider| !seen.insert(provider.provider_name.as_str()))
}

fn validate_mesh_ip(mesh_ip: &str) -> Result<(), RegisterApiError> {
    if IpAddr::from_str(mesh_ip).is_err() {
        return Err(RegisterApiError::malformed_mesh_ip());
    }
    Ok(())
}

fn validate_activated_providers(
    providers: &[ActivatedProvider],
) -> Result<Vec<ActivatedProvider>, RegisterApiError> {
    providers
        .iter()
        .map(|provider| {
            ActivatedProvider::try_new(
                provider.provider_name.clone(),
                provider.mesh_port,
                provider.litellm_adapter.clone(),
                provider.models.clone(),
                provider.health.clone(),
                provider.activation_status.clone(),
            )
            .map_err(|err| RegisterApiError::invalid_provider(err.to_string()))
        })
        .collect()
}

fn map_plan_mismatch(err: RegistrationPlanMismatch) -> RegisterApiError {
    RegisterApiError::registration_plan_mismatch(err.to_string())
}

// Each parameter is a distinct registration fact; a wrapper struct would not aid clarity.
#[allow(clippy::too_many_arguments)]
fn register_litellm_models(
    litellm: &dyn LiteLlmRegistrationBoundary,
    registration: &ProviderRegistrationService<'_>,
    agent_name: &str,
    mesh_ip: &str,
    mesh_port: u16,
    stored: &StoredProvider,
    registered: &RegisteredProviderState,
    now: &str,
) -> Result<(), RegisterApiError> {
    let payload_provider = ModelPayloadProvider {
        provider_name: stored.provider_name.clone(),
        base_url: stored.base_url.clone(),
        litellm_adapter: stored.litellm_adapter.clone(),
        mesh_port,
        models: registered
            .models
            .iter()
            .map(|model| model.model.clone())
            .collect(),
        api_key: stored.api_key.clone(),
    };

    let payloads = build_model_payloads(agent_name, mesh_ip, &payload_provider)
        .map_err(|err| RegisterApiError::internal(err.to_string()))?;

    let provider_id = registered
        .provider_id
        .expect("available provider must have provider_id");

    let rollback_context = ProviderRollbackContext {
        agent_name: agent_name.to_owned(),
        provider_name: stored.provider_name.clone(),
        provider_id,
        litellm,
        registration,
    };

    let mut created_models: Vec<CreatedLiteLlmModel> = Vec::new();

    for (payload, model_ref) in payloads.iter().zip(registered.models.iter()) {
        match litellm.create_model(payload) {
            Ok(created) => {
                created_models.push(created);
                let current = created_models.last().expect("just pushed");
                let litellm_model_id = current
                    .litellm_model_id
                    .clone()
                    .unwrap_or_else(|| current.published_model_name.clone());

                if let Err(err) = registration.persist_litellm_model(
                    model_ref.provider_model_id,
                    &current.published_model_name,
                    &litellm_model_id,
                    now,
                ) {
                    let outcome = rollback_provider_registration(
                        &rollback_context,
                        &created_models,
                        RollbackTrigger::ModelPersist(err.to_string()),
                        now,
                    )
                    .map_err(|rollback_err| RegisterApiError::internal(rollback_err.to_string()))?;
                    return Err(RegisterApiError::internal(outcome.error_message));
                }
            }
            Err(err) => {
                rollback_provider_registration(
                    &rollback_context,
                    &created_models,
                    RollbackTrigger::ModelCreate(err.clone()),
                    now,
                )
                .map_err(|rollback_err| RegisterApiError::internal(rollback_err.to_string()))?;
                return Err(RegisterApiError::internal(err.to_string()));
            }
        }
    }

    Ok(())
}

async fn register(
    State(state): State<RegisterAppState>,
    headers: HeaderMap,
    Json(body): Json<RegisterProvidersRequest>,
) -> Result<StatusCode, RegisterApiError> {
    if validate_slug("agent_name", &body.agent_name).is_err() {
        return Err(RegisterApiError::invalid_agent_name());
    }

    validate_mesh_ip(&body.mesh_ip)?;

    if has_duplicate_provider_names(&body.providers) {
        return Err(RegisterApiError::duplicate_provider_names());
    }

    let providers = validate_activated_providers(&body.providers)?;

    let bearer = authn::extract_bearer_token(&headers)
        .map_err(|_| RegisterApiError::invalid_agent_token())?;
    let conn = state.db.lock().expect("db lock");

    if !is_registration_allowed(&conn)
        .map_err(|err| RegisterApiError::internal(err.to_string()))?
    {
        return Err(RegisterApiError::reconciliation_degraded());
    }

    let verified = TokenService::new(&conn, &state.config.agent_token_pepper)
        .verify_token(&bearer)
        .map_err(map_verify_error)?;

    if verified.agent_name != body.agent_name {
        return Err(RegisterApiError::agent_name_mismatch());
    }

    let registration = ProviderRegistrationService::new(&conn);
    registration
        .validate_registration_plan(&body.agent_name, &providers)
        .map_err(map_plan_mismatch)?;

    let now = state
        .clock
        .now(&conn)
        .map_err(|err| RegisterApiError::internal(err.to_string()))?;

    let stored_providers: HashMap<String, StoredProvider> = ProviderRepo::new(&conn)
        .list_desired_providers(&body.agent_name)
        .map_err(|err| RegisterApiError::internal(err.to_string()))?
        .into_iter()
        .map(|provider| (provider.provider_name.clone(), provider))
        .collect();

    let activation_by_name: HashMap<String, ActivatedProvider> = providers
        .iter()
        .map(|provider| (provider.provider_name.clone(), provider.clone()))
        .collect();

    let results = registration
        .persist_registration(&body.agent_name, &body.mesh_ip, &providers, &now)
        .map_err(map_registration_error)?;

    for registered in &results {
        if !registered.available {
            continue;
        }

        let stored = stored_providers
            .get(&registered.provider_name)
            .ok_or_else(|| RegisterApiError::internal("stored provider missing after persist"))?;

        let activation = activation_by_name
            .get(&registered.provider_name)
            .expect("activation provider present");

        register_litellm_models(
            state.litellm.as_ref(),
            &registration,
            &body.agent_name,
            &body.mesh_ip,
            activation.mesh_port,
            stored,
            registered,
            &now,
        )?;
    }

    Ok(StatusCode::NO_CONTENT)
}

fn map_registration_error(err: ProviderRegistrationError) -> RegisterApiError {
    match err {
        ProviderRegistrationError::AgentNameNotFound => {
            RegisterApiError::registration_plan_mismatch("agent name not found")
        }
        ProviderRegistrationError::Sqlite(err) => RegisterApiError::internal(err.to_string()),
    }
}

#[cfg(test)]
mod tests;
