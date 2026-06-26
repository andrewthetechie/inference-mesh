    use super::*;
    use crate::litellm::LiteLlmDeleteTarget;
    use crate::testutil::TestDb;
    use common::published_model_name;
    use rusqlite::params;
    use std::sync::Mutex;

    const T0: &str = "2026-06-24T12:00:00.000000Z";
    const T1: &str = "2026-06-24T12:01:00.000000Z";

    const RUNTIME_INACTIVE: &str = "inactive";

    struct MockLiteLlm {
        health: LiteLlmHealthStatus,
        create_results: Mutex<Vec<Result<CreatedLiteLlmModel, LiteLlmClientError>>>,
        delete_results: Mutex<Vec<Result<(), LiteLlmClientError>>>,
        deleted: Mutex<Vec<LiteLlmDeleteTarget>>,
        created: Mutex<Vec<String>>,
    }

    impl MockLiteLlm {
        fn healthy(
            create_results: Vec<Result<CreatedLiteLlmModel, LiteLlmClientError>>,
            delete_results: Vec<Result<(), LiteLlmClientError>>,
        ) -> Self {
            Self {
                health: LiteLlmHealthStatus {
                    healthy: true,
                    database_connected: true,
                },
                create_results: Mutex::new(create_results),
                delete_results: Mutex::new(delete_results),
                deleted: Mutex::new(Vec::new()),
                created: Mutex::new(Vec::new()),
            }
        }

        fn unhealthy() -> Self {
            Self {
                health: LiteLlmHealthStatus {
                    healthy: false,
                    database_connected: false,
                },
                create_results: Mutex::new(vec![]),
                delete_results: Mutex::new(vec![]),
                deleted: Mutex::new(Vec::new()),
                created: Mutex::new(Vec::new()),
            }
        }

        fn take_deleted(&self) -> Vec<LiteLlmDeleteTarget> {
            std::mem::take(&mut *self.deleted.lock().expect("lock"))
        }

        fn take_created(&self) -> Vec<String> {
            std::mem::take(&mut *self.created.lock().expect("lock"))
        }
    }

    impl LiteLlmDeleter for MockLiteLlm {
        fn delete_model(&self, target: LiteLlmDeleteTarget) -> Result<(), LiteLlmClientError> {
            self.deleted.lock().expect("lock").push(target);
            let mut results = self.delete_results.lock().expect("lock");
            if results.is_empty() {
                return Ok(());
            }
            results.remove(0)
        }
    }

    impl ReconcilerLiteLlm for MockLiteLlm {
        fn create_model(
            &self,
            payload: &LiteLlmModelPayload,
        ) -> Result<CreatedLiteLlmModel, LiteLlmClientError> {
            self.created
                .lock()
                .expect("lock")
                .push(payload.model_name.clone());
            let mut results = self.create_results.lock().expect("lock");
            if results.is_empty() {
                return Err(LiteLlmClientError::NetworkError);
            }
            let result = results.remove(0);
            match result {
                Ok(mut created) => {
                    created.published_model_name = payload.model_name.clone();
                    Ok(created)
                }
                Err(err) => Err(err),
            }
        }

        fn check_health(&self) -> Result<LiteLlmHealthStatus, LiteLlmClientError> {
            Ok(self.health.clone())
        }

        fn verify_store_model_in_db(&self) -> Result<(), LiteLlmClientError> {
            if self.health.database_connected {
                Ok(())
            } else {
                Err(LiteLlmClientError::StoreModelInDbDisabled)
            }
        }
    }

    fn seed_active_provider(
        db: &TestDb,
        agent_name: &str,
        provider_name: &str,
        models: &[&str],
        health_status: &str,
        runtime_status: &str,
        desired_active: bool,
    ) -> i64 {
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent(agent_name, operator_id);
        let conn = db.connection();
        conn.execute(
            "INSERT INTO providers (
                agent_id, name, base_url, litellm_adapter, api_key, assigned_mesh_port,
                desired_active, runtime_status, health_status, mesh_ip, last_registered_at,
                created_at, updated_at
            ) VALUES (?1, ?2, 'http://10.0.0.2:11434', 'openai', 'sk-secret', 21010,
                      ?3, ?4, ?5, '100.64.0.5', ?6, ?6, ?6)",
            params![
                agent_id,
                provider_name,
                i64::from(desired_active),
                runtime_status,
                health_status,
                T0,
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

    fn seed_litellm_model(
        db: &TestDb,
        provider_id: i64,
        model: &str,
        agent_name: &str,
        provider_name: &str,
        litellm_model_id: &str,
        updated_at: &str,
    ) {
        let conn = db.connection();
        let provider_model_id: i64 = conn
            .query_row(
                "SELECT id FROM provider_models WHERE provider_id = ?1 AND model = ?2",
                params![provider_id, model],
                |row| row.get(0),
            )
            .expect("provider model");
        let published = published_model_name(agent_name, provider_name, model);
        conn.execute(
            "INSERT INTO litellm_models (
                provider_model_id, published_model_name, litellm_model_id, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?4)",
            params![provider_model_id, published, litellm_model_id, updated_at],
        )
        .expect("seed litellm model");
    }

    fn litellm_count(db: &TestDb, provider_id: i64) -> i64 {
        db.connection()
            .query_row(
                "SELECT COUNT(*) FROM litellm_models lm
                 INNER JOIN provider_models pm ON pm.id = lm.provider_model_id
                 WHERE pm.provider_id = ?1",
                [provider_id],
                |row| row.get(0),
            )
            .expect("count")
    }

    fn latest_reconciliation_status(db: &TestDb) -> (String, Option<String>, Option<String>) {
        db.connection()
            .query_row(
                "SELECT status, last_success_at, last_error
                 FROM reconciliation_state ORDER BY id DESC LIMIT 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("reconciliation row")
    }

    #[test]
    fn reconciler_repairs_missing_models_for_active_healthy_provider() {
        let db = TestDb::new();
        let provider_id = seed_active_provider(
            &db,
            "alice-workstation",
            "ollama",
            &["llama3", "mistral"],
            HEALTH_HEALTHY,
            RUNTIME_ACTIVE,
            true,
        );
        let litellm = MockLiteLlm::healthy(
            vec![
                Ok(CreatedLiteLlmModel {
                    published_model_name: "alice-workstation/ollama/llama3".to_owned(),
                    litellm_model_id: Some("litellm-id-0".to_owned()),
                }),
                Ok(CreatedLiteLlmModel {
                    published_model_name: "alice-workstation/ollama/mistral".to_owned(),
                    litellm_model_id: Some("litellm-id-1".to_owned()),
                }),
            ],
            vec![],
        );

        let outcome = run_reconciliation(db.connection(), &litellm, T1).expect("reconcile");

        assert!(outcome.healthy);
        assert!(outcome.registration_allowed);
        assert_eq!(outcome.repaired_missing, 1);
        assert_eq!(outcome.deleted_stale, 0);
        assert_eq!(litellm_count(&db, provider_id), 2);
        assert_eq!(litellm.take_created().len(), 2);
        let (status, last_success, last_error) = latest_reconciliation_status(&db);
        assert_eq!(status, STATUS_HEALTHY);
        assert_eq!(last_success.as_deref(), Some(T1));
        assert!(last_error.is_none());
        assert!(is_registration_allowed(db.connection()).expect("allowed"));
    }

    #[test]
    fn reconciler_deletes_stale_models_for_inactive_provider() {
        let db = TestDb::new();
        let provider_id = seed_active_provider(
            &db,
            "alice-workstation",
            "ollama",
            &["llama3"],
            HEALTH_HEALTHY,
            RUNTIME_INACTIVE,
            false,
        );
        seed_litellm_model(
            &db,
            provider_id,
            "llama3",
            "alice-workstation",
            "ollama",
            "litellm-id-0",
            T0,
        );
        let litellm = MockLiteLlm::healthy(vec![], vec![Ok(())]);

        let outcome = run_reconciliation(db.connection(), &litellm, T1).expect("reconcile");

        assert!(outcome.healthy);
        assert_eq!(outcome.deleted_stale, 1);
        assert_eq!(litellm_count(&db, provider_id), 0);
        assert_eq!(litellm.take_deleted().len(), 1);
    }

    #[test]
    fn reconciler_delete_recreate_on_changed_params() {
        let db = TestDb::new();
        let provider_id = seed_active_provider(
            &db,
            "alice-workstation",
            "ollama",
            &["llama3"],
            HEALTH_HEALTHY,
            RUNTIME_ACTIVE,
            true,
        );
        seed_litellm_model(
            &db,
            provider_id,
            "llama3",
            "alice-workstation",
            "ollama",
            "litellm-id-old",
            T0,
        );
        db.connection()
            .execute(
                "UPDATE providers SET base_url = 'http://10.0.0.9:11434', updated_at = ?1 WHERE id = ?2",
                params![T1, provider_id],
            )
            .expect("change base url");

        let litellm = MockLiteLlm::healthy(
            vec![Ok(CreatedLiteLlmModel {
                published_model_name: "alice-workstation/ollama/llama3".to_owned(),
                litellm_model_id: Some("litellm-id-new".to_owned()),
            })],
            vec![Ok(())],
        );

        let outcome = run_reconciliation(db.connection(), &litellm, T1).expect("reconcile");

        assert!(outcome.healthy);
        assert_eq!(outcome.delete_recreated, 1);
        assert_eq!(litellm.take_deleted().len(), 1);
        assert_eq!(
            litellm.take_created(),
            vec!["alice-workstation/ollama/llama3"]
        );
        let litellm_id: String = db
            .connection()
            .query_row(
                "SELECT litellm_model_id FROM litellm_models WHERE published_model_name = ?1",
                ["alice-workstation/ollama/llama3"],
                |row| row.get(0),
            )
            .expect("litellm row");
        assert_eq!(litellm_id, "litellm-id-new");
    }

    #[test]
    fn reconciler_litellm_unavailable_marks_degraded_and_blocks_registration() {
        let db = TestDb::new();
        seed_active_provider(
            &db,
            "alice-workstation",
            "ollama",
            &["llama3"],
            HEALTH_HEALTHY,
            RUNTIME_ACTIVE,
            true,
        );
        let litellm = MockLiteLlm::unhealthy();

        let outcome = run_reconciliation(db.connection(), &litellm, T1).expect("reconcile");

        assert!(!outcome.healthy);
        assert!(!outcome.registration_allowed);
        assert!(outcome.last_error.is_some());
        let (status, last_success, last_error) = latest_reconciliation_status(&db);
        assert_eq!(status, STATUS_DEGRADED);
        assert!(last_success.is_none());
        assert!(last_error.is_some());
        assert!(!is_registration_allowed(db.connection()).expect("allowed"));
    }

    #[test]
    fn reconciler_repeated_healthy_runs_are_idempotent() {
        let db = TestDb::new();
        let provider_id = seed_active_provider(
            &db,
            "alice-workstation",
            "ollama",
            &["llama3"],
            HEALTH_HEALTHY,
            RUNTIME_ACTIVE,
            true,
        );
        seed_litellm_model(
            &db,
            provider_id,
            "llama3",
            "alice-workstation",
            "ollama",
            "litellm-id-0",
            T0,
        );
        let litellm = MockLiteLlm::healthy(vec![], vec![]);

        let first = run_reconciliation(db.connection(), &litellm, T1).expect("first");
        let second = run_reconciliation(db.connection(), &litellm, T1).expect("second");

        assert!(first.healthy);
        assert_eq!(first.repaired_missing, 0);
        assert_eq!(first.deleted_stale, 0);
        assert_eq!(first.delete_recreated, 0);
        assert!(second.healthy);
        assert_eq!(second.repaired_missing, 0);
        assert!(litellm.take_created().is_empty());
        assert!(litellm.take_deleted().is_empty());
        assert_eq!(litellm_count(&db, provider_id), 1);
    }

    #[test]
    fn reconciler_recovers_from_degraded_to_healthy() {
        let db = TestDb::new();
        let provider_id = seed_active_provider(
            &db,
            "alice-workstation",
            "ollama",
            &["llama3"],
            HEALTH_HEALTHY,
            RUNTIME_ACTIVE,
            true,
        );
        let unhealthy = MockLiteLlm::unhealthy();
        run_reconciliation(db.connection(), &unhealthy, T0).expect("degraded");
        assert!(!is_registration_allowed(db.connection()).expect("allowed"));

        let healthy = MockLiteLlm::healthy(
            vec![Ok(CreatedLiteLlmModel {
                published_model_name: "alice-workstation/ollama/llama3".to_owned(),
                litellm_model_id: Some("litellm-id-0".to_owned()),
            })],
            vec![],
        );
        let outcome = run_reconciliation(db.connection(), &healthy, T1).expect("recover");

        assert!(outcome.healthy);
        assert!(is_registration_allowed(db.connection()).expect("allowed"));
        assert_eq!(litellm_count(&db, provider_id), 1);
        let (status, _, _) = latest_reconciliation_status(&db);
        assert_eq!(status, STATUS_HEALTHY);
    }
