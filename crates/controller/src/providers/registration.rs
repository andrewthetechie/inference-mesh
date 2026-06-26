//! Persist activated provider registration runtime state.

use std::fmt;

use common::{ActivatedProvider, ProviderActivationStatus};
use rusqlite::{params, Connection, Error as RusqliteError, OptionalExtension, Transaction};

const RUNTIME_ACTIVE: &str = "active";
const RUNTIME_INACTIVE: &str = "inactive";
const RUNTIME_UNAVAILABLE: &str = "unavailable";
const HEALTH_HEALTHY: &str = "healthy";
const HEALTH_UNHEALTHY: &str = "unhealthy";

/// Per-provider model row identity for later LiteLLM create/delete correlation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisteredProviderModelRef {
    pub model: String,
    pub provider_model_id: i64,
}

/// Outcome of persisting one Provider from a registration batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisteredProviderState {
    pub provider_name: String,
    pub provider_id: Option<i64>,
    /// `true` when activation succeeded and reported health is healthy.
    pub available: bool,
    pub error: Option<PerProviderRegistrationError>,
    pub models: Vec<RegisteredProviderModelRef>,
}

/// Per-provider registration rejection (embedded in batch results).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PerProviderRegistrationError {
    ProviderNotFound { provider_name: String },
    MeshPortMismatch { provider_name: String },
}

/// Registration persistence error for batch-level failures.
#[derive(Debug)]
pub enum ProviderRegistrationError {
    AgentNameNotFound,
    Sqlite(RusqliteError),
}

impl fmt::Display for ProviderRegistrationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProviderRegistrationError::AgentNameNotFound => write!(f, "agent name not found"),
            ProviderRegistrationError::Sqlite(err) => write!(f, "database error: {err}"),
        }
    }
}

impl fmt::Display for PerProviderRegistrationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PerProviderRegistrationError::ProviderNotFound { provider_name } => {
                write!(f, "provider not found: {provider_name}")
            }
            PerProviderRegistrationError::MeshPortMismatch { provider_name } => {
                write!(f, "mesh port mismatch for provider {provider_name}")
            }
        }
    }
}

impl std::error::Error for ProviderRegistrationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ProviderRegistrationError::Sqlite(err) => Some(err),
            _ => None,
        }
    }
}

impl From<RusqliteError> for ProviderRegistrationError {
    fn from(err: RusqliteError) -> Self {
        ProviderRegistrationError::Sqlite(err)
    }
}

struct KnownProvider {
    id: i64,
    assigned_mesh_port: Option<u16>,
    desired_active: bool,
}

/// Batch-level registration plan mismatch (HTTP 409).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegistrationPlanMismatch {
    ProviderNotFound { provider_name: String },
    MeshPortMismatch { provider_name: String },
}

impl fmt::Display for RegistrationPlanMismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RegistrationPlanMismatch::ProviderNotFound { provider_name } => {
                write!(f, "provider not found in plan: {provider_name}")
            }
            RegistrationPlanMismatch::MeshPortMismatch { provider_name } => {
                write!(f, "mesh port mismatch for provider: {provider_name}")
            }
        }
    }
}

/// Registration persistence and plan validation for the HTTP handler.
pub struct ProviderRegistrationService<'conn> {
    conn: &'conn Connection,
}

impl<'conn> ProviderRegistrationService<'conn> {
    pub fn new(conn: &'conn Connection) -> Self {
        Self { conn }
    }

    /// Validate every activated provider against desired state before any writes.
    pub fn validate_registration_plan(
        &self,
        agent_name: &str,
        providers: &[ActivatedProvider],
    ) -> Result<(), RegistrationPlanMismatch> {
        let agent_id = resolve_agent_id(self.conn, agent_name).map_err(|err| match err {
            ProviderRegistrationError::AgentNameNotFound => RegistrationPlanMismatch::ProviderNotFound {
                provider_name: agent_name.to_owned(),
            },
            _ => RegistrationPlanMismatch::ProviderNotFound {
                provider_name: providers
                    .first()
                    .map(|p| p.provider_name.clone())
                    .unwrap_or_default(),
            },
        })?;

        for provider in providers {
            let known = load_known_provider_readonly(self.conn, agent_id, &provider.provider_name)
                .map_err(|_| RegistrationPlanMismatch::ProviderNotFound {
                    provider_name: provider.provider_name.clone(),
                })?;

            let Some(known) = known else {
                return Err(RegistrationPlanMismatch::ProviderNotFound {
                    provider_name: provider.provider_name.clone(),
                });
            };

            if !known.desired_active {
                return Err(RegistrationPlanMismatch::ProviderNotFound {
                    provider_name: provider.provider_name.clone(),
                });
            }

            if known.assigned_mesh_port != Some(provider.mesh_port) {
                return Err(RegistrationPlanMismatch::MeshPortMismatch {
                    provider_name: provider.provider_name.clone(),
                });
            }
        }

        Ok(())
    }

