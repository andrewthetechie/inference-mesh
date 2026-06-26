//! Reconcile Provider Health reports to LiteLLM model visibility.

use std::fmt;

use common::ProviderHealth;
use rusqlite::{params, Connection, Error as RusqliteError};

use crate::litellm::{
    build_model_payloads, remove_litellm_models_for_provider, rollback_provider_registration,
    CreatedLiteLlmModel, LiteLlmClient, LiteLlmClientError, LiteLlmDeleter, LiteLlmModelPayload, LiteLlmModelPayloadError, ModelPayloadProvider, ModelRemovalError,
    ProviderRollbackContext, RollbackError, RollbackTrigger,
};
use crate::providers::{
    persist_litellm_model, ProviderRegistrationService, ProviderRepo, ProviderRepoError,
    StoredProvider,
};

const RUNTIME_ACTIVE: &str = "active";
const RUNTIME_UNAVAILABLE: &str = "unavailable";
const RUNTIME_INACTIVE: &str = "inactive";
const HEALTH_HEALTHY: &str = "healthy";
const HEALTH_UNHEALTHY: &str = "unhealthy";

/// LiteLLM create/delete boundary for health reconciliation (mockable in tests).
pub trait ProviderHealthLiteLlm: LiteLlmDeleter {
    fn create_model(
        &self,
        payload: &LiteLlmModelPayload,
    ) -> Result<CreatedLiteLlmModel, LiteLlmClientError>;
}

impl ProviderHealthLiteLlm for LiteLlmClient {
    fn create_model(
        &self,
        payload: &LiteLlmModelPayload,
    ) -> Result<CreatedLiteLlmModel, LiteLlmClientError> {
        LiteLlmClient::create_model(self, payload)
    }
}

/// LiteLLM visibility action taken during health reconciliation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderHealthTransition {
    NoOp,
    Create,
    Delete,
    DeleteRecreate,
}

/// Result of reconciling one Provider's reported health to LiteLLM visibility.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderHealthOutcome {
    pub agent_name: String,
    pub provider_name: String,
    pub provider_id: i64,
    pub transition: ProviderHealthTransition,
    pub visibility_matches_health: bool,
}

/// Error reconciling Provider health to LiteLLM visibility.
#[derive(Debug)]
pub enum ProviderHealthError {
    AgentNameNotFound,
    ProviderNotFound,
    PayloadBuild(LiteLlmModelPayloadError),
    LiteLlmCreate(LiteLlmClientError),
    LiteLlmDelete(LiteLlmClientError),
    Rollback(RollbackError),
    Sqlite(RusqliteError),
}

impl fmt::Display for ProviderHealthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProviderHealthError::AgentNameNotFound => write!(f, "agent name not found"),
            ProviderHealthError::ProviderNotFound => write!(f, "provider not found"),
            ProviderHealthError::PayloadBuild(err) => write!(f, "{err}"),
            ProviderHealthError::LiteLlmCreate(err) => {
                write!(f, "LiteLLM model creation failed: {err}")
            }
            ProviderHealthError::LiteLlmDelete(err) => {
                write!(f, "LiteLLM model deletion failed: {err}")
            }
            ProviderHealthError::Rollback(err) => write!(f, "{err}"),
            ProviderHealthError::Sqlite(err) => write!(f, "database error: {err}"),
        }
    }
}

impl std::error::Error for ProviderHealthError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ProviderHealthError::PayloadBuild(err) => Some(err),
            ProviderHealthError::Rollback(err) => Some(err),
            ProviderHealthError::Sqlite(err) => Some(err),
            _ => None,
        }
    }
}

impl From<ProviderRepoError> for ProviderHealthError {
    fn from(err: ProviderRepoError) -> Self {
        match err {
            ProviderRepoError::AgentNameNotFound => ProviderHealthError::AgentNameNotFound,
            ProviderRepoError::ProviderNotFound => ProviderHealthError::ProviderNotFound,
            ProviderRepoError::Sqlite(err) => ProviderHealthError::Sqlite(err),
            ProviderRepoError::DuplicateModels { .. } => {
                ProviderHealthError::Sqlite(RusqliteError::InvalidQuery)
            }
        }
    }
}

