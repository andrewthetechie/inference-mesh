//! Agent name reservation service.

use std::fmt;

use common::validate_slug;
use common::NamingError;
use rusqlite::{Connection, Error as RusqliteError};

use crate::litellm::{
    remove_litellm_models_for_agent, AgentModelRemovalScope, LiteLlmClientError, LiteLlmDeleter,
    ModelRemovalError,
};

use super::repo::{AgentRepo, AgentRepoError, AgentReservation};

/// User-visible message when an agent name is reserved by a different operator.
///
/// Must not include owner metadata (operator id, OIDC subject, display name).
pub const AGENT_NAME_CONFLICT_MESSAGE: &str =
    "agent name is already reserved; agent names are globally unique";

/// Domain error for agent name reservation.
#[derive(Debug)]
pub enum AgentServiceError {
    Sqlite(RusqliteError),
    OperatorNotFound,
    InvalidAgentName(NamingError),
    AgentNameConflict,
    AgentNameNotFound,
    AgentNameNotOwned,
    LiteLlmDeleteFailed(LiteLlmClientError),
}

impl fmt::Display for AgentServiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AgentServiceError::Sqlite(err) => write!(f, "database error: {err}"),
            AgentServiceError::OperatorNotFound => write!(f, "operator not found"),
            AgentServiceError::InvalidAgentName(err) => write!(f, "{err}"),
            AgentServiceError::AgentNameConflict => write!(f, "{AGENT_NAME_CONFLICT_MESSAGE}"),
            AgentServiceError::AgentNameNotFound => write!(f, "agent name not found"),
            AgentServiceError::AgentNameNotOwned => {
                write!(f, "agent name is reserved by another operator")
            }
            AgentServiceError::LiteLlmDeleteFailed(err) => {
                write!(f, "LiteLLM model deletion failed: {err}")
            }
        }
    }
}

impl std::error::Error for AgentServiceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            AgentServiceError::Sqlite(err) => Some(err),
            AgentServiceError::InvalidAgentName(err) => Some(err),
            _ => None,
        }
    }
}

impl From<AgentRepoError> for AgentServiceError {
    fn from(err: AgentRepoError) -> Self {
        match err {
            AgentRepoError::Sqlite(err) => AgentServiceError::Sqlite(err),
            AgentRepoError::OperatorNotFound => AgentServiceError::OperatorNotFound,
            AgentRepoError::InvalidAgentName(err) => AgentServiceError::InvalidAgentName(err),
            AgentRepoError::AgentNameConflict => AgentServiceError::AgentNameConflict,
        }
    }
}

impl From<crate::providers::ProviderRegistrationError> for AgentServiceError {
    fn from(err: crate::providers::ProviderRegistrationError) -> Self {
        match err {
            crate::providers::ProviderRegistrationError::Sqlite(err) => {
                AgentServiceError::Sqlite(err)
            }
            crate::providers::ProviderRegistrationError::AgentNameNotFound => {
                AgentServiceError::AgentNameNotFound
            }
        }
    }
}

/// Agent name reservation operations with domain-level error mapping.
pub struct AgentService<'conn> {
    repo: AgentRepo<'conn>,
}

impl<'conn> AgentService<'conn> {
    pub fn new(conn: &'conn Connection) -> Self {
        Self {
            repo: AgentRepo::new(conn),
        }
    }

    /// Reserve an agent name for the operator identified by `oidc_subject`.
    ///
    /// Returns the existing reservation when the same operator reserves the same name again.
    /// Does not inspect `agent_tokens` (token lifecycle is handled separately).
    pub fn reserve(
        &self,
        oidc_subject: &str,
        agent_name: &str,
    ) -> Result<AgentReservation, AgentServiceError> {
        validate_slug("agent_name", agent_name)
            .map_err(AgentServiceError::InvalidAgentName)?;

        self.repo.reserve(oidc_subject, agent_name).map_err(Into::into)
    }

