//! Model availability removal boundary for agent token revocation.

use std::fmt;
use std::sync::Arc;

use rusqlite::{params, Connection, Error as RusqliteError};

use crate::providers::{ProviderRegistrationError, ProviderRegistrationService};

use super::deleter::LiteLlmDeleter;
use super::removal::{
    remove_litellm_models_for_agent, AgentModelRemovalScope, ModelRemovalError,
};

/// Records or performs model availability removal when an agent token is revoked.
pub trait ModelAvailabilityBoundary: Send + Sync {
    /// Remove published model availability for `agent_id`.
    ///
    /// Production implementations must synchronously delete LiteLLM models and clear
    /// persisted `litellm_models` rows before the caller returns success to the client.
    fn remove_for_agent(
        &self,
        conn: &Connection,
        agent_id: i64,
        now: &str,
    ) -> Result<(), AvailabilityError>;
}

/// Error from model availability removal.
#[derive(Debug)]
pub enum AvailabilityError {
    Sqlite(RusqliteError),
    ModelRemoval(ModelRemovalError),
    Registration(ProviderRegistrationError),
}

impl fmt::Display for AvailabilityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AvailabilityError::Sqlite(err) => write!(f, "database error: {err}"),
            AvailabilityError::ModelRemoval(err) => write!(f, "{err}"),
            AvailabilityError::Registration(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for AvailabilityError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            AvailabilityError::Sqlite(err) => Some(err),
            AvailabilityError::ModelRemoval(err) => Some(err),
            AvailabilityError::Registration(err) => Some(err),
        }
    }
}

impl From<RusqliteError> for AvailabilityError {
    fn from(err: RusqliteError) -> Self {
        AvailabilityError::Sqlite(err)
    }
}

impl From<ModelRemovalError> for AvailabilityError {
    fn from(err: ModelRemovalError) -> Self {
        AvailabilityError::ModelRemoval(err)
    }
}

impl From<ProviderRegistrationError> for AvailabilityError {
    fn from(err: ProviderRegistrationError) -> Self {
        AvailabilityError::Registration(err)
    }
}

/// No-op remover for tests or environments that do not exercise availability removal.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopModelAvailabilityRemover;

impl ModelAvailabilityBoundary for NoopModelAvailabilityRemover {
    fn remove_for_agent(
        &self,
        _conn: &Connection,
        _agent_id: i64,
        _now: &str,
    ) -> Result<(), AvailabilityError> {
        Ok(())
    }
}

/// Production remover: deletes LiteLLM models and clears local availability rows.
pub struct LiteLlmModelAvailabilityRemover {
    deleter: Arc<dyn LiteLlmDeleter>,
}

impl LiteLlmModelAvailabilityRemover {
    pub fn new(deleter: Arc<dyn LiteLlmDeleter>) -> Self {
        Self { deleter }
    }
}

impl ModelAvailabilityBoundary for LiteLlmModelAvailabilityRemover {
    fn remove_for_agent(
        &self,
        conn: &Connection,
        agent_id: i64,
        now: &str,
    ) -> Result<(), AvailabilityError> {
        remove_litellm_models_for_agent(
            conn,
            agent_id,
            AgentModelRemovalScope::All,
            self.deleter.as_ref(),
        )?;

        ProviderRegistrationService::new(conn).persist_agent_deregister(agent_id, now)?;

        Ok(())
    }
}

const PENDING_REMOVAL_STATUS: &str = "pending_agent_model_removal";

/// Test-only durable pending-removal recorder using `reconciliation_state`.
#[derive(Debug, Default, Clone, Copy)]
pub struct SqlitePendingRemovalRecorder;

