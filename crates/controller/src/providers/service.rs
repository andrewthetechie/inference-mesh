//! Provider lifecycle operations (explicit deletion).

use std::fmt;

use common::validate_slug;
use common::NamingError;
use rusqlite::{Connection, Error as RusqliteError};

use crate::agents::{AgentRepo, AgentRepoError};
use crate::litellm::{
    remove_litellm_models_for_provider, LiteLlmClientError, LiteLlmDeleter, ModelRemovalError,
};

use super::repo::{ProviderRepo, ProviderRepoError};

/// Domain error for explicit provider deletion.
#[derive(Debug)]
pub enum ProviderServiceError {
    Sqlite(RusqliteError),
    InvalidAgentName(NamingError),
    InvalidProviderName(NamingError),
    AgentNameNotFound,
    ProviderNotFound,
    AgentNameNotOwned,
    LiteLlmDeleteFailed(LiteLlmClientError),
}

impl fmt::Display for ProviderServiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProviderServiceError::Sqlite(err) => write!(f, "database error: {err}"),
            ProviderServiceError::InvalidAgentName(err) => write!(f, "{err}"),
            ProviderServiceError::InvalidProviderName(err) => write!(f, "{err}"),
            ProviderServiceError::AgentNameNotFound => write!(f, "agent name not found"),
            ProviderServiceError::ProviderNotFound => write!(f, "provider not found"),
            ProviderServiceError::AgentNameNotOwned => {
                write!(f, "agent name is reserved by another operator")
            }
            ProviderServiceError::LiteLlmDeleteFailed(err) => {
                write!(f, "LiteLLM model deletion failed: {err}")
            }
        }
    }
}

impl std::error::Error for ProviderServiceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ProviderServiceError::Sqlite(err) => Some(err),
            ProviderServiceError::InvalidAgentName(err) | ProviderServiceError::InvalidProviderName(err) => {
                Some(err)
            }
            _ => None,
        }
    }
}

impl From<AgentRepoError> for ProviderServiceError {
    fn from(err: AgentRepoError) -> Self {
        match err {
            AgentRepoError::Sqlite(err) => ProviderServiceError::Sqlite(err),
            AgentRepoError::InvalidAgentName(err) => ProviderServiceError::InvalidAgentName(err),
            other => ProviderServiceError::Sqlite(RusqliteError::InvalidParameterName(
                other.to_string(),
            )),
        }
    }
}

impl From<ProviderRepoError> for ProviderServiceError {
    fn from(err: ProviderRepoError) -> Self {
        match err {
            ProviderRepoError::Sqlite(err) => ProviderServiceError::Sqlite(err),
            ProviderRepoError::AgentNameNotFound => ProviderServiceError::AgentNameNotFound,
            ProviderRepoError::ProviderNotFound => ProviderServiceError::ProviderNotFound,
            ProviderRepoError::DuplicateModels { .. } => ProviderServiceError::Sqlite(
                RusqliteError::InvalidParameterName("duplicate models".to_owned()),
            ),
        }
    }
}

/// Provider-scoped lifecycle operations.
pub struct ProviderService<'conn> {
    agent_repo: AgentRepo<'conn>,
    provider_repo: ProviderRepo<'conn>,
}

impl<'conn> ProviderService<'conn> {
    pub fn new(conn: &'conn Connection) -> Self {
        Self {
            agent_repo: AgentRepo::new(conn),
            provider_repo: ProviderRepo::new(conn),
        }
    }

