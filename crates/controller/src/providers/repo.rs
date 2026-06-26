//! SQLite repository for provider desired-state persistence.

use std::fmt;

use common::{validate_unique_models, ProviderDesiredConfig};
use rusqlite::{params, Connection, Error as RusqliteError, OptionalExtension, Transaction};

const DEFAULT_RUNTIME_STATUS: &str = "inactive";
const DEFAULT_HEALTH_STATUS: &str = "unknown";

/// Provider row including declared models loaded from `provider_models`.
#[derive(Clone, PartialEq, Eq)]
pub struct StoredProvider {
    pub id: i64,
    pub agent_id: i64,
    pub provider_name: String,
    pub base_url: String,
    pub litellm_adapter: String,
    pub health_url: Option<String>,
    pub api_key: Option<String>,
    pub pinned_mesh_port: Option<u16>,
    pub assigned_mesh_port: Option<u16>,
    pub desired_active: bool,
    pub runtime_status: String,
    pub health_status: String,
    pub mesh_ip: Option<String>,
    pub activation_error: Option<String>,
    pub last_registered_at: Option<String>,
    pub last_heartbeat_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub models: Vec<String>,
}

impl fmt::Debug for StoredProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredProvider")
            .field("id", &self.id)
            .field("agent_id", &self.agent_id)
            .field("provider_name", &self.provider_name)
            .field("base_url", &self.base_url)
            .field("litellm_adapter", &self.litellm_adapter)
            .field("health_url", &self.health_url)
            .field(
                "api_key",
                &self.api_key.as_ref().map(|_| "<redacted>"),
            )
            .field("pinned_mesh_port", &self.pinned_mesh_port)
            .field("assigned_mesh_port", &self.assigned_mesh_port)
            .field("desired_active", &self.desired_active)
            .field("runtime_status", &self.runtime_status)
            .field("health_status", &self.health_status)
            .field("mesh_ip", &self.mesh_ip)
            .field("activation_error", &self.activation_error)
            .field("last_registered_at", &self.last_registered_at)
            .field("last_heartbeat_at", &self.last_heartbeat_at)
            .field("created_at", &self.created_at)
            .field("updated_at", &self.updated_at)
            .field("models", &self.models)
            .finish()
    }
}

impl StoredProvider {
    /// Status-safe view without raw credentials (for later HTTP use).
    pub fn status_view(&self) -> StoredProviderStatus {
        StoredProviderStatus {
            id: self.id,
            agent_id: self.agent_id,
            provider_name: self.provider_name.clone(),
            base_url: self.base_url.clone(),
            litellm_adapter: self.litellm_adapter.clone(),
            health_url: self.health_url.clone(),
            pinned_mesh_port: self.pinned_mesh_port,
            assigned_mesh_port: self.assigned_mesh_port,
            desired_active: self.desired_active,
            runtime_status: self.runtime_status.clone(),
            health_status: self.health_status.clone(),
            mesh_ip: self.mesh_ip.clone(),
            activation_error: self.activation_error.clone(),
            last_registered_at: self.last_registered_at.clone(),
            last_heartbeat_at: self.last_heartbeat_at.clone(),
            created_at: self.created_at.clone(),
            updated_at: self.updated_at.clone(),
            models: self.models.clone(),
            api_key_configured: self.api_key.is_some(),
        }
    }
}

/// Provider row without raw API key material.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredProviderStatus {
    pub id: i64,
    pub agent_id: i64,
    pub provider_name: String,
    pub base_url: String,
    pub litellm_adapter: String,
    pub health_url: Option<String>,
    pub pinned_mesh_port: Option<u16>,
    pub assigned_mesh_port: Option<u16>,
    pub desired_active: bool,
    pub runtime_status: String,
    pub health_status: String,
    pub mesh_ip: Option<String>,
    pub activation_error: Option<String>,
    pub last_registered_at: Option<String>,
    pub last_heartbeat_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub models: Vec<String>,
    pub api_key_configured: bool,
}

/// LiteLLM model row linked to a provider (via provider_model).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderLitellmModel {
    pub published_model_name: String,
    pub litellm_model_id: String,
}

