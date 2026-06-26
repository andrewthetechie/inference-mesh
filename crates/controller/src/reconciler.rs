//! Controller-wide LiteLLM reconciliation from persisted Provider state.

use std::fmt;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use rusqlite::{params, Connection, Error as RusqliteError, OptionalExtension};

use crate::auth::{Clock, SystemClock};
use crate::config::Config;
use crate::litellm::{
    build_model_payloads, remove_litellm_models_for_provider, rollback_provider_registration,
    CreatedLiteLlmModel, LiteLlmClient, LiteLlmClientError, LiteLlmDeleter, LiteLlmHealthStatus, LiteLlmModelPayload, LiteLlmModelPayloadError, ModelPayloadProvider,
    ModelRemovalError, ProviderRollbackContext, RollbackError, RollbackTrigger,
};
use crate::providers::{
    persist_litellm_model, ProviderRegistrationService, ProviderRepo, ProviderRepoError,
    StoredProvider,
};

const RUNTIME_ACTIVE: &str = "active";
const HEALTH_HEALTHY: &str = "healthy";

const STATUS_HEALTHY: &str = "healthy";
const STATUS_DEGRADED: &str = "degraded";

const REGISTRATION_DEGRADED_MESSAGE: &str =
    "LiteLLM reconciliation is degraded; new provider registrations are temporarily rejected.";

/// LiteLLM boundary for reconciliation (mockable in tests).
pub trait ReconcilerLiteLlm: LiteLlmDeleter {
    fn create_model(
        &self,
        payload: &LiteLlmModelPayload,
    ) -> Result<CreatedLiteLlmModel, LiteLlmClientError>;

    fn check_health(&self) -> Result<LiteLlmHealthStatus, LiteLlmClientError>;

    fn verify_store_model_in_db(&self) -> Result<(), LiteLlmClientError>;
}

impl ReconcilerLiteLlm for LiteLlmClient {
    fn create_model(
        &self,
        payload: &LiteLlmModelPayload,
    ) -> Result<CreatedLiteLlmModel, LiteLlmClientError> {
        LiteLlmClient::create_model(self, payload)
    }

    fn check_health(&self) -> Result<LiteLlmHealthStatus, LiteLlmClientError> {
        LiteLlmClient::check_health(self)
    }

    fn verify_store_model_in_db(&self) -> Result<(), LiteLlmClientError> {
        LiteLlmClient::verify_store_model_in_db(self)
    }
}

/// Action taken for one Provider during reconciliation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProviderReconcileAction {
    NoOp,
    Create,
    Delete,
    DeleteRecreate,
}

/// Result of a controller-wide reconciliation run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconciliationOutcome {
    pub healthy: bool,
    pub registration_allowed: bool,
    pub providers_scanned: u32,
    pub repaired_missing: u32,
    pub deleted_stale: u32,
    pub delete_recreated: u32,
    pub last_error: Option<String>,
}

/// Error from reconciliation orchestration (not per-provider work recorded in outcome).
#[derive(Debug)]
pub enum ReconciliationError {
    Sqlite(RusqliteError),
}

impl fmt::Display for ReconciliationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReconciliationError::Sqlite(err) => write!(f, "database error: {err}"),
        }
    }
}

impl std::error::Error for ReconciliationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ReconciliationError::Sqlite(err) => Some(err),
        }
    }
}

impl From<RusqliteError> for ReconciliationError {
    fn from(err: RusqliteError) -> Self {
        ReconciliationError::Sqlite(err)
    }
}

/// User-visible message when registrations are gated on degraded reconciliation.
pub fn registration_degraded_message() -> &'static str {
    REGISTRATION_DEGRADED_MESSAGE
}

/// Whether new Provider registrations are allowed based on the latest reconciliation run.
pub fn is_registration_allowed(conn: &Connection) -> Result<bool, ReconciliationError> {
    let status: Option<String> = conn
        .query_row(
            "SELECT status FROM reconciliation_state ORDER BY id DESC LIMIT 1",
            [],
            |row| row.get(0),
        )
        .optional()?;
    Ok(status.as_deref() == Some(STATUS_HEALTHY))
}

