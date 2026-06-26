//! Per-Provider LiteLLM rollback when registration model creation fails.

use std::fmt;

use super::client::{CreatedLiteLlmModel, LiteLlmClientError, LiteLlmDeleteTarget};
use super::deleter::LiteLlmDeleter;
use crate::providers::{ProviderRegistrationError, ProviderRegistrationService};

/// Identifies one Provider within a registration attempt.
pub struct ProviderRollbackContext<'a> {
    pub agent_name: String,
    pub provider_name: String,
    pub provider_id: i64,
    pub litellm: &'a dyn LiteLlmDeleter,
    pub registration: &'a ProviderRegistrationService<'a>,
}

impl<'a> fmt::Debug for ProviderRollbackContext<'a> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderRollbackContext")
            .field("agent_name", &self.agent_name)
            .field("provider_name", &self.provider_name)
            .field("provider_id", &self.provider_id)
            .finish_non_exhaustive()
    }
}

/// Failure that triggered per-Provider LiteLLM rollback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RollbackTrigger {
    ModelCreate(LiteLlmClientError),
    ModelPersist(String),
}

impl fmt::Display for RollbackTrigger {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RollbackTrigger::ModelCreate(err) => write!(f, "LiteLLM model creation failed: {err}"),
            RollbackTrigger::ModelPersist(message) => {
                write!(f, "failed to persist LiteLLM model: {message}")
            }
        }
    }
}

/// One model delete failure during rollback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RollbackDeleteFailure {
    pub published_model_name: String,
    pub error: LiteLlmClientError,
}

/// Result of rolling back one Provider's LiteLLM registration attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RollbackOutcome {
    pub agent_name: String,
    pub provider_name: String,
    pub provider_id: i64,
    pub rollback_fully_succeeded: bool,
    pub delete_failures: Vec<RollbackDeleteFailure>,
    pub error_message: String,
}

/// Error while persisting unavailable state after rollback.
#[derive(Debug)]
pub enum RollbackError {
    Persistence(ProviderRegistrationError),
}

impl fmt::Display for RollbackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RollbackError::Persistence(err) => {
                write!(f, "failed to mark provider unavailable after rollback: {err}")
            }
        }
    }
}

impl std::error::Error for RollbackError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            RollbackError::Persistence(err) => Some(err),
        }
    }
}

/// Delete LiteLLM models created in this attempt (reverse order) and mark the Provider unavailable.
///
/// Preserves the Provider row, assigned mesh port, and desired-state config.
pub fn rollback_provider_registration(
    provider_context: &ProviderRollbackContext<'_>,
    created_models: &[CreatedLiteLlmModel],
    create_error: RollbackTrigger,
    now: &str,
) -> Result<RollbackOutcome, RollbackError> {
    let mut delete_failures = Vec::new();

    for model in created_models.iter().rev() {
        let target = delete_target_for(model);
        if let Err(err) = provider_context.litellm.delete_model(target) {
            delete_failures.push(RollbackDeleteFailure {
                published_model_name: model.published_model_name.clone(),
                error: err,
            });
        }
    }

    let rollback_fully_succeeded = delete_failures.is_empty();
    let error_message =
        build_safe_error_message(&create_error, created_models.len(), rollback_fully_succeeded);

    provider_context
        .registration
        .mark_litellm_registration_failed(
            provider_context.provider_id,
            &error_message,
            now,
        )
        .map_err(RollbackError::Persistence)?;

    Ok(RollbackOutcome {
        agent_name: provider_context.agent_name.clone(),
        provider_name: provider_context.provider_name.clone(),
        provider_id: provider_context.provider_id,
        rollback_fully_succeeded,
        delete_failures,
        error_message,
    })
}

fn delete_target_for(model: &CreatedLiteLlmModel) -> LiteLlmDeleteTarget {
    match &model.litellm_model_id {
        Some(id) => LiteLlmDeleteTarget::LiteLlmModelId(id.clone()),
        None => LiteLlmDeleteTarget::PublishedModelName(model.published_model_name.clone()),
    }
}

