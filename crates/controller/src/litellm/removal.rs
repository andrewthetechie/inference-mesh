//! Shared LiteLLM model removal for agent and provider lifecycle paths.

use std::fmt;

use rusqlite::{params, Connection, Error as RusqliteError};

use super::client::LiteLlmDeleteTarget;
use super::deleter::LiteLlmDeleter;
use super::LiteLlmClientError;

/// Which persisted LiteLLM model rows to remove for an agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentModelRemovalScope {
    /// Every `litellm_models` row linked to the agent.
    All,
    /// Rows whose provider `runtime_status` is `active` or `unavailable`.
    ActiveOrUnavailable,
    /// Rows whose provider `runtime_status` is `active`.
    ActiveOnly,
}

/// Result of removing one or more LiteLLM models.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelRemovalOutcome {
    pub deleted_count: usize,
}

/// Error from shared LiteLLM model removal.
#[derive(Debug)]
pub enum ModelRemovalError {
    Sqlite(RusqliteError),
    LiteLlm(LiteLlmClientError),
}

impl fmt::Display for ModelRemovalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ModelRemovalError::Sqlite(err) => write!(f, "database error: {err}"),
            ModelRemovalError::LiteLlm(err) => write!(f, "LiteLLM model deletion failed: {err}"),
        }
    }
}

impl std::error::Error for ModelRemovalError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ModelRemovalError::Sqlite(err) => Some(err),
            _ => None,
        }
    }
}