/// Compare SQLite desired/active/healthy state with LiteLLM and repair drift.
pub fn run_reconciliation(
    conn: &Connection,
    litellm: &dyn ReconcilerLiteLlm,
    now: &str,
) -> Result<ReconciliationOutcome, ReconciliationError> {
    let health = match litellm.check_health() {
        Ok(status) if status.healthy => status,
        Ok(_) => {
            let message = "LiteLLM readiness check reported unhealthy".to_owned();
            persist_reconciliation_state(conn, STATUS_DEGRADED, None, Some(&message), now)?;
            return Ok(ReconciliationOutcome {
                healthy: false,
                registration_allowed: false,
                providers_scanned: 0,
                repaired_missing: 0,
                deleted_stale: 0,
                delete_recreated: 0,
                last_error: Some(message),
            });
        }
        Err(err) => {
            let message = format!("LiteLLM unavailable: {err}");
            persist_reconciliation_state(conn, STATUS_DEGRADED, None, Some(&message), now)?;
            return Ok(ReconciliationOutcome {
                healthy: false,
                registration_allowed: false,
                providers_scanned: 0,
                repaired_missing: 0,
                deleted_stale: 0,
                delete_recreated: 0,
                last_error: Some(message),
            });
        }
    };

    let _ = health;

    if let Err(err) = litellm.verify_store_model_in_db() {
        let message = format!("LiteLLM model persistence check failed: {err}");
        persist_reconciliation_state(conn, STATUS_DEGRADED, None, Some(&message), now)?;
        return Ok(ReconciliationOutcome {
            healthy: false,
            registration_allowed: false,
            providers_scanned: 0,
            repaired_missing: 0,
            deleted_stale: 0,
            delete_recreated: 0,
            last_error: Some(message),
        });
    }

    let providers = list_all_providers(conn)?;
    let mut outcome = ReconciliationOutcome {
        healthy: true,
        registration_allowed: true,
        providers_scanned: providers.len() as u32,
        repaired_missing: 0,
        deleted_stale: 0,
        delete_recreated: 0,
        last_error: None,
    };

    for entry in providers {
        match reconcile_provider(conn, litellm, &entry.agent_name, &entry.provider, now) {
            Ok(action) => match action {
                ProviderReconcileAction::NoOp => {}
                ProviderReconcileAction::Create => outcome.repaired_missing += 1,
                ProviderReconcileAction::Delete => outcome.deleted_stale += 1,
                ProviderReconcileAction::DeleteRecreate => outcome.delete_recreated += 1,
            },
            Err(err) => {
                outcome.healthy = false;
                outcome.registration_allowed = false;
                outcome.last_error = Some(format!(
                    "provider {}/{}: {err}",
                    entry.agent_name, entry.provider.provider_name
                ));
            }
        }
    }

    if outcome.healthy {
        persist_reconciliation_state(conn, STATUS_HEALTHY, Some(now), None, now)?;
    } else {
        persist_reconciliation_state(
            conn,
            STATUS_DEGRADED,
            None,
            outcome.last_error.as_deref(),
            now,
        )?;
    }

    Ok(outcome)
}

/// Spawn a background thread that re-runs reconciliation on the monitor interval.
pub fn spawn_periodic_reconciliation(
    config: Config,
    db: Arc<Mutex<Connection>>,
    litellm: Arc<LiteLlmClient>,
) {
    let interval_secs = config.monitor_interval_secs;
    thread::spawn(move || {
        let clock = SystemClock;
        loop {
            thread::sleep(Duration::from_secs(interval_secs));
            let conn = db.lock().expect("db lock");
            if let Ok(now) = clock.now(&conn) {
                let _ = run_reconciliation(&conn, litellm.as_ref(), &now);
            }
        }
    });
}

#[derive(Debug, Clone)]
struct ProviderWithAgent {
    agent_name: String,
    provider: StoredProvider,
}