    /// Delete an agent name and all dependent state after LiteLLM models are removed.
    ///
    /// Verifies `oidc_subject` owns `agent_name`, deletes each registered LiteLLM model via
    /// `deleter`, then removes the agent row (cascading tokens, providers, and model rows).
    pub fn delete_agent(
        &self,
        oidc_subject: &str,
        agent_name: &str,
        deleter: &dyn LiteLlmDeleter,
    ) -> Result<(), AgentServiceError> {
        validate_slug("agent_name", agent_name)
            .map_err(AgentServiceError::InvalidAgentName)?;

        let ownership = self
            .repo
            .fetch_by_agent_name(agent_name)
            .map_err(AgentServiceError::from)?
            .ok_or(AgentServiceError::AgentNameNotFound)?;

        if ownership.oidc_subject != oidc_subject {
            return Err(AgentServiceError::AgentNameNotOwned);
        }

        remove_litellm_models_for_agent(
            self.repo.connection(),
            ownership.agent_id,
            AgentModelRemovalScope::All,
            deleter,
        )
        .map_err(|err| match err {
            ModelRemovalError::Sqlite(err) => AgentServiceError::Sqlite(err),
            ModelRemovalError::LiteLlm(err) => AgentServiceError::LiteLlmDeleteFailed(err),
        })?;

        self.repo
            .delete_agent(ownership.agent_id)
            .map_err(AgentServiceError::from)?;

        Ok(())
    }

    /// Gracefully deregister an agent: delete LiteLLM models and mark providers offline.
    ///
    /// Preserves agent name, tokens, provider rows, credentials, declared models, and ports.
    pub fn deregister_agent(
        &self,
        agent_id: i64,
        deleter: &dyn LiteLlmDeleter,
        registration: &crate::providers::ProviderRegistrationService<'_>,
        now: &str,
    ) -> Result<(), AgentServiceError> {
        remove_litellm_models_for_agent(
            self.repo.connection(),
            agent_id,
            AgentModelRemovalScope::ActiveOrUnavailable,
            deleter,
        )
        .map_err(|err| match err {
            ModelRemovalError::Sqlite(err) => AgentServiceError::Sqlite(err),
            ModelRemovalError::LiteLlm(err) => AgentServiceError::LiteLlmDeleteFailed(err),
        })?;

        registration
            .persist_agent_deregister(agent_id, now)
            .map_err(AgentServiceError::from)?;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::litellm::{LiteLlmClientError, LiteLlmDeleteTarget, LiteLlmDeleter};
    use crate::testutil::TestDb;
    use rusqlite::params;

    fn service(db: &TestDb) -> AgentService<'_> {
        AgentService::new(db.connection())
    }

    fn agent_count(db: &TestDb) -> i64 {
        db.connection()
            .query_row("SELECT COUNT(*) FROM agents", [], |row| row.get(0))
            .expect("count agents")
    }

    #[test]
    fn reserve_new_agent_name_succeeds() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");

        let reservation = service(&db)
            .reserve("sub-alice", "alice-workstation")
            .expect("reserve");

