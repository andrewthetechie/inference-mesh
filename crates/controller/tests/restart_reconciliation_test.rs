//! Controller restart reconciliation: persisted SQLite state repairs LiteLLM drift.

use std::sync::Mutex;

use common::published_model_name;
use controller::litellm::{
    CreatedLiteLlmModel, LiteLlmClientError, LiteLlmDeleteTarget, LiteLlmDeleter,
    LiteLlmHealthStatus, LiteLlmModelPayload,
};
use controller::reconciler::{run_reconciliation, ReconcilerLiteLlm};
use controller::testutil::TestDb;
use rusqlite::params;

const T0: &str = "2026-06-24T12:00:00.000000Z";
const T1: &str = "2026-06-24T12:01:00.000000Z";
const RUNTIME_ACTIVE: &str = "active";
const HEALTH_HEALTHY: &str = "healthy";

struct RestartMockLiteLlm {
    create_results: Mutex<Vec<Result<CreatedLiteLlmModel, LiteLlmClientError>>>,
    created: Mutex<Vec<String>>,
}

impl RestartMockLiteLlm {
    fn with_creates(
        create_results: Vec<Result<CreatedLiteLlmModel, LiteLlmClientError>>,
    ) -> Self {
        Self {
            create_results: Mutex::new(create_results),
            created: Mutex::new(Vec::new()),
        }
    }
}

impl LiteLlmDeleter for RestartMockLiteLlm {
    fn delete_model(&self, _target: LiteLlmDeleteTarget) -> Result<(), LiteLlmClientError> {
        Ok(())
    }
}

impl ReconcilerLiteLlm for RestartMockLiteLlm {
    fn create_model(
        &self,
        payload: &LiteLlmModelPayload,
    ) -> Result<CreatedLiteLlmModel, LiteLlmClientError> {
        self.created
            .lock()
            .expect("lock")
            .push(payload.model_name.clone());
        let mut results = self.create_results.lock().expect("lock");
        let mut created = results.remove(0)?;
        created.published_model_name = payload.model_name.clone();
        Ok(created)
    }

    fn check_health(&self) -> Result<LiteLlmHealthStatus, LiteLlmClientError> {
        Ok(LiteLlmHealthStatus {
            healthy: true,
            database_connected: true,
        })
    }

    fn verify_store_model_in_db(&self) -> Result<(), LiteLlmClientError> {
        Ok(())
    }
}

fn seed_active_provider_without_litellm_row(db: &TestDb) -> i64 {
    let operator_id = db.seed_operator("sub-alice", "Alice");
    let agent_id = db.seed_agent("alice-workstation", operator_id);
    let conn = db.connection();
    conn.execute(
        "INSERT INTO providers (
            agent_id, name, base_url, litellm_adapter, api_key, assigned_mesh_port,
            desired_active, runtime_status, health_status, mesh_ip, last_registered_at,
            created_at, updated_at
        ) VALUES (?1, 'ollama', 'http://10.0.0.2:11434', 'openai', 'sk-secret', 21010,
                  1, ?2, ?3, '100.64.0.5', ?4, ?4, ?4)",
        params![agent_id, RUNTIME_ACTIVE, HEALTH_HEALTHY, T0],
    )
    .expect("seed provider");
    let provider_id = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO provider_models (provider_id, model) VALUES (?1, 'llama3')",
        params![provider_id],
    )
    .expect("seed model");
    provider_id
}

#[test]
fn controller_restart_reconciliation_recreates_missing_litellm_models() {
    let db = TestDb::new();
    let provider_id = seed_active_provider_without_litellm_row(&db);
    let published = published_model_name("alice-workstation", "ollama", "llama3");
    let litellm = RestartMockLiteLlm::with_creates(vec![Ok(CreatedLiteLlmModel {
        published_model_name: published.clone(),
        litellm_model_id: Some("litellm-id-restart".to_owned()),
    })]);

    let outcome = run_reconciliation(db.connection(), &litellm, T1).expect("reconcile");

    assert!(outcome.healthy);
    assert_eq!(outcome.repaired_missing, 1);
    assert_eq!(litellm.created.lock().expect("lock").as_slice(), [published]);

    let stored_id: String = db
        .connection()
        .query_row(
            "SELECT litellm_model_id FROM litellm_models lm
             INNER JOIN provider_models pm ON pm.id = lm.provider_model_id
             WHERE pm.provider_id = ?1",
            params![provider_id],
            |row| row.get(0),
        )
        .expect("litellm row");
    assert_eq!(stored_id, "litellm-id-restart");

    // Simulate a second controller process start against the same SQLite file.
    let litellm_after_restart = RestartMockLiteLlm::with_creates(vec![]);
    let second = run_reconciliation(db.connection(), &litellm_after_restart, T1).expect("second");

    assert!(second.healthy);
    assert_eq!(second.repaired_missing, 0);
    assert!(litellm_after_restart.created.lock().expect("lock").is_empty());
}