    /// Delete one provider after LiteLLM models are removed.
    ///
    /// Verifies `oidc_subject` owns `agent_name`, deletes persisted LiteLLM models via
    /// `deleter`, then removes the provider row (cascading declared models and releasing
    /// the assigned mesh port).
    pub fn delete_provider(
        &self,
        oidc_subject: &str,
        agent_name: &str,
        provider_name: &str,
        deleter: &dyn LiteLlmDeleter,
    ) -> Result<(), ProviderServiceError> {
        validate_slug("agent_name", agent_name).map_err(ProviderServiceError::InvalidAgentName)?;
        validate_slug("provider_name", provider_name)
            .map_err(ProviderServiceError::InvalidProviderName)?;

        let ownership = self
            .agent_repo
            .fetch_by_agent_name(agent_name)
            .map_err(ProviderServiceError::from)?
            .ok_or(ProviderServiceError::AgentNameNotFound)?;

        if ownership.oidc_subject != oidc_subject {
            return Err(ProviderServiceError::AgentNameNotOwned);
        }

        let provider = self
            .provider_repo
            .fetch_provider_by_agent_id(ownership.agent_id, provider_name)?
            .ok_or(ProviderServiceError::ProviderNotFound)?;

        remove_litellm_models_for_provider(
            self.provider_repo.connection(),
            provider.id,
            deleter,
        )
        .map_err(|err| match err {
            ModelRemovalError::Sqlite(err) => ProviderServiceError::Sqlite(err),
            ModelRemovalError::LiteLlm(err) => ProviderServiceError::LiteLlmDeleteFailed(err),
        })?;

        self.provider_repo.delete_provider(provider.id)?;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::litellm::{LiteLlmClientError, LiteLlmDeleteTarget, LiteLlmDeleter};
    use crate::testutil::TestDb;
    use rusqlite::params;

    fn service(db: &TestDb) -> ProviderService<'_> {
        ProviderService::new(db.connection())
    }

    struct MockDeleter {
        deleted: std::sync::Mutex<Vec<LiteLlmDeleteTarget>>,
        fail: bool,
    }

    impl LiteLlmDeleter for MockDeleter {
        fn delete_model(&self, target: LiteLlmDeleteTarget) -> Result<(), LiteLlmClientError> {
            if self.fail {
                return Err(LiteLlmClientError::Unavailable);
            }
            self.deleted.lock().expect("lock").push(target);
            Ok(())
        }
    }

    fn seed_provider_stack(
        db: &TestDb,
        agent_id: i64,
        provider_name: &str,
        assigned_mesh_port: i64,
        published_model_name: &str,
        litellm_model_id: &str,
    ) -> i64 {
        db.connection()
            .execute(
                "INSERT INTO providers (
                    agent_id, name, base_url, litellm_adapter, assigned_mesh_port,
                    desired_active, runtime_status, health_status
                ) VALUES (?1, ?2, 'http://127.0.0.1:11434', 'openai', ?3, 1, 'active', 'healthy')",
                params![agent_id, provider_name, assigned_mesh_port],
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
        provider_id
    }