    /// Persist activated provider runtime state.
    pub fn persist_registration(
        &self,
        agent_name: &str,
        mesh_ip: &str,
        providers: &[ActivatedProvider],
        now: &str,
    ) -> Result<Vec<RegisteredProviderState>, ProviderRegistrationError> {
        persist_registration(self.conn, agent_name, mesh_ip, providers, now)
    }

    /// Mark a provider unavailable after LiteLLM model registration fails.
    pub fn mark_litellm_registration_failed(
        &self,
        provider_id: i64,
        error_message: &str,
        now: &str,
    ) -> Result<(), ProviderRegistrationError> {
        self.conn.execute(
            "UPDATE providers SET
                runtime_status = ?1,
                health_status = ?2,
                activation_error = ?3,
                updated_at = ?4
             WHERE id = ?5",
            params![
                RUNTIME_UNAVAILABLE,
                HEALTH_UNHEALTHY,
                error_message,
                now,
                provider_id,
            ],
        )?;
        Ok(())
    }

    /// Store a LiteLLM model identity row after successful `/model/new`.
    pub fn persist_litellm_model(
        &self,
        provider_model_id: i64,
        published_model_name: &str,
        litellm_model_id: &str,
        now: &str,
    ) -> Result<(), ProviderRegistrationError> {
        persist_litellm_model(
            self.conn,
            provider_model_id,
            published_model_name,
            litellm_model_id,
            now,
        )
    }

    /// Mark providers offline after graceful deregister and clear persisted LiteLLM rows.
    ///
    /// Active providers become inactive; unavailable providers stay unavailable.
    /// Provider rows, credentials, declared models, and mesh port assignments are preserved.
    pub fn persist_agent_deregister(
        &self,
        agent_id: i64,
        now: &str,
    ) -> Result<(), ProviderRegistrationError> {
        let tx = self.conn.unchecked_transaction()?;

        tx.execute(
            "UPDATE providers SET runtime_status = ?1, updated_at = ?2
             WHERE agent_id = ?3 AND runtime_status = ?4",
            params![RUNTIME_INACTIVE, now, agent_id, RUNTIME_ACTIVE],
        )?;

        tx.execute(
            "DELETE FROM litellm_models
             WHERE provider_model_id IN (
                SELECT pm.id
                FROM provider_models pm
                INNER JOIN providers p ON p.id = pm.provider_id
                WHERE p.agent_id = ?1
             )",
            [agent_id],
        )?;

        tx.commit()?;
        Ok(())
    }

    /// Mark active providers unavailable after heartbeat timeout and clear persisted LiteLLM rows.
    ///
    /// Inactive and already-unavailable providers are unchanged. Agent, token, provider,
    /// credential, declared model, and mesh port rows are preserved.
    pub fn persist_agent_offline(
        &self,
        agent_id: i64,
        now: &str,
    ) -> Result<(), ProviderRegistrationError> {
        let tx = self.conn.unchecked_transaction()?;

        tx.execute(
            "UPDATE providers SET runtime_status = ?1, health_status = ?2, updated_at = ?3
             WHERE agent_id = ?4 AND runtime_status = ?5",
            params![
                RUNTIME_UNAVAILABLE,
                HEALTH_UNHEALTHY,
                now,
                agent_id,
                RUNTIME_ACTIVE,
            ],
        )?;

        tx.execute(
            "DELETE FROM litellm_models
             WHERE provider_model_id IN (
                SELECT pm.id
                FROM provider_models pm
                INNER JOIN providers p ON p.id = pm.provider_id
                WHERE p.agent_id = ?1
             )",
            [agent_id],
        )?;

        tx.commit()?;
        Ok(())
    }
}