        assert_eq!(reservation.agent_name, "alice-workstation");
        assert_eq!(reservation.operator_id, operator_id);
        assert!(!reservation.created_at.is_empty());
        assert_eq!(agent_count(&db), 1);
    }

    #[test]
    fn reserve_same_owner_is_idempotent() {
        let db = TestDb::new();
        db.seed_operator("sub-alice", "Alice");
        let agents = service(&db);

        let first = agents
            .reserve("sub-alice", "alice-workstation")
            .expect("first reserve");
        let second = agents
            .reserve("sub-alice", "alice-workstation")
            .expect("second reserve");

        assert_eq!(first.id, second.id);
        assert_eq!(first.created_at, second.created_at);
        assert_eq!(agent_count(&db), 1);
    }

    #[test]
    fn reserve_cross_owner_conflict_has_safe_message_without_owner_metadata() {
        let db = TestDb::new();
        let alice_id = db.seed_operator("sub-alice", "Alice");
        db.seed_operator("sub-bob", "Bob");
        db.seed_agent("alice-workstation", alice_id);

        let err = service(&db)
            .reserve("sub-bob", "alice-workstation")
            .expect_err("conflict");

        assert!(matches!(err, AgentServiceError::AgentNameConflict));
        let message = err.to_string();
        assert!(message.contains("globally unique"));
        assert!(!message.contains("sub-alice"));
        assert!(!message.contains("sub-bob"));
        assert!(!message.contains("Alice"));
        assert!(!message.contains("Bob"));
        assert!(!message.contains("another operator"));
        assert_eq!(agent_count(&db), 1);
    }

    #[test]
    fn reserve_invalid_slug_returns_invalid_name_before_persistence() {
        let db = TestDb::new();
        db.seed_operator("sub-alice", "Alice");

        let err = service(&db)
            .reserve("sub-alice", "Alice_Workstation")
            .expect_err("invalid slug");

        assert!(matches!(err, AgentServiceError::InvalidAgentName(_)));
        assert!(err.to_string().contains("agent_name"));
        assert_eq!(agent_count(&db), 0);
    }

    #[test]
    fn reserve_unknown_operator_maps_to_operator_not_found_not_conflict() {
        let db = TestDb::new();

        let err = service(&db)
            .reserve("missing-subject", "alice-workstation")
            .expect_err("missing operator");

        assert!(matches!(err, AgentServiceError::OperatorNotFound));
        assert!(!matches!(err, AgentServiceError::AgentNameConflict));
        assert_eq!(agent_count(&db), 0);
    }

    #[test]
    fn reserve_does_not_consult_active_agent_tokens() {
        let db = TestDb::new();
        let _alice_id = db.seed_operator("sub-alice", "Alice");
        db.seed_operator("sub-bob", "Bob");

        let reservation = service(&db)
            .reserve("sub-alice", "alice-workstation")
            .expect("reserve");
        db.connection()
            .execute(
                "INSERT INTO agent_tokens (agent_id, token_hash) VALUES (?1, ?2)",
                params![reservation.id, "hash-active"],
            )
            .expect("seed active token");

        let idempotent = service(&db)
            .reserve("sub-alice", "alice-workstation")
            .expect("same owner with active token");
        assert_eq!(idempotent.id, reservation.id);

        let err = service(&db)
            .reserve("sub-bob", "alice-workstation")
            .expect_err("cross-owner name conflict");
        assert!(matches!(err, AgentServiceError::AgentNameConflict));
        assert!(!err.to_string().contains("token"));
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

    fn seed_litellm_model(db: &TestDb, agent_id: i64) {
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
                params![
                    provider_model_id,
                    "alice-workstation/ollama/llama3",
                    "model-abc123"
                ],
            )
            .expect("litellm model");
    }

    #[test]
    fn delete_agent_removes_row_after_litellm_deletes() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        seed_litellm_model(&db, agent_id);

        let deleter = MockDeleter {
            deleted: std::sync::Mutex::new(Vec::new()),
            fail: false,
        };
        service(&db)
            .delete_agent("sub-alice", "alice-workstation", &deleter)
            .expect("delete");

        assert_eq!(agent_count(&db), 0);
        let deleted = deleter.deleted.lock().expect("lock");
        assert_eq!(deleted.len(), 1);
        assert_eq!(
            deleted[0],
            LiteLlmDeleteTarget::LiteLlmModelId("model-abc123".to_owned())
        );
    }

    #[test]
    fn delete_agent_litellm_failure_leaves_agent_intact() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        seed_litellm_model(&db, agent_id);

        let deleter = MockDeleter {
            deleted: std::sync::Mutex::new(Vec::new()),
            fail: true,
        };
        let err = service(&db)
            .delete_agent("sub-alice", "alice-workstation", &deleter)
            .expect_err("litellm failure");

        assert!(matches!(err, AgentServiceError::LiteLlmDeleteFailed(_)));
        assert_eq!(agent_count(&db), 1);
    }
}