impl ModelAvailabilityBoundary for SqlitePendingRemovalRecorder {
    fn remove_for_agent(
        &self,
        conn: &Connection,
        agent_id: i64,
        _now: &str,
    ) -> Result<(), AvailabilityError> {
        conn.execute(
            "INSERT INTO reconciliation_state (status, last_error, updated_at)
             VALUES (?1, ?2, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))",
            params![
                PENDING_REMOVAL_STATUS,
                format!("agent_id={agent_id}"),
            ],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::litellm::{LiteLlmClientError, LiteLlmDeleteTarget};
    use crate::testutil::TestDb;
    use rusqlite::params;
    use std::sync::Mutex;

    struct MockDeleter {
        deleted: Mutex<Vec<LiteLlmDeleteTarget>>,
    }

    impl MockDeleter {
        fn new() -> Self {
            Self {
                deleted: Mutex::new(Vec::new()),
            }
        }

        fn take_deleted(&self) -> Vec<LiteLlmDeleteTarget> {
            std::mem::take(&mut *self.deleted.lock().expect("lock"))
        }
    }

    impl LiteLlmDeleter for MockDeleter {
        fn delete_model(&self, target: LiteLlmDeleteTarget) -> Result<(), LiteLlmClientError> {
            self.deleted.lock().expect("lock").push(target);
            Ok(())
        }
    }

    fn seed_litellm_row(db: &TestDb, agent_id: i64) -> String {
        let conn = db.connection();
        conn.execute(
            "INSERT INTO providers (
                agent_id, name, base_url, litellm_adapter, assigned_mesh_port,
                desired_active, runtime_status, health_status
            ) VALUES (?1, 'ollama', 'http://127.0.0.1:11434', 'openai', 21000, 1, 'active', 'healthy')",
            [agent_id],
        )
        .expect("provider");
        let provider_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO provider_models (provider_id, model) VALUES (?1, 'llama3')",
            [provider_id],
        )
        .expect("provider model");
        let provider_model_id = conn.last_insert_rowid();
        let published = "alice-workstation/ollama/llama3";
        conn.execute(
            "INSERT INTO litellm_models (provider_model_id, published_model_name, litellm_model_id)
             VALUES (?1, ?2, 'litellm-model-id-1')",
            params![provider_model_id, published],
        )
        .expect("litellm model");
        published.to_owned()
    }

    #[test]
    fn sqlite_recorder_writes_pending_row() {
        let db = TestDb::new();
        let recorder = SqlitePendingRemovalRecorder;

        recorder
            .remove_for_agent(db.connection(), 42, T0)
            .expect("record pending removal");

        let (status, last_error): (String, Option<String>) = db
            .connection()
            .query_row(
                "SELECT status, last_error FROM reconciliation_state ORDER BY id DESC LIMIT 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("pending row");

        assert_eq!(status, PENDING_REMOVAL_STATUS);
        assert_eq!(last_error.as_deref(), Some("agent_id=42"));
    }

    #[test]
    fn litellm_remover_deletes_models_and_marks_providers_inactive() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        let published = seed_litellm_row(&db, agent_id);

        let deleter = Arc::new(MockDeleter::new());
        let remover = LiteLlmModelAvailabilityRemover::new(deleter.clone());

        remover
            .remove_for_agent(db.connection(), agent_id, T0)
            .expect("remove availability");

        assert_eq!(
            deleter.take_deleted(),
            vec![LiteLlmDeleteTarget::LiteLlmModelId(
                "litellm-model-id-1".to_owned()
            )]
        );

        let litellm_count: i64 = db
            .connection()
            .query_row("SELECT COUNT(*) FROM litellm_models", [], |row| row.get(0))
            .expect("count");
        assert_eq!(litellm_count, 0);

        let runtime_status: String = db
            .connection()
            .query_row(
                "SELECT runtime_status FROM providers WHERE agent_id = ?1",
                [agent_id],
                |row| row.get(0),
            )
            .expect("status");
        assert_eq!(runtime_status, "inactive");

        let mesh_port: i64 = db
            .connection()
            .query_row(
                "SELECT assigned_mesh_port FROM providers WHERE agent_id = ?1",
                [agent_id],
                |row| row.get(0),
            )
            .expect("port");
        assert_eq!(mesh_port, 21000);

        let agent_count: i64 = db
            .connection()
            .query_row("SELECT COUNT(*) FROM agents", [], |row| row.get(0))
            .expect("agents");
        assert_eq!(agent_count, 1);

        let _ = published;
    }

    const T0: &str = "2025-06-01T12:00:00.000000Z";
}