/// Result of upserting the complete desired provider set for an agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesiredProviderUpsertOutcome {
    pub providers: Vec<StoredProvider>,
    pub omitted_provider_ids: Vec<i64>,
}

/// Repository error for provider desired-state operations.
#[derive(Debug)]
pub enum ProviderRepoError {
    Sqlite(RusqliteError),
    AgentNameNotFound,
    ProviderNotFound,
    DuplicateModels { provider_name: String },
}

impl fmt::Display for ProviderRepoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProviderRepoError::Sqlite(err) => write!(f, "database error: {err}"),
            ProviderRepoError::AgentNameNotFound => write!(f, "agent name not found"),
            ProviderRepoError::ProviderNotFound => write!(f, "provider not found"),
            ProviderRepoError::DuplicateModels { provider_name } => {
                write!(f, "duplicate models for provider {provider_name}")
            }
        }
    }
}

impl std::error::Error for ProviderRepoError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ProviderRepoError::Sqlite(err) => Some(err),
            _ => None,
        }
    }
}

impl From<RusqliteError> for ProviderRepoError {
    fn from(err: RusqliteError) -> Self {
        ProviderRepoError::Sqlite(err)
    }
}

/// Provider desired-state persistence.
pub struct ProviderRepo<'conn> {
    conn: &'conn Connection,
}

impl<'conn> ProviderRepo<'conn> {
    pub fn new(conn: &'conn Connection) -> Self {
        Self { conn }
    }