fn load_known_provider_readonly(
    conn: &Connection,
    agent_id: i64,
    provider_name: &str,
) -> Result<Option<KnownProvider>, ProviderRegistrationError> {
    conn.query_row(
        "SELECT id, assigned_mesh_port, desired_active
         FROM providers
         WHERE agent_id = ?1 AND name = ?2",
        params![agent_id, provider_name],
        |row| {
            let desired_active: i64 = row.get(2)?;
            Ok(KnownProvider {
                id: row.get(0)?,
                assigned_mesh_port: row.get::<_, Option<i64>>(1)?.map(|p| p as u16),
                desired_active: desired_active != 0,
            })
        },
    )
    .optional()
    .map_err(ProviderRegistrationError::from)
}

/// Persist activated Providers for `agent_name`, processing each entry independently.
///
/// Returns `AgentNameNotFound` when the Agent row does not exist. Per-provider
/// `provider_not_found` and `mesh_port_mismatch` outcomes are returned in the
/// result vector without preventing sibling Providers from persisting.
pub fn persist_registration(
    conn: &Connection,
    agent_name: &str,
    mesh_ip: &str,
    providers: &[ActivatedProvider],
    now: &str,
) -> Result<Vec<RegisteredProviderState>, ProviderRegistrationError> {
    let agent_id = resolve_agent_id(conn, agent_name)?;
    let tx = conn.unchecked_transaction()?;
    let mut results = Vec::with_capacity(providers.len());

    for provider in providers {
        results.push(persist_one_provider(&tx, agent_id, mesh_ip, provider, now)?);
    }

    tx.commit()?;
    Ok(results)
}

/// Store or update a LiteLLM model identity row for a declared provider model.
///
/// Intended for the registration HTTP handler after successful `/model/new` calls.
pub fn persist_litellm_model(
    conn: &Connection,
    provider_model_id: i64,
    published_model_name: &str,
    litellm_model_id: &str,
    now: &str,
) -> Result<(), ProviderRegistrationError> {
    conn.execute(
        "INSERT INTO litellm_models (
            provider_model_id, published_model_name, litellm_model_id, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?4)
         ON CONFLICT(published_model_name) DO UPDATE SET
            provider_model_id = excluded.provider_model_id,
            litellm_model_id = excluded.litellm_model_id,
            updated_at = excluded.updated_at",
        params![
            provider_model_id,
            published_model_name,
            litellm_model_id,
            now,
        ],
    )?;
    Ok(())
}

fn resolve_agent_id(conn: &Connection, agent_name: &str) -> Result<i64, ProviderRegistrationError> {
    conn.query_row(
        "SELECT id FROM agents WHERE agent_name = ?1",
        [agent_name],
        |row| row.get(0),
    )
    .map_err(|err| match err {
        RusqliteError::QueryReturnedNoRows => ProviderRegistrationError::AgentNameNotFound,
        other => ProviderRegistrationError::from(other),
    })
}

fn persist_one_provider(
    tx: &Transaction<'_>,
    agent_id: i64,
    mesh_ip: &str,
    provider: &ActivatedProvider,
    now: &str,
) -> Result<RegisteredProviderState, ProviderRegistrationError> {
    let known = load_known_provider(tx, agent_id, &provider.provider_name)?;

    let Some(known) = known else {
        return Ok(rejected(
            &provider.provider_name,
            PerProviderRegistrationError::ProviderNotFound {
                provider_name: provider.provider_name.clone(),
            },
        ));
    };

    if !known.desired_active {
        return Ok(rejected(
            &provider.provider_name,
            PerProviderRegistrationError::ProviderNotFound {
                provider_name: provider.provider_name.clone(),
            },
        ));
    }

    if known.assigned_mesh_port != Some(provider.mesh_port) {
        return Ok(rejected(
            &provider.provider_name,
            PerProviderRegistrationError::MeshPortMismatch {
                provider_name: provider.provider_name.clone(),
            },
        ));
    }

    let (runtime_status, health_status, activation_error, available) =
        runtime_fields(provider);

    tx.execute(
        "UPDATE providers SET
            mesh_ip = ?1,
            runtime_status = ?2,
            health_status = ?3,
            activation_error = ?4,
            last_registered_at = ?5,
            updated_at = ?5
         WHERE id = ?6",
        params![
            mesh_ip,
            runtime_status,
            health_status,
            activation_error,
            now,
            known.id,
        ],
    )?;

    let models = load_provider_models(tx, known.id)?;

    Ok(RegisteredProviderState {
        provider_name: provider.provider_name.clone(),
        provider_id: Some(known.id),
        available,
        error: None,
        models,
    })
}

