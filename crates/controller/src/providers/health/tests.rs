    use super::*;
    use crate::litellm::LiteLlmDeleteTarget;
    use crate::providers::ProviderRepo;
    use crate::testutil::TestDb;
    use common::{published_model_name, ProviderDesiredConfig};
    use rusqlite::params;
    use std::sync::Mutex;

    const T0: &str = "2026-06-24T12:00:00.000000Z";
    const T1: &str = "2026-06-24T12:01:00.000000Z";

    struct MockLiteLlm {
        create_results: Mutex<Vec<Result<CreatedLiteLlmModel, LiteLlmClientError>>>,
        delete_results: Mutex<Vec<Result<(), LiteLlmClientError>>>,
        deleted: Mutex<Vec<LiteLlmDeleteTarget>>,
        created: Mutex<Vec<String>>,
    }

    impl MockLiteLlm {
        fn new(
            create_results: Vec<Result<CreatedLiteLlmModel, LiteLlmClientError>>,
            delete_results: Vec<Result<(), LiteLlmClientError>>,
        ) -> Self {
            Self {
                create_results: Mutex::new(create_results),
                delete_results: Mutex::new(delete_results),
                deleted: Mutex::new(Vec::new()),
                created: Mutex::new(Vec::new()),
            }
        }

        fn success_creates(names: &[&str]) -> Self {
            let creates = names
                .iter()
                .enumerate()
                .map(|(idx, name)| {
                    Ok(CreatedLiteLlmModel {
                        published_model_name: (*name).to_owned(),
                        litellm_model_id: Some(format!("litellm-id-{idx}")),
                    })
                })
                .collect();
            Self::new(creates, vec![Ok(()); names.len()])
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

    impl ProviderHealthLiteLlm for MockLiteLlm {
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
    }

    fn desired_config(name: &str, models: Vec<&str>, mesh_port: u16) -> ProviderDesiredConfig {
        ProviderDesiredConfig::try_new(
            name.to_string(),
            "http://10.0.0.2:11434".to_string(),
            "openai".to_string(),
            models.into_iter().map(str::to_string).collect(),
            Some("http://10.0.0.2:11434/health".to_string()),
            Some("sk-secret".to_string()),
            Some(mesh_port),
        )
        .expect("valid provider config")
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

    fn provider_health_row(db: &TestDb, provider_id: i64) -> (String, String, Option<String>) {
        db.connection()
            .query_row(
                "SELECT runtime_status, health_status, activation_error
                 FROM providers WHERE id = ?1",
                [provider_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("provider row")
    }

    fn healthy() -> ProviderHealth {
        ProviderHealth {
            healthy: true,
            status_message: None,
        }
    }

    fn unhealthy(message: &str) -> ProviderHealth {
        ProviderHealth {
            healthy: false,
            status_message: Some(message.to_owned()),
        }
    }

    #[test]
    fn unhealthy_to_healthy_creates_missing_litellm_models() {
        let db = TestDb::new();
        let provider_id = seed_active_provider(
            &db,
            "alice-workstation",
            "ollama",
            &["llama3", "mistral"],
            HEALTH_UNHEALTHY,
            RUNTIME_UNAVAILABLE,
            true,
        );
        let litellm = MockLiteLlm::success_creates(&[
            "alice-workstation/ollama/llama3",
            "alice-workstation/ollama/mistral",
        ]);

        let outcome = reconcile_provider_health(
            db.connection(),
            &litellm,
            "alice-workstation",
            "ollama",
            &healthy(),
            T1,
        )
        .expect("reconcile");

        assert_eq!(outcome.transition, ProviderHealthTransition::Create);
        assert!(outcome.visibility_matches_health);
        assert_eq!(litellm_count(&db, provider_id), 2);
        assert_eq!(litellm.take_created().len(), 2);
        let (runtime_status, health_status, _) = provider_health_row(&db, provider_id);
        assert_eq!(runtime_status, RUNTIME_ACTIVE);
        assert_eq!(health_status, HEALTH_HEALTHY);
    }

    #[test]
    fn healthy_to_unhealthy_deletes_all_litellm_models() {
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
        seed_litellm_model(
            &db,
            provider_id,
            "llama3",
            "alice-workstation",
            "ollama",
            "litellm-id-0",
            T0,
        );
        seed_litellm_model(
            &db,
            provider_id,
            "mistral",
            "alice-workstation",
            "ollama",
            "litellm-id-1",
            T0,
        );
        let litellm = MockLiteLlm::new(vec![], vec![Ok(()), Ok(())]);

        let outcome = reconcile_provider_health(
            db.connection(),
            &litellm,
            "alice-workstation",
            "ollama",
            &unhealthy("connection refused"),
            T1,
        )
        .expect("reconcile");

        assert_eq!(outcome.transition, ProviderHealthTransition::Delete);
        assert!(outcome.visibility_matches_health);
        assert_eq!(litellm_count(&db, provider_id), 0);
        assert_eq!(litellm.take_deleted().len(), 2);
        let (runtime_status, health_status, activation_error) =
            provider_health_row(&db, provider_id);
        assert_eq!(runtime_status, RUNTIME_UNAVAILABLE);
        assert_eq!(health_status, HEALTH_UNHEALTHY);
        assert_eq!(activation_error.as_deref(), Some("connection refused"));
    }

    #[test]
    fn repeated_same_health_heartbeat_is_noop() {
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
        let litellm = MockLiteLlm::new(vec![], vec![]);

        let outcome = reconcile_provider_health(
            db.connection(),
            &litellm,
            "alice-workstation",
            "ollama",
            &healthy(),
            T1,
        )
        .expect("reconcile");

        assert_eq!(outcome.transition, ProviderHealthTransition::NoOp);
        assert!(outcome.visibility_matches_health);
        assert_eq!(litellm_count(&db, provider_id), 1);
        assert!(litellm.take_created().is_empty());
        assert!(litellm.take_deleted().is_empty());
    }

    #[test]
    fn changed_params_trigger_delete_recreate() {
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

        let litellm = MockLiteLlm::success_creates(&["alice-workstation/ollama/llama3"]);

        let outcome = reconcile_provider_health(
            db.connection(),
            &litellm,
            "alice-workstation",
            "ollama",
            &healthy(),
            T1,
        )
        .expect("reconcile");

        assert_eq!(outcome.transition, ProviderHealthTransition::DeleteRecreate);
        assert!(outcome.visibility_matches_health);
        assert_eq!(litellm.take_deleted().len(), 1);
        assert_eq!(litellm.take_created(), vec!["alice-workstation/ollama/llama3"]);
        let litellm_id: String = db
            .connection()
            .query_row(
                "SELECT litellm_model_id FROM litellm_models WHERE published_model_name = ?1",
                ["alice-workstation/ollama/llama3"],
                |row| row.get(0),
            )
            .expect("litellm row");
        assert_eq!(litellm_id, "litellm-id-0");
    }

    #[test]
    fn healthy_report_for_inactive_provider_does_not_create_models() {
        let db = TestDb::new();
        let provider_id = seed_active_provider(
            &db,
            "alice-workstation",
            "ollama",
            &["llama3"],
            HEALTH_UNHEALTHY,
            RUNTIME_INACTIVE,
            false,
        );
        let litellm = MockLiteLlm::success_creates(&["alice-workstation/ollama/llama3"]);

        let outcome = reconcile_provider_health(
            db.connection(),
            &litellm,
            "alice-workstation",
            "ollama",
            &healthy(),
            T1,
        )
        .expect("reconcile");

        assert_eq!(outcome.transition, ProviderHealthTransition::NoOp);
        assert_eq!(litellm_count(&db, provider_id), 0);
        assert!(litellm.take_created().is_empty());
    }

    #[test]
    fn litellm_create_failure_rolls_back_and_marks_unavailable() {
        let db = TestDb::new();
        let provider_id = seed_active_provider(
            &db,
            "alice-workstation",
            "ollama",
            &["llama3", "mistral"],
            HEALTH_UNHEALTHY,
            RUNTIME_UNAVAILABLE,
            true,
        );
        let litellm = MockLiteLlm::new(
            vec![
                Ok(CreatedLiteLlmModel {
                    published_model_name: "alice-workstation/ollama/llama3".to_owned(),
                    litellm_model_id: Some("litellm-id-0".to_owned()),
                }),
                Err(LiteLlmClientError::Unavailable),
            ],
            vec![Ok(())],
        );

        let err = reconcile_provider_health(
            db.connection(),
            &litellm,
            "alice-workstation",
            "ollama",
            &healthy(),
            T1,
        )
        .expect_err("create failure");

        assert!(matches!(err, ProviderHealthError::LiteLlmCreate(_)));
        assert_eq!(litellm_count(&db, provider_id), 0);
        let (runtime_status, health_status, activation_error) =
            provider_health_row(&db, provider_id);
        assert_eq!(runtime_status, RUNTIME_UNAVAILABLE);
        assert_eq!(health_status, HEALTH_UNHEALTHY);
        assert!(activation_error.is_some());
    }

    #[test]
    fn unknown_agent_returns_agent_name_not_found() {
        let db = TestDb::new();
        let litellm = MockLiteLlm::new(vec![], vec![]);

        let err = reconcile_provider_health(
            db.connection(),
            &litellm,
            "missing-agent",
            "ollama",
            &healthy(),
            T1,
        )
        .expect_err("missing agent");

        assert!(matches!(err, ProviderHealthError::AgentNameNotFound));
    }

    #[test]
    fn unknown_provider_returns_provider_not_found() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        db.seed_agent("alice-workstation", operator_id);
        let litellm = MockLiteLlm::new(vec![], vec![]);

        let err = reconcile_provider_health(
            db.connection(),
            &litellm,
            "alice-workstation",
            "missing",
            &healthy(),
            T1,
        )
        .expect_err("missing provider");

        assert!(matches!(err, ProviderHealthError::ProviderNotFound));
    }

    #[test]
    fn unhealthy_transition_preserves_provider_row_and_port() {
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
        let litellm = MockLiteLlm::new(vec![], vec![Ok(())]);

        reconcile_provider_health(
            db.connection(),
            &litellm,
            "alice-workstation",
            "ollama",
            &unhealthy("down"),
            T1,
        )
        .expect("reconcile");

        let (base_url, assigned_port, desired_active, api_key): (String, i64, i64, String) = db
            .connection()
            .query_row(
                "SELECT base_url, assigned_mesh_port, desired_active, api_key
                 FROM providers WHERE id = ?1",
                [provider_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .expect("provider preserved");
        assert_eq!(base_url, "http://10.0.0.2:11434");
        assert_eq!(assigned_port, 21_010);
        assert_eq!(desired_active, 1);
        assert_eq!(api_key, "sk-secret");
    }

    #[test]
    fn desired_state_upsert_visible_via_repo() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        db.seed_agent("alice-workstation", operator_id);
        ProviderRepo::new(db.connection())
            .upsert_desired_providers(
                "alice-workstation",
                &[desired_config("ollama", vec!["llama3"], 21_010)],
                T0,
            )
            .expect("upsert");

        let listed = ProviderRepo::new(db.connection())
            .list_desired_providers("alice-workstation")
            .expect("list");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].provider_name, "ollama");
    }