fn build_safe_error_message(
    trigger: &RollbackTrigger,
    created_count: usize,
    rollback_fully_succeeded: bool,
) -> String {
    let base = trigger.to_string();

    if created_count == 0 {
        return base;
    }

    let rollback_note = if rollback_fully_succeeded {
        format!(
            "Rolled back {created_count} previously created LiteLLM model(s) for this provider."
        )
    } else {
        format!(
            "Attempted rollback of {created_count} previously created LiteLLM model(s); \
             one or more delete calls failed."
        )
    };

    format!("{base}. {rollback_note}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::litellm::LiteLlmDeleteTarget;
    use crate::providers::ProviderRegistrationService;
    use crate::testutil::TestDb;
    use rusqlite::params;
    use std::sync::Mutex;

    const T0: &str = "2026-06-24T12:00:00.000000Z";

    struct MockDeleter {
        results: Mutex<Vec<Result<(), LiteLlmClientError>>>,
        deleted: Mutex<Vec<LiteLlmDeleteTarget>>,
    }

    impl MockDeleter {
        fn new(results: Vec<Result<(), LiteLlmClientError>>) -> Self {
            Self {
                results: Mutex::new(results),
                deleted: Mutex::new(Vec::new()),
            }
        }

        fn all_success(count: usize) -> Self {
            Self::new(vec![Ok(()); count])
        }

        fn take_deleted(&self) -> Vec<LiteLlmDeleteTarget> {
            std::mem::take(&mut *self.deleted.lock().expect("lock"))
        }
    }

    impl LiteLlmDeleter for MockDeleter {
        fn delete_model(&self, target: LiteLlmDeleteTarget) -> Result<(), LiteLlmClientError> {
            self.deleted.lock().expect("lock").push(target);
            let mut results = self.results.lock().expect("lock");
            if results.is_empty() {
                return Ok(());
            }
            results.remove(0)
        }
    }

    fn seed_provider(db: &TestDb, agent_name: &str, provider_name: &str) -> (i64, i64) {
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent(agent_name, operator_id);
        db.connection()
            .execute(
                "INSERT INTO providers (
                    agent_id, name, base_url, litellm_adapter, api_key, assigned_mesh_port,
                    desired_active, runtime_status, health_status, created_at, updated_at
                ) VALUES (?1, ?2, 'http://10.0.0.2:11434', 'openai', 'sk-secret', 21010, 1,
                    'active', 'healthy', ?3, ?3)",
                params![agent_id, provider_name, T0],
            )
            .expect("seed provider");
        let provider_id = db.connection().last_insert_rowid();
        (agent_id, provider_id)
    }

    fn provider_runtime(db: &TestDb, provider_id: i64) -> (String, Option<String>, i64, i64) {
        db.connection()
            .query_row(
                "SELECT runtime_status, activation_error, assigned_mesh_port, desired_active
                 FROM providers WHERE id = ?1",
                [provider_id],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                    ))
                },
            )
            .expect("provider row")
    }

    fn rollback_context<'a>(
        registration: &'a ProviderRegistrationService<'a>,
        agent_name: &str,
        provider_name: &str,
        provider_id: i64,
        deleter: &'a MockDeleter,
    ) -> ProviderRollbackContext<'a> {
        ProviderRollbackContext {
            agent_name: agent_name.to_owned(),
            provider_name: provider_name.to_owned(),
            provider_id,
            litellm: deleter,
            registration,
        }
    }

    fn sample_models() -> Vec<CreatedLiteLlmModel> {
        vec![
            CreatedLiteLlmModel {
                published_model_name: "alice-workstation/ollama/llama3".to_owned(),
                litellm_model_id: Some("litellm-id-0".to_owned()),
            },
            CreatedLiteLlmModel {
                published_model_name: "alice-workstation/ollama/mistral".to_owned(),
                litellm_model_id: Some("litellm-id-1".to_owned()),
            },
        ]
    }

    #[test]
    fn create_failure_after_partial_success_deletes_in_reverse_order() {
        let db = TestDb::new();
        let (_, provider_id) = seed_provider(&db, "alice-workstation", "ollama");
        let deleter = MockDeleter::all_success(2);
        let registration = ProviderRegistrationService::new(db.connection());
        let ctx = rollback_context(
            &registration,
            "alice-workstation",
            "ollama",
            provider_id,
            &deleter,
        );
        let models = sample_models();

        let outcome = rollback_provider_registration(
            &ctx,
            &models,
            RollbackTrigger::ModelCreate(LiteLlmClientError::Unavailable),
            T0,
        )
        .expect("rollback");

        assert!(outcome.rollback_fully_succeeded);
        assert!(outcome.delete_failures.is_empty());
        assert_eq!(outcome.provider_id, provider_id);

        let deleted = deleter.take_deleted();
        assert_eq!(deleted.len(), 2);
        assert_eq!(
            deleted[0],
            LiteLlmDeleteTarget::LiteLlmModelId("litellm-id-1".to_owned())
        );
        assert_eq!(
            deleted[1],
            LiteLlmDeleteTarget::LiteLlmModelId("litellm-id-0".to_owned())
        );
    }

    #[test]
    fn rollback_delete_failure_still_marks_provider_unavailable() {
        let db = TestDb::new();
        let (_, provider_id) = seed_provider(&db, "alice-workstation", "ollama");
        let deleter = MockDeleter::new(vec![
            Ok(()),
            Err(LiteLlmClientError::Unavailable),
        ]);
        let registration = ProviderRegistrationService::new(db.connection());
        let ctx = rollback_context(
            &registration,
            "alice-workstation",
            "ollama",
            provider_id,
            &deleter,
        );

        let outcome = rollback_provider_registration(
            &ctx,
            &sample_models(),
            RollbackTrigger::ModelCreate(LiteLlmClientError::ValidationFailed),
            T0,
        )
        .expect("rollback");

        assert!(!outcome.rollback_fully_succeeded);
        assert_eq!(outcome.delete_failures.len(), 1);
        let (runtime_status, activation_error, assigned_port, desired_active) =
            provider_runtime(&db, provider_id);
        assert_eq!(runtime_status, "unavailable");
        assert!(activation_error.is_some());
        assert_eq!(assigned_port, 21_010);
        assert_eq!(desired_active, 1);
    }

    #[test]
    fn missing_model_delete_is_success_via_deleter_contract() {
        let db = TestDb::new();
        let (_, provider_id) = seed_provider(&db, "alice-workstation", "ollama");
        let deleter = MockDeleter::all_success(1);
        let registration = ProviderRegistrationService::new(db.connection());
        let ctx = rollback_context(
            &registration,
            "alice-workstation",
            "ollama",
            provider_id,
            &deleter,
        );

        let outcome = rollback_provider_registration(
            &ctx,
            &[CreatedLiteLlmModel {
                published_model_name: "alice-workstation/ollama/missing".to_owned(),
                litellm_model_id: Some("missing-id".to_owned()),
            }],
            RollbackTrigger::ModelCreate(LiteLlmClientError::NetworkError),
            T0,
        )
        .expect("rollback");

        assert!(outcome.rollback_fully_succeeded);
    }

    #[test]
    fn persisted_unavailable_status_after_rollback() {
        let db = TestDb::new();
        let (_, provider_id) = seed_provider(&db, "alice-workstation", "ollama");
        let deleter = MockDeleter::all_success(0);
        let registration = ProviderRegistrationService::new(db.connection());
        let ctx = rollback_context(
            &registration,
            "alice-workstation",
            "ollama",
            provider_id,
            &deleter,
        );

        let outcome = rollback_provider_registration(
            &ctx,
            &[],
            RollbackTrigger::ModelCreate(LiteLlmClientError::Unauthorized),
            T0,
        )
        .expect("rollback");

        let (runtime_status, activation_error, _, _) = provider_runtime(&db, provider_id);
        assert_eq!(runtime_status, "unavailable");
        assert_eq!(outcome.error_message, activation_error.unwrap());
        assert!(outcome.error_message.contains("LiteLLM model creation failed"));
    }

    #[test]
    fn error_message_does_not_leak_provider_api_key() {
        let db = TestDb::new();
        let (_, provider_id) = seed_provider(&db, "alice-workstation", "ollama");

        struct FailingDeleter;

        impl LiteLlmDeleter for FailingDeleter {
            fn delete_model(&self, _target: LiteLlmDeleteTarget) -> Result<(), LiteLlmClientError> {
                Err(LiteLlmClientError::UnexpectedResponse {
                    status: 500,
                })
            }
        }

        let registration = ProviderRegistrationService::new(db.connection());
        let ctx_with_failing = ProviderRollbackContext {
            agent_name: "alice-workstation".to_owned(),
            provider_name: "ollama".to_owned(),
            provider_id,
            litellm: &FailingDeleter,
            registration: &registration,
        };

        let outcome = rollback_provider_registration(
            &ctx_with_failing,
            &sample_models(),
            RollbackTrigger::ModelCreate(LiteLlmClientError::NetworkError),
            T0,
        )
        .expect("rollback");

        assert!(!outcome.error_message.contains("sk-secret"));
        assert!(!outcome.error_message.contains("super-secret"));
        for failure in &outcome.delete_failures {
            assert!(!failure.error.to_string().contains("sk-secret"));
        }
    }

    #[test]
    fn persist_trigger_includes_persist_context_in_error_message() {
        let db = TestDb::new();
        let (_, provider_id) = seed_provider(&db, "alice-workstation", "ollama");
        let deleter = MockDeleter::all_success(1);
        let registration = ProviderRegistrationService::new(db.connection());
        let ctx = rollback_context(
            &registration,
            "alice-workstation",
            "ollama",
            provider_id,
            &deleter,
        );

        let outcome = rollback_provider_registration(
            &ctx,
            &[sample_models()[0].clone()],
            RollbackTrigger::ModelPersist("database error".to_owned()),
            T0,
        )
        .expect("rollback");

        assert!(outcome
            .error_message
            .contains("failed to persist LiteLLM model"));
        assert!(outcome.error_message.contains("Rolled back 1"));
    }

    #[test]
    fn delete_uses_published_name_when_litellm_model_id_missing() {
        let db = TestDb::new();
        let (_, provider_id) = seed_provider(&db, "alice-workstation", "ollama");
        let deleter = MockDeleter::all_success(1);
        let registration = ProviderRegistrationService::new(db.connection());
        let ctx = rollback_context(
            &registration,
            "alice-workstation",
            "ollama",
            provider_id,
            &deleter,
        );

        rollback_provider_registration(
            &ctx,
            &[CreatedLiteLlmModel {
                published_model_name: "alice-workstation/ollama/llama3".to_owned(),
                litellm_model_id: None,
            }],
            RollbackTrigger::ModelCreate(LiteLlmClientError::Unavailable),
            T0,
        )
        .expect("rollback");

        let deleted = deleter.take_deleted();
        assert_eq!(
            deleted[0],
            LiteLlmDeleteTarget::PublishedModelName("alice-workstation/ollama/llama3".to_owned())
        );
    }
}