#[derive(Debug)]
enum ProviderReconcileError {
    PayloadBuild(LiteLlmModelPayloadError),
    LiteLlmCreate(LiteLlmClientError),
    LiteLlmDelete(LiteLlmClientError),
    Rollback(RollbackError),
    Sqlite(RusqliteError),
}

impl From<RusqliteError> for ProviderReconcileError {
    fn from(err: RusqliteError) -> Self {
        ProviderReconcileError::Sqlite(err)
    }
}

impl fmt::Display for ProviderReconcileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProviderReconcileError::PayloadBuild(err) => write!(f, "{err}"),
            ProviderReconcileError::LiteLlmCreate(err) => {
                write!(f, "LiteLLM model creation failed: {err}")
            }
            ProviderReconcileError::LiteLlmDelete(err) => {
                write!(f, "LiteLLM model deletion failed: {err}")
            }
            ProviderReconcileError::Rollback(err) => write!(f, "{err}"),
            ProviderReconcileError::Sqlite(err) => write!(f, "database error: {err}"),
        }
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

fn list_all_providers(conn: &Connection) -> Result<Vec<ProviderWithAgent>, ReconciliationError> {
    let mut stmt = conn.prepare("SELECT agent_name FROM agents ORDER BY agent_name ASC")?;
    let agent_names: Vec<String> = stmt
        .query_map([], |row| row.get(0))?
        .collect::<Result<Vec<_>, _>>()?;

    let repo = ProviderRepo::new(conn);
    let mut providers = Vec::new();
    for agent_name in agent_names {
        let rows = repo
            .list_desired_providers(&agent_name)
            .map_err(|err| match err {
                ProviderRepoError::Sqlite(err) => ReconciliationError::Sqlite(err),
                ProviderRepoError::AgentNameNotFound => {
                    ReconciliationError::Sqlite(RusqliteError::InvalidQuery)
                }
                ProviderRepoError::ProviderNotFound => {
                    ReconciliationError::Sqlite(RusqliteError::InvalidQuery)
                }
                ProviderRepoError::DuplicateModels { .. } => {
                    ReconciliationError::Sqlite(RusqliteError::InvalidQuery)
                }
            })?;
        for provider in rows {
            providers.push(ProviderWithAgent {
                agent_name: agent_name.clone(),
                provider,
            });
        }
    }
    Ok(providers)
}