fn rejected(
    provider_name: &str,
    error: PerProviderRegistrationError,
) -> RegisteredProviderState {
    RegisteredProviderState {
        provider_name: provider_name.to_owned(),
        provider_id: None,
        available: false,
        error: Some(error),
        models: Vec::new(),
    }
}

fn runtime_fields(
    provider: &ActivatedProvider,
) -> (&'static str, &'static str, Option<String>, bool) {
    match provider.activation_status {
        ProviderActivationStatus::ActivationFailed => (
            RUNTIME_UNAVAILABLE,
            HEALTH_UNHEALTHY,
            activation_error_message(provider, "activation failed"),
            false,
        ),
        ProviderActivationStatus::Inactive => (
            RUNTIME_UNAVAILABLE,
            HEALTH_UNHEALTHY,
            activation_error_message(provider, "inactive"),
            false,
        ),
        ProviderActivationStatus::Active if provider.health.healthy => (
            RUNTIME_ACTIVE,
            HEALTH_HEALTHY,
            None,
            true,
        ),
        ProviderActivationStatus::Active => (
            RUNTIME_UNAVAILABLE,
            HEALTH_UNHEALTHY,
            activation_error_message(provider, "unhealthy"),
            false,
        ),
    }
}

fn activation_error_message(provider: &ActivatedProvider, fallback: &str) -> Option<String> {
    provider
        .health
        .status_message
        .clone()
        .or_else(|| Some(fallback.to_owned()))
}

fn load_known_provider(
    tx: &Transaction<'_>,
    agent_id: i64,
    provider_name: &str,
) -> Result<Option<KnownProvider>, ProviderRegistrationError> {
    tx.query_row(
        "SELECT id, assigned_mesh_port, desired_active
         FROM providers
         WHERE agent_id = ?1 AND name = ?2",
        params![agent_id, provider_name],
        |row| {
            let desired_active: i64 = row.get(2)?;
            Ok(KnownProvider {
                id: row.get(0)?,
                assigned_mesh_port: row.get::<_, Option<i64>>(1)?.map(|p| p as u16),
                desired_active: desired_active != 0,
            })
        },
    )
    .optional()
    .map_err(ProviderRegistrationError::from)
}