    fn count_rows(db: &TestDb, table: &str) -> i64 {
        db.connection()
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| row.get(0))
            .expect("count")
    }

    #[test]
    fn delete_provider_removes_row_and_litellm_models() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        seed_provider_stack(
            &db,
            agent_id,
            "ollama",
            21_010,
            "alice-workstation/ollama/llama3",
            "model-abc123",
        );

        let deleter = MockDeleter {
            deleted: std::sync::Mutex::new(Vec::new()),
            fail: false,
        };
        service(&db)
            .delete_provider("sub-alice", "alice-workstation", "ollama", &deleter)
            .expect("delete");

        assert_eq!(count_rows(&db, "providers"), 0);
        assert_eq!(count_rows(&db, "provider_models"), 0);
        assert_eq!(count_rows(&db, "litellm_models"), 0);
        assert_eq!(count_rows(&db, "agents"), 1);

        let deleted = deleter.deleted.lock().expect("lock");
        assert_eq!(deleted.len(), 1);
        assert_eq!(
            deleted[0],
            LiteLlmDeleteTarget::LiteLlmModelId("model-abc123".to_owned())
        );
    }

    #[test]
    fn delete_provider_without_litellm_models_skips_remote_delete() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        db.connection()
            .execute(
                "INSERT INTO providers (
                    agent_id, name, base_url, litellm_adapter, assigned_mesh_port,
                    desired_active, runtime_status, health_status
                ) VALUES (?1, 'ollama', 'http://127.0.0.1:11434', 'openai', 21_010, 1, 'inactive', 'unknown')",
                [agent_id],
            )
            .expect("provider");

        let deleter = MockDeleter {
            deleted: std::sync::Mutex::new(Vec::new()),
            fail: false,
        };
        service(&db)
            .delete_provider("sub-alice", "alice-workstation", "ollama", &deleter)
            .expect("delete");

        assert_eq!(count_rows(&db, "providers"), 0);
        assert!(deleter.deleted.lock().expect("lock").is_empty());
    }

    #[test]
    fn delete_provider_releases_mesh_port_for_reuse() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        seed_provider_stack(
            &db,
            agent_id,
            "ollama",
            21_010,
            "alice-workstation/ollama/llama3",
            "model-abc123",
        );

        let deleter = MockDeleter {
            deleted: std::sync::Mutex::new(Vec::new()),
            fail: false,
        };
        service(&db)
            .delete_provider("sub-alice", "alice-workstation", "ollama", &deleter)
            .expect("delete ollama");

        seed_provider_stack(
            &db,
            agent_id,
            "vllm",
            21_010,
            "alice-workstation/vllm/mistral",
            "model-def456",
        );

        let port: i64 = db
            .connection()
            .query_row(
                "SELECT assigned_mesh_port FROM providers WHERE name = 'vllm'",
                [],
                |row| row.get(0),
            )
            .expect("port");
        assert_eq!(port, 21_010);
    }

    #[test]
    fn delete_provider_litellm_failure_leaves_provider_intact() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        seed_provider_stack(
            &db,
            agent_id,
            "ollama",
            21_010,
            "alice-workstation/ollama/llama3",
            "model-abc123",
        );

        let deleter = MockDeleter {
            deleted: std::sync::Mutex::new(Vec::new()),
            fail: true,
        };
        let err = service(&db)
            .delete_provider("sub-alice", "alice-workstation", "ollama", &deleter)
            .expect_err("litellm failure");

        assert!(matches!(
            err,
            ProviderServiceError::LiteLlmDeleteFailed(_)
        ));
        assert_eq!(count_rows(&db, "providers"), 1);
        assert_eq!(count_rows(&db, "litellm_models"), 1);
    }

    #[test]
    fn delete_provider_unknown_agent_returns_not_found() {
        let db = TestDb::new();
        db.seed_operator("sub-alice", "Alice");

        let deleter = MockDeleter {
            deleted: std::sync::Mutex::new(Vec::new()),
            fail: false,
        };
        let err = service(&db)
            .delete_provider("sub-alice", "missing-agent", "ollama", &deleter)
            .expect_err("missing agent");

        assert!(matches!(err, ProviderServiceError::AgentNameNotFound));
    }

    #[test]
    fn delete_provider_unknown_provider_returns_not_found() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        db.seed_agent("alice-workstation", operator_id);

        let deleter = MockDeleter {
            deleted: std::sync::Mutex::new(Vec::new()),
            fail: false,
        };
        let err = service(&db)
            .delete_provider("sub-alice", "alice-workstation", "ollama", &deleter)
            .expect_err("missing provider");

        assert!(matches!(err, ProviderServiceError::ProviderNotFound));
    }

    #[test]
    fn delete_provider_wrong_owner_returns_not_owned() {
        let db = TestDb::new();
        let alice_id = db.seed_operator("sub-alice", "Alice");
        db.seed_operator("sub-bob", "Bob");
        let agent_id = db.seed_agent("alice-workstation", alice_id);
        seed_provider_stack(
            &db,
            agent_id,
            "ollama",
            21_010,
            "alice-workstation/ollama/llama3",
            "model-abc123",
        );

        let deleter = MockDeleter {
            deleted: std::sync::Mutex::new(Vec::new()),
            fail: false,
        };
        let err = service(&db)
            .delete_provider("sub-bob", "alice-workstation", "ollama", &deleter)
            .expect_err("wrong owner");

        assert!(matches!(err, ProviderServiceError::AgentNameNotOwned));
        assert_eq!(count_rows(&db, "providers"), 1);
    }
}