fn should_have_litellm_models(provider: &StoredProvider) -> bool {
    provider.desired_active
        && provider.runtime_status == RUNTIME_ACTIVE
        && provider.health_status == HEALTH_HEALTHY
        && provider.last_registered_at.is_some()
        && provider.mesh_ip.is_some()
        && provider.assigned_mesh_port.is_some()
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
) -> Result<Vec<ProviderModelRef>, ProviderReconcileError> {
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
) -> Result<Vec<PersistedLiteLlmModel>, ProviderReconcileError> {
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

fn build_desired_payloads(
    agent_name: &str,
    provider: &StoredProvider,
    model_refs: &[ProviderModelRef],
) -> Result<Vec<LiteLlmModelPayload>, ProviderReconcileError> {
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
        .map_err(ProviderReconcileError::PayloadBuild)
}

fn determine_action(
    provider: &StoredProvider,
    litellm_models: &[PersistedLiteLlmModel],
    model_refs: &[ProviderModelRef],
    agent_name: &str,
) -> Result<ProviderReconcileAction, ProviderReconcileError> {
    if !should_have_litellm_models(provider) {
        return Ok(if litellm_models.is_empty() {
            ProviderReconcileAction::NoOp
        } else {
            ProviderReconcileAction::Delete
        });
    }

    let desired_payloads = build_desired_payloads(agent_name, provider, model_refs)?;
    let params_stale = provider_config_changed_since_litellm_sync(provider, litellm_models);
    let all_models_registered = litellm_models.len() == desired_payloads.len()
        && desired_payloads.iter().all(|payload| {
            litellm_models
                .iter()
                .any(|row| row.published_model_name == payload.model_name)
        });

    if litellm_models.is_empty() {
        Ok(ProviderReconcileAction::Create)
    } else if params_stale || !all_models_registered {
        Ok(ProviderReconcileAction::DeleteRecreate)
    } else {
        Ok(ProviderReconcileAction::NoOp)
    }
}

fn reconcile_provider(
    conn: &Connection,
    litellm: &dyn ReconcilerLiteLlm,
    agent_name: &str,
    provider: &StoredProvider,
    now: &str,
) -> Result<ProviderReconcileAction, ProviderReconcileError> {
    let model_refs = load_provider_model_refs(conn, provider.id)?;
    let litellm_models = load_persisted_litellm_models(conn, provider.id)?;
    let action = determine_action(provider, &litellm_models, &model_refs, agent_name)?;

    match action {
        ProviderReconcileAction::NoOp => Ok(action),
        ProviderReconcileAction::Delete => {
            delete_all_litellm_models(litellm, conn, provider.id, &litellm_models)?;
            Ok(action)
        }
        ProviderReconcileAction::Create => {
            create_missing_litellm_models(
                conn,
                litellm,
                agent_name,
                provider,
                &model_refs,
                &litellm_models,
                now,
            )?;
            Ok(action)
        }
        ProviderReconcileAction::DeleteRecreate => {
            delete_all_litellm_models(litellm, conn, provider.id, &litellm_models)?;
            create_all_litellm_models(conn, litellm, agent_name, provider, &model_refs, now)?;
            Ok(action)
        }
    }
}

fn persist_reconciliation_state(
    conn: &Connection,
    status: &str,
    last_success_at: Option<&str>,
    last_error: Option<&str>,
    now: &str,
) -> Result<(), ReconciliationError> {
    conn.execute(
        "INSERT INTO reconciliation_state (status, last_success_at, last_error, updated_at)
         VALUES (?1, ?2, ?3, ?4)",
        params![status, last_success_at, last_error, now],
    )?;
    Ok(())
}

fn delete_all_litellm_models(
    litellm: &dyn ReconcilerLiteLlm,
    conn: &Connection,
    provider_id: i64,
    _litellm_models: &[PersistedLiteLlmModel],
) -> Result<(), ProviderReconcileError> {
    remove_litellm_models_for_provider(conn, provider_id, litellm)
        .map_err(|err| match err {
            ModelRemovalError::Sqlite(err) => ProviderReconcileError::Sqlite(err),
            ModelRemovalError::LiteLlm(err) => ProviderReconcileError::LiteLlmDelete(err),
        })
        .map(|_| ())
}

fn clear_persisted_litellm_models_for_created(
    conn: &Connection,
    created_models: &[CreatedLiteLlmModel],
) -> Result<(), ProviderReconcileError> {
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
) -> Result<(), ProviderReconcileError> {
    let _ = rollback_provider_registration(rollback_context, created_models, trigger, now);
    clear_persisted_litellm_models_for_created(conn, created_models)?;
    Ok(())
}

fn create_missing_litellm_models(
    conn: &Connection,
    litellm: &dyn ReconcilerLiteLlm,
    agent_name: &str,
    provider: &StoredProvider,
    model_refs: &[ProviderModelRef],
    existing: &[PersistedLiteLlmModel],
    now: &str,
) -> Result<(), ProviderReconcileError> {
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
                    return Err(ProviderReconcileError::Rollback(RollbackError::Persistence(err)));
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
                return Err(ProviderReconcileError::LiteLlmCreate(err));
            }
        }
    }

    Ok(())
}

fn create_all_litellm_models(
    conn: &Connection,
    litellm: &dyn ReconcilerLiteLlm,
    agent_name: &str,
    provider: &StoredProvider,
    model_refs: &[ProviderModelRef],
    now: &str,
) -> Result<(), ProviderReconcileError> {
    create_missing_litellm_models(conn, litellm, agent_name, provider, model_refs, &[], now)
}


#[cfg(test)]
mod tests;