impl From<RusqliteError> for ProviderHealthError {
    fn from(err: RusqliteError) -> Self {
        ProviderHealthError::Sqlite(err)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ProviderModelRef {
    provider_model_id: i64,
    model: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PersistedLiteLlmModel {
    provider_model_id: i64,
    published_model_name: String,
    litellm_model_id: String,
    updated_at: String,
}

/// Reconcile one Provider's reported health to LiteLLM model visibility.
pub fn reconcile_provider_health(
    conn: &Connection,
    litellm: &dyn ProviderHealthLiteLlm,
    agent_name: &str,
    provider_name: &str,
    reported_health: &ProviderHealth,
    now: &str,
) -> Result<ProviderHealthOutcome, ProviderHealthError> {
    let providers = ProviderRepo::new(conn)
        .list_desired_providers(agent_name)
        .map_err(ProviderHealthError::from)?;

    let Some(provider) = providers
        .into_iter()
        .find(|provider| provider.provider_name == provider_name)
    else {
        return Err(ProviderHealthError::ProviderNotFound);
    };

    let stored_health = stored_is_healthy(&provider.health_status);
    let reported_healthy = reported_health.healthy;
    let health_changed = stored_health != reported_healthy;

    let model_refs = load_provider_model_refs(conn, provider.id)?;
    let litellm_models = load_persisted_litellm_models(conn, provider.id)?;

    let transition = if !reported_healthy {
        if stored_health && !litellm_models.is_empty() {
            ProviderHealthTransition::Delete
        } else if !stored_health && litellm_models.is_empty() {
            ProviderHealthTransition::NoOp
        } else if !litellm_models.is_empty() {
            ProviderHealthTransition::Delete
        } else {
            ProviderHealthTransition::NoOp
        }
    } else if !can_create_litellm_models(&provider) {
        ProviderHealthTransition::NoOp
    } else {
        let desired_payloads = build_desired_payloads(agent_name, &provider, &model_refs)?;
        let params_stale = provider_config_changed_since_litellm_sync(&provider, &litellm_models);
        let all_models_registered = litellm_models.len() == desired_payloads.len()
            && desired_payloads.iter().all(|payload| {
                litellm_models
                    .iter()
                    .any(|row| row.published_model_name == payload.model_name)
            });

        if !health_changed && all_models_registered && !params_stale {
            ProviderHealthTransition::NoOp
        } else if litellm_models.is_empty() {
            ProviderHealthTransition::Create
        } else if params_stale || !all_models_registered {
            ProviderHealthTransition::DeleteRecreate
        } else if health_changed {
            ProviderHealthTransition::Create
        } else {
            ProviderHealthTransition::NoOp
        }
    };

    match transition {
        ProviderHealthTransition::NoOp => {
            persist_health_state(conn, &provider, reported_health, now)?;
        }
        ProviderHealthTransition::Delete => {
            delete_all_litellm_models(litellm, conn, &provider, &litellm_models)?;
            persist_health_state(conn, &provider, reported_health, now)?;
        }
        ProviderHealthTransition::Create => {
            create_missing_litellm_models(
                conn,
                litellm,
                agent_name,
                &provider,
                &model_refs,
                &litellm_models,
                now,
            )?;
            persist_health_state(conn, &provider, reported_health, now)?;
        }
        ProviderHealthTransition::DeleteRecreate => {
            delete_all_litellm_models(litellm, conn, &provider, &litellm_models)?;
            create_all_litellm_models(conn, litellm, agent_name, &provider, &model_refs, now)?;
            persist_health_state(conn, &provider, reported_health, now)?;
        }
    }

    let visibility_matches_health = match transition {
        ProviderHealthTransition::NoOp => {
            if reported_healthy && can_create_litellm_models(&provider) {
                let current = load_persisted_litellm_models(conn, provider.id)?;
                current.len() == model_refs.len()
            } else {
                !reported_healthy && load_persisted_litellm_models(conn, provider.id)?.is_empty()
            }
        }
        ProviderHealthTransition::Delete => load_persisted_litellm_models(conn, provider.id)?.is_empty(),
        ProviderHealthTransition::Create | ProviderHealthTransition::DeleteRecreate => {
            if reported_healthy && can_create_litellm_models(&provider) {
                load_persisted_litellm_models(conn, provider.id)?.len() == model_refs.len()
            } else {
                false
            }
        }
    };

    Ok(ProviderHealthOutcome {
        agent_name: agent_name.to_owned(),
        provider_name: provider_name.to_owned(),
        provider_id: provider.id,
        transition,
        visibility_matches_health,
    })
}

fn stored_is_healthy(health_status: &str) -> bool {
    health_status == HEALTH_HEALTHY
}

fn can_create_litellm_models(provider: &StoredProvider) -> bool {
    provider.desired_active
        && provider.runtime_status != RUNTIME_INACTIVE
        && provider.last_registered_at.is_some()
        && provider.mesh_ip.is_some()
        && provider.assigned_mesh_port.is_some()
}

fn build_desired_payloads(
    agent_name: &str,
    provider: &StoredProvider,
    model_refs: &[ProviderModelRef],
) -> Result<Vec<LiteLlmModelPayload>, ProviderHealthError> {
    let mesh_ip = provider
        .mesh_ip
        .as_deref()
        .expect("mesh_ip required for payload build");
    let mesh_port = provider
        .assigned_mesh_port
        .expect("assigned mesh port required for payload build");

    let payload_provider = ModelPayloadProvider {
        provider_name: provider.provider_name.clone(),
        base_url: provider.base_url.clone(),
        litellm_adapter: provider.litellm_adapter.clone(),
        mesh_port,
        models: model_refs.iter().map(|model| model.model.clone()).collect(),
        api_key: provider.api_key.clone(),
    };

    build_model_payloads(agent_name, mesh_ip, &payload_provider)
        .map_err(ProviderHealthError::PayloadBuild)
}

fn provider_config_changed_since_litellm_sync(
    provider: &StoredProvider,
    litellm_models: &[PersistedLiteLlmModel],
) -> bool {
    if litellm_models.is_empty() {
        return false;
    }

    let latest_litellm_updated = litellm_models
        .iter()
        .map(|model| model.updated_at.as_str())
        .max()
        .expect("non-empty litellm models");

    provider.updated_at.as_str() > latest_litellm_updated
}

fn load_provider_model_refs(
    conn: &Connection,
    provider_id: i64,
) -> Result<Vec<ProviderModelRef>, ProviderHealthError> {
    let mut stmt = conn.prepare(
        "SELECT id, model FROM provider_models WHERE provider_id = ?1 ORDER BY model ASC",
    )?;
    let models = stmt
        .query_map([provider_id], |row| {
            Ok(ProviderModelRef {
                provider_model_id: row.get(0)?,
                model: row.get(1)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(models)
}

fn load_persisted_litellm_models(
    conn: &Connection,
    provider_id: i64,
) -> Result<Vec<PersistedLiteLlmModel>, ProviderHealthError> {
    let mut stmt = conn.prepare(
        "SELECT lm.provider_model_id, lm.published_model_name, lm.litellm_model_id, lm.updated_at
         FROM litellm_models lm
         INNER JOIN provider_models pm ON pm.id = lm.provider_model_id
         WHERE pm.provider_id = ?1
         ORDER BY lm.published_model_name ASC",
    )?;
    let models = stmt
        .query_map([provider_id], |row| {
            Ok(PersistedLiteLlmModel {
                provider_model_id: row.get(0)?,
                published_model_name: row.get(1)?,
                litellm_model_id: row.get(2)?,
                updated_at: row.get(3)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(models)
}

fn persist_health_state(
    conn: &Connection,
    provider: &StoredProvider,
    reported_health: &ProviderHealth,
    now: &str,
) -> Result<(), ProviderHealthError> {
    let (runtime_status, health_status, activation_error) = if reported_health.healthy {
        if can_create_litellm_models(provider) {
            (RUNTIME_ACTIVE, HEALTH_HEALTHY, None)
        } else {
            (
                provider.runtime_status.as_str(),
                HEALTH_HEALTHY,
                provider.activation_error.clone(),
            )
        }
    } else {
        (
            RUNTIME_UNAVAILABLE,
            HEALTH_UNHEALTHY,
            reported_health
                .status_message
                .clone()
                .or(provider.activation_error.clone()),
        )
    };

    conn.execute(
        "UPDATE providers SET
            runtime_status = ?1,
            health_status = ?2,
            activation_error = ?3,
            last_heartbeat_at = ?4
         WHERE id = ?5",
        params![
            runtime_status,
            health_status,
            activation_error,
            now,
            provider.id,
        ],
    )?;
    Ok(())
}

fn delete_all_litellm_models(
    litellm: &dyn ProviderHealthLiteLlm,
    conn: &Connection,
    provider: &StoredProvider,
    _litellm_models: &[PersistedLiteLlmModel],
) -> Result<(), ProviderHealthError> {
    remove_litellm_models_for_provider(conn, provider.id, litellm)
        .map_err(|err| match err {
            ModelRemovalError::Sqlite(err) => ProviderHealthError::Sqlite(err),
            ModelRemovalError::LiteLlm(err) => ProviderHealthError::LiteLlmDelete(err),
        })
        .map(|_| ())
}

fn clear_persisted_litellm_models_for_created(
    conn: &Connection,
    created_models: &[CreatedLiteLlmModel],
) -> Result<(), ProviderHealthError> {
    for model in created_models {
        conn.execute(
            "DELETE FROM litellm_models WHERE published_model_name = ?1",
            [&model.published_model_name],
        )?;
    }
    Ok(())
}

fn rollback_create_failure(
    conn: &Connection,
    rollback_context: &ProviderRollbackContext<'_>,
    created_models: &[CreatedLiteLlmModel],
    trigger: RollbackTrigger,
    now: &str,
) -> Result<(), ProviderHealthError> {
    let _ = rollback_provider_registration(rollback_context, created_models, trigger, now);
    clear_persisted_litellm_models_for_created(conn, created_models)?;
    Ok(())
}

fn create_missing_litellm_models(
    conn: &Connection,
    litellm: &dyn ProviderHealthLiteLlm,
    agent_name: &str,
    provider: &StoredProvider,
    model_refs: &[ProviderModelRef],
    existing: &[PersistedLiteLlmModel],
    now: &str,
) -> Result<(), ProviderHealthError> {
    let payloads = build_desired_payloads(agent_name, provider, model_refs)?;
    let registration = ProviderRegistrationService::new(conn);
    let rollback_context = ProviderRollbackContext {
        agent_name: agent_name.to_owned(),
        provider_name: provider.provider_name.clone(),
        provider_id: provider.id,
        litellm,
        registration: &registration,
    };

    let mut created_models = Vec::new();

    for (payload, model_ref) in payloads.iter().zip(model_refs.iter()) {
        if existing
            .iter()
            .any(|row| row.published_model_name == payload.model_name)
        {
            continue;
        }

        match litellm.create_model(payload) {
            Ok(created) => {
                created_models.push(created.clone());
                let litellm_model_id = created
                    .litellm_model_id
                    .clone()
                    .unwrap_or_else(|| created.published_model_name.clone());

                if let Err(err) = persist_litellm_model(
                    conn,
                    model_ref.provider_model_id,
                    &created.published_model_name,
                    &litellm_model_id,
                    now,
                ) {
                    rollback_create_failure(
                        conn,
                        &rollback_context,
                        &created_models,
                        RollbackTrigger::ModelPersist(err.to_string()),
                        now,
                    )?;
                    return Err(ProviderHealthError::Rollback(RollbackError::Persistence(err)));
                }
            }
            Err(err) => {
                rollback_create_failure(
                    conn,
                    &rollback_context,
                    &created_models,
                    RollbackTrigger::ModelCreate(err.clone()),
                    now,
                )?;
                return Err(ProviderHealthError::LiteLlmCreate(err));
            }
        }
    }

    Ok(())
}

fn create_all_litellm_models(
    conn: &Connection,
    litellm: &dyn ProviderHealthLiteLlm,
    agent_name: &str,
    provider: &StoredProvider,
    model_refs: &[ProviderModelRef],
    now: &str,
) -> Result<(), ProviderHealthError> {
    create_missing_litellm_models(conn, litellm, agent_name, provider, model_refs, &[], now)
}


#[cfg(test)]
mod tests;