    pub fn connection(&self) -> &'conn Connection {
        self.conn
    }

    fn resolve_agent_id(&self, agent_name: &str) -> Result<i64, ProviderRepoError> {
        self.conn
            .query_row(
                "SELECT id FROM agents WHERE agent_name = ?1",
                [agent_name],
                |row| row.get(0),
            )
            .map_err(|err| match err {
                RusqliteError::QueryReturnedNoRows => ProviderRepoError::AgentNameNotFound,
                other => ProviderRepoError::from(other),
            })
    }

    fn validate_models(provider: &ProviderDesiredConfig) -> Result<(), ProviderRepoError> {
        validate_unique_models(&provider.models).map_err(|_| ProviderRepoError::DuplicateModels {
            provider_name: provider.provider_name.clone(),
        })
    }

    fn map_provider_row(row: &rusqlite::Row<'_>) -> Result<StoredProvider, RusqliteError> {
        let desired_active: i64 = row.get(9)?;
        Ok(StoredProvider {
            id: row.get(0)?,
            agent_id: row.get(1)?,
            provider_name: row.get(2)?,
            base_url: row.get(3)?,
            litellm_adapter: row.get(4)?,
            health_url: row.get(5)?,
            api_key: row.get(6)?,
            pinned_mesh_port: row.get::<_, Option<i64>>(7)?.map(|p| p as u16),
            assigned_mesh_port: row.get::<_, Option<i64>>(8)?.map(|p| p as u16),
            desired_active: desired_active != 0,
            runtime_status: row.get(10)?,
            health_status: row.get(11)?,
            mesh_ip: row.get(12)?,
            activation_error: row.get(13)?,
            last_registered_at: row.get(14)?,
            last_heartbeat_at: row.get(15)?,
            created_at: row.get(16)?,
            updated_at: row.get(17)?,
            models: Vec::new(),
        })
    }

    fn load_models(
        conn: &Connection,
        provider_id: i64,
    ) -> Result<Vec<String>, ProviderRepoError> {
        let mut stmt = conn.prepare(
            "SELECT model FROM provider_models WHERE provider_id = ?1 ORDER BY model ASC",
        )?;
        let models = stmt
            .query_map([provider_id], |row| row.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(models)
    }

    fn list_for_agent_id(
        conn: &Connection,
        agent_id: i64,
    ) -> Result<Vec<StoredProvider>, ProviderRepoError> {
        let mut stmt = conn.prepare(
            "SELECT id, agent_id, name, base_url, litellm_adapter, health_url, api_key,
                    pinned_mesh_port, assigned_mesh_port, desired_active, runtime_status,
                    health_status, mesh_ip, activation_error, last_registered_at,
                    last_heartbeat_at, created_at, updated_at
             FROM providers
             WHERE agent_id = ?1
             ORDER BY name ASC",
        )?;
        let mut providers = stmt
            .query_map([agent_id], Self::map_provider_row)?
            .collect::<Result<Vec<_>, _>>()?;
        for provider in &mut providers {
            provider.models = Self::load_models(conn, provider.id)?;
        }
        Ok(providers)
    }

    fn replace_models(
        tx: &Transaction<'_>,
        provider_id: i64,
        models: &[String],
    ) -> Result<(), ProviderRepoError> {
        tx.execute(
            "DELETE FROM provider_models WHERE provider_id = ?1",
            [provider_id],
        )?;
        for model in models {
            tx.execute(
                "INSERT INTO provider_models (provider_id, model) VALUES (?1, ?2)",
                params![provider_id, model],
            )?;
        }
        Ok(())
    }

    fn upsert_active_provider(
        tx: &Transaction<'_>,
        agent_id: i64,
        provider: &ProviderDesiredConfig,
        now: &str,
    ) -> Result<i64, ProviderRepoError> {
        let existing_id: Option<i64> = tx
            .query_row(
                "SELECT id FROM providers WHERE agent_id = ?1 AND name = ?2",
                params![agent_id, provider.provider_name],
                |row| row.get(0),
            )
            .optional()?;

        let provider_id = if let Some(id) = existing_id {
            tx.execute(
                "UPDATE providers SET
                    base_url = ?1,
                    litellm_adapter = ?2,
                    health_url = ?3,
                    api_key = ?4,
                    pinned_mesh_port = ?5,
                    desired_active = 1,
                    updated_at = ?6
                 WHERE id = ?7",
                params![
                    provider.base_url,
                    provider.litellm_adapter,
                    provider.health_url,
                    provider.api_key,
                    provider.mesh_port.map(i64::from),
                    now,
                    id,
                ],
            )?;
            id
        } else {
            tx.execute(
                "INSERT INTO providers (
                    agent_id, name, base_url, litellm_adapter, health_url, api_key,
                    pinned_mesh_port, desired_active, runtime_status, health_status,
                    created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 1, ?8, ?9, ?10, ?10)",
                params![
                    agent_id,
                    provider.provider_name,
                    provider.base_url,
                    provider.litellm_adapter,
                    provider.health_url,
                    provider.api_key,
                    provider.mesh_port.map(i64::from),
                    DEFAULT_RUNTIME_STATUS,
                    DEFAULT_HEALTH_STATUS,
                    now,
                ],
            )?;
            tx.last_insert_rowid()
        };

        Self::replace_models(tx, provider_id, &provider.models)?;
        Ok(provider_id)
    }

    fn deactivate_omitted_providers(
        tx: &Transaction<'_>,
        agent_id: i64,
        desired_names: &[String],
        now: &str,
    ) -> Result<Vec<i64>, ProviderRepoError> {
        let existing: Vec<(i64, String)> = {
            let mut stmt = tx.prepare(
                "SELECT id, name FROM providers WHERE agent_id = ?1",
            )?;
            let rows = stmt
                .query_map([agent_id], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            rows
        };

        let mut omitted_provider_ids = Vec::new();
        for (provider_id, name) in existing {
            if desired_names.iter().any(|desired| desired == &name) {
                continue;
            }
            tx.execute(
                "UPDATE providers SET desired_active = 0, updated_at = ?1 WHERE id = ?2",
                params![now, provider_id],
            )?;
            omitted_provider_ids.push(provider_id);
        }
        Ok(omitted_provider_ids)
    }

    /// Upsert the complete desired provider set for a reserved agent name.
    ///
    /// Providers omitted from `providers` are marked inactive but not deleted.
    pub fn upsert_desired_providers(
        &self,
        agent_name: &str,
        providers: &[ProviderDesiredConfig],
        now: &str,
    ) -> Result<DesiredProviderUpsertOutcome, ProviderRepoError> {
        for provider in providers {
            Self::validate_models(provider)?;
        }

        let agent_id = self.resolve_agent_id(agent_name)?;
        let desired_names: Vec<String> = providers
            .iter()
            .map(|provider| provider.provider_name.clone())
            .collect();

        let tx = self.conn.unchecked_transaction()?;
        for provider in providers {
            Self::upsert_active_provider(&tx, agent_id, provider, now)?;
        }
        let omitted_provider_ids =
            Self::deactivate_omitted_providers(&tx, agent_id, &desired_names, now)?;
        tx.commit()?;

        Ok(DesiredProviderUpsertOutcome {
            providers: Self::list_for_agent_id(self.conn, agent_id)?,
            omitted_provider_ids,
        })
    }

    /// List active and inactive desired provider rows for an agent.
    pub fn list_desired_providers(
        &self,
        agent_name: &str,
    ) -> Result<Vec<StoredProvider>, ProviderRepoError> {
        let agent_id = self.resolve_agent_id(agent_name)?;
        Self::list_for_agent_id(self.conn, agent_id)
    }

    fn load_provider_by_agent_and_name(
        conn: &Connection,
        agent_id: i64,
        provider_name: &str,
    ) -> Result<Option<StoredProvider>, ProviderRepoError> {
        let mut stmt = conn.prepare(
            "SELECT id, agent_id, name, base_url, litellm_adapter, health_url, api_key,
                    pinned_mesh_port, assigned_mesh_port, desired_active, runtime_status,
                    health_status, mesh_ip, activation_error, last_registered_at,
                    last_heartbeat_at, created_at, updated_at
             FROM providers
             WHERE agent_id = ?1 AND name = ?2",
        )?;
        let mut provider = stmt
            .query_row(params![agent_id, provider_name], Self::map_provider_row)
            .optional()?;
        if let Some(provider) = provider.as_mut() {
            provider.models = Self::load_models(conn, provider.id)?;
        }
        Ok(provider)
    }

    /// Load one provider row for an agent by name.
    pub fn fetch_provider_by_agent_id(
        &self,
        agent_id: i64,
        provider_name: &str,
    ) -> Result<Option<StoredProvider>, ProviderRepoError> {
        Self::load_provider_by_agent_and_name(self.conn, agent_id, provider_name)
    }

    /// List LiteLLM model identifiers registered for `provider_id`.
    pub fn list_litellm_models_for_provider(
        &self,
        provider_id: i64,
    ) -> Result<Vec<ProviderLitellmModel>, ProviderRepoError> {
        let mut stmt = self.conn.prepare(
            "SELECT lm.published_model_name, lm.litellm_model_id
             FROM litellm_models lm
             INNER JOIN provider_models pm ON pm.id = lm.provider_model_id
             WHERE pm.provider_id = ?1
             ORDER BY lm.id",
        )?;

        let rows = stmt
            .query_map([provider_id], |row| {
                Ok(ProviderLitellmModel {
                    published_model_name: row.get(0)?,
                    litellm_model_id: row.get(1)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        Ok(rows)
    }

    /// Delete a provider row. Dependent model rows cascade via foreign keys.
    pub fn delete_provider(&self, provider_id: i64) -> Result<(), ProviderRepoError> {
        let changed = self
            .conn
            .execute("DELETE FROM providers WHERE id = ?1", [provider_id])?;
        if changed == 0 {
            return Err(ProviderRepoError::ProviderNotFound);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TestDb;
    use rusqlite::params;

    fn repo(db: &TestDb) -> ProviderRepo<'_> {
        ProviderRepo::new(db.connection())
    }

    fn now() -> String {
        "2026-06-24T12:00:00.000000Z".to_string()
    }

    fn provider_config(
        name: &str,
        models: Vec<&str>,
        api_key: Option<&str>,
    ) -> ProviderDesiredConfig {
        ProviderDesiredConfig::try_new(
            name.to_string(),
            "http://10.0.0.2:11434".to_string(),
            "openai".to_string(),
            models.into_iter().map(str::to_string).collect(),
            Some("http://10.0.0.2:11434/health".to_string()),
            api_key.map(str::to_string),
            Some(21_001),
        )
        .expect("valid provider config")
    }

    fn seed_runtime_provider(
        db: &TestDb,
        agent_id: i64,
        name: &str,
        assigned_mesh_port: i64,
        models: &[&str],
    ) -> i64 {
        let conn = db.connection();
        conn.execute(
            "INSERT INTO providers (
                agent_id, name, base_url, litellm_adapter, assigned_mesh_port,
                desired_active, runtime_status, health_status, mesh_ip, activation_error,
                last_registered_at, last_heartbeat_at, created_at, updated_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, 1, 'active', 'healthy', '10.0.0.5',
                      'old error', '2026-06-01T00:00:00.000000Z', '2026-06-02T00:00:00.000000Z',
                      '2026-06-01T00:00:00.000000Z', '2026-06-01T00:00:00.000000Z')",
            params![
                agent_id,
                name,
                "http://old.example:11434",
                "openai",
                assigned_mesh_port
            ],
        )
        .expect("seed provider");
        let provider_id = conn.last_insert_rowid();
        for model in models {
            conn.execute(
                "INSERT INTO provider_models (provider_id, model) VALUES (?1, ?2)",
                params![provider_id, model],
            )
            .expect("seed model");
        }
        provider_id
    }

    #[test]
    fn upsert_inserts_new_providers_with_models() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        db.seed_agent("alice-workstation", operator_id);

        let outcome = repo(&db)
            .upsert_desired_providers(
                "alice-workstation",
                &[provider_config("ollama", vec!["llama3", "mistral"], Some("sk-secret"))],
                &now(),
            )
            .expect("upsert");
        let stored = outcome.providers;

        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].provider_name, "ollama");
        assert!(stored[0].desired_active);
        assert_eq!(stored[0].models, vec!["llama3", "mistral"]);
        assert_eq!(stored[0].api_key.as_deref(), Some("sk-secret"));
        assert_eq!(stored[0].runtime_status, DEFAULT_RUNTIME_STATUS);
        assert_eq!(stored[0].health_status, DEFAULT_HEALTH_STATUS);
    }

    #[test]
    fn upsert_updates_existing_provider_preserving_id_and_runtime_fields() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        let existing_id = seed_runtime_provider(&db, agent_id, "ollama", 21_010, &["llama3"]);

        let outcome = repo(&db)
            .upsert_desired_providers(
                "alice-workstation",
                &[provider_config("ollama", vec!["llama3.1"], Some("sk-new"))],
                &now(),
            )
            .expect("upsert");
        let updated = outcome.providers;

        assert_eq!(updated.len(), 1);
        assert_eq!(updated[0].id, existing_id);
        assert_eq!(updated[0].assigned_mesh_port, Some(21_010));
        assert_eq!(updated[0].runtime_status, "active");
        assert_eq!(updated[0].health_status, "healthy");
        assert_eq!(updated[0].mesh_ip.as_deref(), Some("10.0.0.5"));
        assert_eq!(updated[0].activation_error.as_deref(), Some("old error"));
        assert_eq!(
            updated[0].last_registered_at.as_deref(),
            Some("2026-06-01T00:00:00.000000Z")
        );
        assert_eq!(
            updated[0].last_heartbeat_at.as_deref(),
            Some("2026-06-02T00:00:00.000000Z")
        );
        assert_eq!(updated[0].base_url, "http://10.0.0.2:11434");
        assert_eq!(updated[0].models, vec!["llama3.1"]);
        assert_eq!(updated[0].api_key.as_deref(), Some("sk-new"));
    }

    #[test]
    fn upsert_omitted_provider_is_deactivated_not_deleted() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        seed_runtime_provider(&db, agent_id, "ollama", 21_010, &["llama3"]);
        seed_runtime_provider(&db, agent_id, "vllm", 21_011, &["mistral"]);

        let outcome = repo(&db)
            .upsert_desired_providers(
                "alice-workstation",
                &[provider_config("ollama", vec!["llama3"], None)],
                &now(),
            )
            .expect("upsert");
        let stored = outcome.providers;

        assert_eq!(stored.len(), 2);
        assert!(!outcome.omitted_provider_ids.is_empty());

        let ollama = stored.iter().find(|p| p.provider_name == "ollama").expect("ollama");
        let vllm = stored.iter().find(|p| p.provider_name == "vllm").expect("vllm");

        assert!(ollama.desired_active);
        assert!(!vllm.desired_active);
        assert_eq!(vllm.assigned_mesh_port, Some(21_011));
        assert_eq!(vllm.models, vec!["mistral"]);

        let count: i64 = db
            .connection()
            .query_row("SELECT COUNT(*) FROM providers", [], |row| row.get(0))
            .expect("count");
        assert_eq!(count, 2);
    }

    #[test]
    fn upsert_unknown_agent_returns_not_found() {
        let db = TestDb::new();
        let err = repo(&db)
            .upsert_desired_providers(
                "missing-agent",
                &[provider_config("ollama", vec!["llama3"], None)],
                &now(),
            )
            .expect_err("missing agent");
        assert!(matches!(err, ProviderRepoError::AgentNameNotFound));
    }

    #[test]
    fn upsert_rejects_duplicate_models() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        db.seed_agent("alice-workstation", operator_id);

        let duplicate = ProviderDesiredConfig {
            provider_name: "ollama".into(),
            base_url: "http://10.0.0.2:11434".into(),
            litellm_adapter: "openai".into(),
            models: vec!["llama3".into(), "llama3".into()],
            health_url: None,
            api_key: None,
            mesh_port: None,
        };

        let err = repo(&db)
            .upsert_desired_providers("alice-workstation", &[duplicate], &now())
            .expect_err("duplicate models");
        assert!(matches!(
            err,
            ProviderRepoError::DuplicateModels { provider_name } if provider_name == "ollama"
        ));
    }

    #[test]
    fn debug_and_status_view_redact_api_key() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        db.seed_agent("alice-workstation", operator_id);

        let outcome = repo(&db)
            .upsert_desired_providers(
                "alice-workstation",
                &[provider_config("ollama", vec!["llama3"], Some("sk_SUPER_SECRET"))],
                &now(),
            )
            .expect("upsert");
        let stored = outcome.providers;

        let debug = format!("{:?}", stored[0]);
        assert!(!debug.contains("sk_SUPER_SECRET"));
        assert!(debug.contains("<redacted>"));

        let status = stored[0].status_view();
        let status_debug = format!("{status:?}");
        assert!(!status_debug.contains("sk_SUPER_SECRET"));
        assert!(status.api_key_configured);
        assert!(debug.contains("api_key"));
        assert!(debug.contains("<redacted>"));
    }

    #[test]
    fn list_desired_providers_returns_active_and_inactive() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        seed_runtime_provider(&db, agent_id, "ollama", 21_010, &["llama3"]);
        seed_runtime_provider(&db, agent_id, "vllm", 21_011, &["mistral"]);

        repo(&db)
            .upsert_desired_providers(
                "alice-workstation",
                &[provider_config("ollama", vec!["llama3"], None)],
                &now(),
            )
            .expect("upsert");

        let listed = repo(&db)
            .list_desired_providers("alice-workstation")
            .expect("list");
        assert_eq!(listed.len(), 2);
        assert!(listed.iter().any(|p| p.provider_name == "ollama" && p.desired_active));
        assert!(listed.iter().any(|p| p.provider_name == "vllm" && !p.desired_active));
    }

    #[test]
    fn list_unknown_agent_returns_not_found() {
        let db = TestDb::new();
        let err = repo(&db)
            .list_desired_providers("missing-agent")
            .expect_err("missing agent");
        assert!(matches!(err, ProviderRepoError::AgentNameNotFound));
    }

    #[test]
    fn upsert_visible_across_connections() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        db.seed_agent("alice-workstation", operator_id);

        repo(&db)
            .upsert_desired_providers(
                "alice-workstation",
                &[provider_config("ollama", vec!["llama3"], None)],
                &now(),
            )
            .expect("upsert on primary");

        let conn2 = db.open_second_handle();
        let listed = ProviderRepo::new(&conn2)
            .list_desired_providers("alice-workstation")
            .expect("list on second handle");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].provider_name, "ollama");
    }
}