impl From<RusqliteError> for ModelRemovalError {
    fn from(err: RusqliteError) -> Self {
        ModelRemovalError::Sqlite(err)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RemovableModel {
    provider_model_id: i64,
    published_model_name: String,
    litellm_model_id: String,
}

fn delete_target_for(model: &RemovableModel) -> LiteLlmDeleteTarget {
    if model.litellm_model_id.is_empty() {
        LiteLlmDeleteTarget::PublishedModelName(model.published_model_name.clone())
    } else {
        LiteLlmDeleteTarget::LiteLlmModelId(model.litellm_model_id.clone())
    }
}

fn list_agent_models(
    conn: &Connection,
    agent_id: i64,
    scope: AgentModelRemovalScope,
) -> Result<Vec<RemovableModel>, ModelRemovalError> {
    let status_filter = match scope {
        AgentModelRemovalScope::All => "",
        AgentModelRemovalScope::ActiveOrUnavailable => {
            " AND p.runtime_status IN ('active', 'unavailable')"
        }
        AgentModelRemovalScope::ActiveOnly => " AND p.runtime_status = 'active'",
    };

    let sql = format!(
        "SELECT lm.provider_model_id, lm.published_model_name, lm.litellm_model_id
         FROM litellm_models lm
         INNER JOIN provider_models pm ON pm.id = lm.provider_model_id
         INNER JOIN providers p ON p.id = pm.provider_id
         WHERE p.agent_id = ?1{status_filter}
         ORDER BY lm.id"
    );

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map([agent_id], |row| {
            Ok(RemovableModel {
                provider_model_id: row.get(0)?,
                published_model_name: row.get(1)?,
                litellm_model_id: row.get(2)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    Ok(rows)
}

fn list_provider_models(
    conn: &Connection,
    provider_id: i64,
) -> Result<Vec<RemovableModel>, ModelRemovalError> {
    let mut stmt = conn.prepare(
        "SELECT lm.provider_model_id, lm.published_model_name, lm.litellm_model_id
         FROM litellm_models lm
         INNER JOIN provider_models pm ON pm.id = lm.provider_model_id
         WHERE pm.provider_id = ?1
         ORDER BY lm.id",
    )?;

    let rows = stmt
        .query_map([provider_id], |row| {
            Ok(RemovableModel {
                provider_model_id: row.get(0)?,
                published_model_name: row.get(1)?,
                litellm_model_id: row.get(2)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    Ok(rows)
}

fn delete_local_model(conn: &Connection, model: &RemovableModel) -> Result<(), ModelRemovalError> {
    conn.execute(
        "DELETE FROM litellm_models
         WHERE provider_model_id = ?1 AND published_model_name = ?2",
        params![model.provider_model_id, model.published_model_name],
    )?;
    Ok(())
}

fn remove_models(
    conn: &Connection,
    models: &[RemovableModel],
    deleter: &dyn LiteLlmDeleter,
) -> Result<ModelRemovalOutcome, ModelRemovalError> {
    let mut deleted_count = 0usize;

    for model in models {
        deleter
            .delete_model(delete_target_for(model))
            .map_err(ModelRemovalError::LiteLlm)?;
        delete_local_model(conn, model)?;
        deleted_count += 1;
    }

    Ok(ModelRemovalOutcome { deleted_count })
}

/// Remove persisted LiteLLM models for `agent_id` according to `scope`.
pub fn remove_litellm_models_for_agent(
    conn: &Connection,
    agent_id: i64,
    scope: AgentModelRemovalScope,
    deleter: &dyn LiteLlmDeleter,
) -> Result<ModelRemovalOutcome, ModelRemovalError> {
    let models = list_agent_models(conn, agent_id, scope)?;
    remove_models(conn, &models, deleter)
}

/// Remove all persisted LiteLLM models for `provider_id`.
pub fn remove_litellm_models_for_provider(
    conn: &Connection,
    provider_id: i64,
    deleter: &dyn LiteLlmDeleter,
) -> Result<ModelRemovalOutcome, ModelRemovalError> {
    let models = list_provider_models(conn, provider_id)?;
    remove_models(conn, &models, deleter)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TestDb;
    use rusqlite::params;
    use std::sync::Mutex;

    const PUBLISHED_NAME: &str = "alice-workstation/ollama/llama3";

    struct MockDeleter {
        deleted: Mutex<Vec<LiteLlmDeleteTarget>>,
        fail_on_call: Option<usize>,
        call_count: Mutex<usize>,
    }

    impl MockDeleter {
        fn success() -> Self {
            Self {
                deleted: Mutex::new(Vec::new()),
                fail_on_call: None,
                call_count: Mutex::new(0),
            }
        }

        fn fail_on_nth(n: usize) -> Self {
            Self {
                deleted: Mutex::new(Vec::new()),
                fail_on_call: Some(n),
                call_count: Mutex::new(0),
            }
        }

        fn take_deleted(&self) -> Vec<LiteLlmDeleteTarget> {
            std::mem::take(&mut *self.deleted.lock().expect("lock"))
        }
    }

    impl LiteLlmDeleter for MockDeleter {
        fn delete_model(&self, target: LiteLlmDeleteTarget) -> Result<(), LiteLlmClientError> {
            let mut count = self.call_count.lock().expect("lock");
            *count += 1;
            if self.fail_on_call == Some(*count) {
                return Err(LiteLlmClientError::Unavailable);
            }
            self.deleted.lock().expect("lock").push(target);
            Ok(())
        }
    }

    fn seed_litellm_row(
        db: &TestDb,
        agent_id: i64,
        provider_name: &str,
        runtime_status: &str,
        published_model_name: &str,
        litellm_model_id: &str,
        assigned_mesh_port: i64,
    ) -> i64 {
        let conn = db.connection();
        conn.execute(
            "INSERT INTO providers (
                agent_id, name, base_url, litellm_adapter, assigned_mesh_port,
                desired_active, runtime_status, health_status
            ) VALUES (?1, ?2, 'http://127.0.0.1:11434', 'openai', ?3, 1, ?4, 'healthy')",
            params![agent_id, provider_name, assigned_mesh_port, runtime_status],
        )
        .expect("provider");
        let provider_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO provider_models (provider_id, model) VALUES (?1, 'llama3')",
            [provider_id],
        )
        .expect("provider model");
        let provider_model_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO litellm_models (provider_model_id, published_model_name, litellm_model_id)
             VALUES (?1, ?2, ?3)",
            params![provider_model_id, published_model_name, litellm_model_id],
        )
        .expect("litellm model");
        provider_model_id
    }

    fn litellm_model_count(db: &TestDb) -> i64 {
        db.connection()
            .query_row("SELECT COUNT(*) FROM litellm_models", [], |row| row.get(0))
            .expect("count")
    }

    #[test]
    fn removes_by_litellm_model_id_when_set() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        seed_litellm_row(
            &db,
            agent_id,
            "ollama",
            "active",
            PUBLISHED_NAME,
            "litellm-model-id-1",
            21_010,
        );

        let deleter = MockDeleter::success();
        let outcome = remove_litellm_models_for_agent(
            db.connection(),
            agent_id,
            AgentModelRemovalScope::All,
            &deleter,
        )
        .expect("remove");

        assert_eq!(outcome.deleted_count, 1);
        assert_eq!(litellm_model_count(&db), 0);
        assert_eq!(
            deleter.take_deleted(),
            vec![LiteLlmDeleteTarget::LiteLlmModelId(
                "litellm-model-id-1".to_owned()
            )]
        );
    }

    #[test]
    fn falls_back_to_published_name_when_litellm_model_id_empty() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        seed_litellm_row(&db, agent_id, "ollama", "active", PUBLISHED_NAME, "", 21_010);

        let deleter = MockDeleter::success();
        let outcome = remove_litellm_models_for_agent(
            db.connection(),
            agent_id,
            AgentModelRemovalScope::All,
            &deleter,
        )
        .expect("remove");

        assert_eq!(outcome.deleted_count, 1);
        assert_eq!(litellm_model_count(&db), 0);
        assert_eq!(
            deleter.take_deleted(),
            vec![LiteLlmDeleteTarget::PublishedModelName(
                PUBLISHED_NAME.to_owned()
            )]
        );
    }

    #[test]
    fn zero_rows_is_success_with_zero_deleted_count() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);

        let deleter = MockDeleter::success();
        let outcome = remove_litellm_models_for_agent(
            db.connection(),
            agent_id,
            AgentModelRemovalScope::All,
            &deleter,
        )
        .expect("remove");

        assert_eq!(outcome.deleted_count, 0);
        assert_eq!(litellm_model_count(&db), 0);
        assert!(deleter.take_deleted().is_empty());
    }

    #[test]
    fn remote_delete_failure_leaves_local_rows_intact() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        seed_litellm_row(
            &db,
            agent_id,
            "ollama",
            "active",
            PUBLISHED_NAME,
            "litellm-model-id-1",
            21_010,
        );
        seed_litellm_row(
            &db,
            agent_id,
            "vllm",
            "active",
            "alice-workstation/vllm/mistral",
            "litellm-model-id-2",
            21_011,
        );

        let deleter = MockDeleter::fail_on_nth(2);
        let err = remove_litellm_models_for_agent(
            db.connection(),
            agent_id,
            AgentModelRemovalScope::All,
            &deleter,
        )
        .expect_err("remote failure");

        assert!(matches!(err, ModelRemovalError::LiteLlm(_)));
        assert_eq!(litellm_model_count(&db), 1);
        assert_eq!(deleter.take_deleted().len(), 1);
    }

    #[test]
    fn active_only_scope_skips_inactive_provider_models() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        seed_litellm_row(
            &db,
            agent_id,
            "ollama",
            "active",
            PUBLISHED_NAME,
            "litellm-model-id-1",
            21_010,
        );
        seed_litellm_row(
            &db,
            agent_id,
            "vllm",
            "inactive",
            "alice-workstation/vllm/mistral",
            "litellm-model-id-2",
            21_011,
        );

        let deleter = MockDeleter::success();
        let outcome = remove_litellm_models_for_agent(
            db.connection(),
            agent_id,
            AgentModelRemovalScope::ActiveOnly,
            &deleter,
        )
        .expect("remove");

        assert_eq!(outcome.deleted_count, 1);
        assert_eq!(litellm_model_count(&db), 1);
    }

    #[test]
    fn remove_for_provider_deletes_all_provider_models() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        let conn = db.connection();
        conn.execute(
            "INSERT INTO providers (
                agent_id, name, base_url, litellm_adapter, assigned_mesh_port,
                desired_active, runtime_status, health_status
            ) VALUES (?1, 'ollama', 'http://127.0.0.1:11434', 'openai', 21010, 1, 'active', 'healthy')",
            [agent_id],
        )
        .expect("provider");
        let provider_id = conn.last_insert_rowid();
        for (model, published, litellm_id) in [
            ("llama3", PUBLISHED_NAME, "id-1"),
            ("mistral", "alice-workstation/ollama/mistral", "id-2"),
        ] {
            conn.execute(
                "INSERT INTO provider_models (provider_id, model) VALUES (?1, ?2)",
                params![provider_id, model],
            )
            .expect("provider model");
            let provider_model_id = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO litellm_models (provider_model_id, published_model_name, litellm_model_id)
                 VALUES (?1, ?2, ?3)",
                params![provider_model_id, published, litellm_id],
            )
            .expect("litellm model");
        }

        let deleter = MockDeleter::success();
        let outcome = remove_litellm_models_for_provider(conn, provider_id, &deleter)
            .expect("remove");

        assert_eq!(outcome.deleted_count, 2);
        assert_eq!(litellm_model_count(&db), 0);
    }
}