fn load_provider_models(
    tx: &Transaction<'_>,
    provider_id: i64,
) -> Result<Vec<RegisteredProviderModelRef>, ProviderRegistrationError> {
    let mut stmt = tx.prepare(
        "SELECT id, model FROM provider_models WHERE provider_id = ?1 ORDER BY model ASC",
    )?;
    let models = stmt
        .query_map([provider_id], |row| {
            Ok(RegisteredProviderModelRef {
                provider_model_id: row.get(0)?,
                model: row.get(1)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(models)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::repo::ProviderRepo;
    use crate::testutil::TestDb;
    use common::{
        ProviderActivationStatus, ProviderDesiredConfig, ProviderHealth,
    };
    use rusqlite::params;

    fn now() -> String {
        "2026-06-24T12:00:00.000000Z".to_string()
    }

    fn desired_config(name: &str, models: Vec<&str>) -> ProviderDesiredConfig {
        ProviderDesiredConfig::try_new(
            name.to_string(),
            "http://10.0.0.2:11434".to_string(),
            "openai".to_string(),
            models.into_iter().map(str::to_string).collect(),
            Some("http://10.0.0.2:11434/health".to_string()),
            Some("sk-secret".to_string()),
            Some(21_001),
        )
        .expect("valid provider config")
    }

    fn activated(
        name: &str,
        mesh_port: u16,
        models: Vec<&str>,
        healthy: bool,
        status: ProviderActivationStatus,
        status_message: Option<&str>,
    ) -> ActivatedProvider {
        ActivatedProvider::try_new(
            name.to_string(),
            mesh_port,
            "openai".to_string(),
            models.into_iter().map(str::to_string).collect(),
            ProviderHealth {
                healthy,
                status_message: status_message.map(str::to_string),
            },
            status,
        )
        .expect("valid activated provider")
    }

    fn seed_provider_with_port(
        db: &TestDb,
        agent_id: i64,
        name: &str,
        assigned_mesh_port: i64,
        desired_active: bool,
        base_url: &str,
    ) -> i64 {
        let conn = db.connection();
        conn.execute(
            "INSERT INTO providers (
                agent_id, name, base_url, litellm_adapter, api_key, assigned_mesh_port,
                desired_active, runtime_status, health_status, created_at, updated_at
            ) VALUES (?1, ?2, ?3, 'openai', 'sk-old', ?4, ?5, 'inactive', 'unknown', ?6, ?6)",
            params![
                agent_id,
                name,
                base_url,
                assigned_mesh_port,
                i64::from(desired_active),
                now(),
            ],
        )
        .expect("seed provider");
        let provider_id = conn.last_insert_rowid();
        for model in ["llama3", "mistral"] {
            conn.execute(
                "INSERT INTO provider_models (provider_id, model) VALUES (?1, ?2)",
                params![provider_id, model],
            )
            .expect("seed model");
        }
        provider_id
    }

    fn load_provider_row(db: &TestDb, provider_id: i64) -> (String, String, Option<String>, Option<String>, String, String) {
        db.connection()
            .query_row(
                "SELECT base_url, litellm_adapter, mesh_ip, activation_error,
                        runtime_status, health_status
                 FROM providers WHERE id = ?1",
                [provider_id],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                    ))
                },
            )
            .expect("provider row")
    }

    #[test]
    fn successful_active_healthy_registration_persists_runtime_state() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        let provider_id = seed_provider_with_port(&db, agent_id, "ollama", 21_010, true, "http://desired:11434");

        let results = persist_registration(
            db.connection(),
            "alice-workstation",
            "100.64.0.5",
            &[activated("ollama", 21_010, vec!["llama3"], true, ProviderActivationStatus::Active, None)],
            &now(),
        )
        .expect("persist");

        assert_eq!(results.len(), 1);
        assert!(results[0].error.is_none());
        assert!(results[0].available);
        assert_eq!(results[0].provider_id, Some(provider_id));
        assert_eq!(results[0].models.len(), 2);

        let (base_url, adapter, mesh_ip, activation_error, runtime_status, health_status) =
            load_provider_row(&db, provider_id);
        assert_eq!(base_url, "http://desired:11434");
        assert_eq!(adapter, "openai");
        assert_eq!(mesh_ip.as_deref(), Some("100.64.0.5"));
        assert!(activation_error.is_none());
        assert_eq!(runtime_status, RUNTIME_ACTIVE);
        assert_eq!(health_status, HEALTH_HEALTHY);
    }

    #[test]
    fn activation_failed_persists_unavailable_state_and_error() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        let provider_id = seed_provider_with_port(&db, agent_id, "ollama", 21_010, true, "http://desired:11434");

        let results = persist_registration(
            db.connection(),
            "alice-workstation",
            "100.64.0.5",
            &[activated(
                "ollama",
                21_010,
                vec!["llama3"],
                false,
                ProviderActivationStatus::ActivationFailed,
                Some("bind EADDRINUSE"),
            )],
            &now(),
        )
        .expect("persist");

        assert!(!results[0].available);
        let (_, _, _, activation_error, runtime_status, health_status) =
            load_provider_row(&db, provider_id);
        assert_eq!(runtime_status, RUNTIME_UNAVAILABLE);
        assert_eq!(health_status, HEALTH_UNHEALTHY);
        assert_eq!(activation_error.as_deref(), Some("bind EADDRINUSE"));

        let assigned: i64 = db
            .connection()
            .query_row(
                "SELECT assigned_mesh_port FROM providers WHERE id = ?1",
                [provider_id],
                |row| row.get(0),
            )
            .expect("assigned port");
        assert_eq!(assigned, 21_010);
    }

    #[test]
    fn active_unhealthy_persists_unavailable_without_litellm_availability() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        let provider_id = seed_provider_with_port(&db, agent_id, "ollama", 21_010, true, "http://desired:11434");

        let results = persist_registration(
            db.connection(),
            "alice-workstation",
            "100.64.0.5",
            &[activated(
                "ollama",
                21_010,
                vec!["llama3"],
                false,
                ProviderActivationStatus::Active,
                Some("connection refused"),
            )],
            &now(),
        )
        .expect("persist");

        assert!(!results[0].available);
        let (_, _, _, activation_error, runtime_status, health_status) =
            load_provider_row(&db, provider_id);
        assert_eq!(runtime_status, RUNTIME_UNAVAILABLE);
        assert_eq!(health_status, HEALTH_UNHEALTHY);
        assert_eq!(activation_error.as_deref(), Some("connection refused"));
    }

    #[test]
    fn unknown_provider_returns_provider_not_found_without_blocking_sibling() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        seed_provider_with_port(&db, agent_id, "ollama", 21_010, true, "http://desired:11434");
        seed_provider_with_port(&db, agent_id, "vllm", 21_011, true, "http://desired:8000");

        let results = persist_registration(
            db.connection(),
            "alice-workstation",
            "100.64.0.5",
            &[
                activated("ollama", 21_010, vec!["llama3"], true, ProviderActivationStatus::Active, None),
                activated("missing", 21_012, vec!["llama3"], true, ProviderActivationStatus::Active, None),
                activated("vllm", 21_011, vec!["llama3"], true, ProviderActivationStatus::Active, None),
            ],
            &now(),
        )
        .expect("persist");

        assert_eq!(results.len(), 3);
        assert!(results[0].error.is_none());
        assert!(matches!(
            &results[1].error,
            Some(PerProviderRegistrationError::ProviderNotFound { provider_name }) if provider_name == "missing"
        ));
        assert!(results[2].error.is_none());
    }

    #[test]
    fn mesh_port_mismatch_rejects_provider_without_blocking_sibling() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        seed_provider_with_port(&db, agent_id, "ollama", 21_010, true, "http://desired:11434");
        seed_provider_with_port(&db, agent_id, "vllm", 21_011, true, "http://desired:8000");

        let results = persist_registration(
            db.connection(),
            "alice-workstation",
            "100.64.0.5",
            &[
                activated("ollama", 21_099, vec!["llama3"], true, ProviderActivationStatus::Active, None),
                activated("vllm", 21_011, vec!["llama3"], true, ProviderActivationStatus::Active, None),
            ],
            &now(),
        )
        .expect("persist");

        assert!(matches!(
            &results[0].error,
            Some(PerProviderRegistrationError::MeshPortMismatch { provider_name }) if provider_name == "ollama"
        ));
        assert!(results[1].error.is_none());
    }

    #[test]
    fn inactive_desired_provider_is_treated_as_not_found() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        seed_provider_with_port(&db, agent_id, "ollama", 21_010, false, "http://desired:11434");

        let results = persist_registration(
            db.connection(),
            "alice-workstation",
            "100.64.0.5",
            &[activated("ollama", 21_010, vec!["llama3"], true, ProviderActivationStatus::Active, None)],
            &now(),
        )
        .expect("persist");

        assert!(matches!(
            &results[0].error,
            Some(PerProviderRegistrationError::ProviderNotFound { provider_name }) if provider_name == "ollama"
        ));
    }

    #[test]
    fn unknown_agent_returns_agent_name_not_found() {
        let db = TestDb::new();
        let err = persist_registration(
            db.connection(),
            "missing-agent",
            "100.64.0.5",
            &[activated("ollama", 21_010, vec!["llama3"], true, ProviderActivationStatus::Active, None)],
            &now(),
        )
        .expect_err("missing agent");
        assert!(matches!(err, ProviderRegistrationError::AgentNameNotFound));
    }

    #[test]
    fn repeated_registration_is_idempotent() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        let provider_id = seed_provider_with_port(&db, agent_id, "ollama", 21_010, true, "http://desired:11434");

        let providers = [activated(
            "ollama",
            21_010,
            vec!["llama3"],
            true,
            ProviderActivationStatus::Active,
            None,
        )];

        let first = persist_registration(
            db.connection(),
            "alice-workstation",
            "100.64.0.5",
            &providers,
            &now(),
        )
        .expect("first");
        let second = persist_registration(
            db.connection(),
            "alice-workstation",
            "100.64.0.5",
            &providers,
            &now(),
        )
        .expect("second");

        assert_eq!(first, second);
        let (_, _, mesh_ip, activation_error, runtime_status, health_status) =
            load_provider_row(&db, provider_id);
        assert_eq!(mesh_ip.as_deref(), Some("100.64.0.5"));
        assert!(activation_error.is_none());
        assert_eq!(runtime_status, RUNTIME_ACTIVE);
        assert_eq!(health_status, HEALTH_HEALTHY);
    }

    #[test]
    fn mesh_ip_updates_on_retry_with_new_address() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        let provider_id = seed_provider_with_port(&db, agent_id, "ollama", 21_010, true, "http://desired:11434");

        persist_registration(
            db.connection(),
            "alice-workstation",
            "100.64.0.5",
            &[activated("ollama", 21_010, vec!["llama3"], true, ProviderActivationStatus::Active, None)],
            &now(),
        )
        .expect("first");

        persist_registration(
            db.connection(),
            "alice-workstation",
            "100.64.0.9",
            &[activated("ollama", 21_010, vec!["llama3"], true, ProviderActivationStatus::Active, None)],
            &now(),
        )
        .expect("second");

        let (_, _, mesh_ip, _, _, _) = load_provider_row(&db, provider_id);
        assert_eq!(mesh_ip.as_deref(), Some("100.64.0.9"));
    }

    #[test]
    fn desired_state_fields_are_preserved() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        db.seed_agent("alice-workstation", operator_id);

        ProviderRepo::new(db.connection())
            .upsert_desired_providers(
                "alice-workstation",
                &[desired_config("ollama", vec!["llama3", "mistral"])],
                &now(),
            )
            .expect("desired state");

        let conn = db.connection();
        conn.execute(
            "UPDATE providers SET assigned_mesh_port = 21_010 WHERE agent_id = (
                SELECT id FROM agents WHERE agent_name = 'alice-workstation'
            )",
            [],
        )
        .expect("assign port");

        persist_registration(
            conn,
            "alice-workstation",
            "100.64.0.5",
            &[activated("ollama", 21_010, vec!["llama3"], true, ProviderActivationStatus::Active, None)],
            &now(),
        )
        .expect("persist");

        let stored = ProviderRepo::new(conn)
            .list_desired_providers("alice-workstation")
            .expect("list");
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].base_url, "http://10.0.0.2:11434");
        assert_eq!(stored[0].models, vec!["llama3", "mistral"]);
        assert_eq!(stored[0].api_key.as_deref(), Some("sk-secret"));
        assert_eq!(stored[0].assigned_mesh_port, Some(21_010));
    }

    #[test]
    fn persist_litellm_model_inserts_and_upserts() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        let provider_id = seed_provider_with_port(&db, agent_id, "ollama", 21_010, true, "http://desired:11434");
        let provider_model_id: i64 = db
            .connection()
            .query_row(
                "SELECT id FROM provider_models WHERE provider_id = ?1 AND model = 'llama3'",
                [provider_id],
                |row| row.get(0),
            )
            .expect("provider model");

        persist_litellm_model(
            db.connection(),
            provider_model_id,
            "alice-workstation/ollama/llama3",
            "litellm-id-1",
            &now(),
        )
        .expect("insert");

        persist_litellm_model(
            db.connection(),
            provider_model_id,
            "alice-workstation/ollama/llama3",
            "litellm-id-2",
            &now(),
        )
        .expect("upsert");

        let litellm_id: String = db
            .connection()
            .query_row(
                "SELECT litellm_model_id FROM litellm_models WHERE published_model_name = ?1",
                ["alice-workstation/ollama/llama3"],
                |row| row.get(0),
            )
            .expect("litellm row");
        assert_eq!(litellm_id, "litellm-id-2");
    }
}
