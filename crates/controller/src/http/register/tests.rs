    use super::*;
    use crate::litellm::LiteLlmDeleteTarget;
    use crate::providers::ProviderRepo;
    use crate::testutil::{test_config, TestDb};
    use crate::tokens::TokenService;
    use crate::FixedClock;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use common::ProviderDesiredConfig;
    use http_body_util::BodyExt;
    use rusqlite::params;
    use serde_json::Value;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tower::ServiceExt;

    const T0: &str = "2026-06-24T12:00:00.000000Z";

    struct MockLiteLlm {
        create_results: Mutex<Vec<Result<CreatedLiteLlmModel, LiteLlmClientError>>>,
        calls: Arc<AtomicUsize>,
    }

    impl MockLiteLlm {
        fn success_for_models(model_names: &[&str]) -> (Self, Arc<AtomicUsize>) {
            let calls = Arc::new(AtomicUsize::new(0));
            let results = model_names
                .iter()
                .enumerate()
                .map(|(idx, name)| {
                    Ok(CreatedLiteLlmModel {
                        published_model_name: (*name).to_owned(),
                        litellm_model_id: Some(format!("litellm-id-{idx}")),
                    })
                })
                .collect();

            (
                Self {
                    create_results: Mutex::new(results),
                    calls: Arc::clone(&calls),
                },
                calls,
            )
        }

        fn failure(err: LiteLlmClientError) -> Self {
            Self {
                create_results: Mutex::new(vec![Err(err)]),
                calls: Arc::new(AtomicUsize::new(0)),
            }
        }
    }

    impl LiteLlmModelRegistrar for MockLiteLlm {
        fn create_model(
            &self,
            payload: &LiteLlmModelPayload,
        ) -> Result<CreatedLiteLlmModel, LiteLlmClientError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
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

    impl LiteLlmDeleter for MockLiteLlm {
        fn delete_model(&self, _target: LiteLlmDeleteTarget) -> Result<(), LiteLlmClientError> {
            Ok(())
        }
    }

    fn seed_healthy_reconciliation(db: &TestDb) {
        db.connection()
            .execute(
                "INSERT INTO reconciliation_state (status, last_success_at, updated_at)
                 VALUES ('healthy', ?1, ?1)",
                [T0],
            )
            .expect("seed healthy reconciliation");
    }

    fn test_app(db: &TestDb, litellm: Arc<dyn LiteLlmRegistrationBoundary>) -> Router {
        seed_healthy_reconciliation(db);
        let config = test_config(db.canonical_path());
        register_router(RegisterAppState {
            config,
            db: Arc::new(Mutex::new(db.open_second_handle())),
            clock: Arc::new(FixedClock::new(T0)),
            litellm,
        })
    }

    async fn json_body(response: axum::response::Response) -> Value {
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes();
        serde_json::from_slice(&bytes).expect("json body")
    }

    fn auth_header(token: &str) -> String {
        format!("Bearer {token}")
    }

    fn seed_token(db: &TestDb, oidc_subject: &str, agent_name: &str) -> String {
        TokenService::new(db.connection(), "test-pepper")
            .create_token(oidc_subject, agent_name)
            .expect("create token")
            .plaintext_token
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

    fn activated_provider_json(
        name: &str,
        mesh_port: u16,
        models: &[&str],
        healthy: bool,
        status: &str,
        status_message: Option<&str>,
    ) -> Value {
        let mut provider = serde_json::json!({
            "provider_name": name,
            "mesh_port": mesh_port,
            "litellm_adapter": "openai",
            "models": models,
            "health": {
                "healthy": healthy,
            },
            "activation_status": status,
        });
        if let Some(message) = status_message {
            provider["health"]["status_message"] = serde_json::json!(message);
        }
        provider
    }

    fn register_request(agent_name: &str, mesh_ip: &str, providers: Vec<Value>) -> String {
        serde_json::json!({
            "agent_name": agent_name,
            "mesh_ip": mesh_ip,
            "providers": providers,
        })
        .to_string()
    }

    fn seed_provider_plan(db: &TestDb, agent_name: &str, providers: Vec<ProviderDesiredConfig>) {
        ProviderRepo::new(db.connection())
            .upsert_desired_providers(agent_name, &providers, T0)
            .expect("provider plan");

        let config = test_config(db.canonical_path());
        crate::providers::PortAllocator::new(&config, db.connection())
            .plan_ports(agent_name, T0)
            .expect("allocate ports");
    }

    fn runtime_status(db: &TestDb, agent_id: i64, name: &str) -> String {
        db.connection()
            .query_row(
                "SELECT runtime_status FROM providers WHERE agent_id = ?1 AND name = ?2",
                params![agent_id, name],
                |row| row.get(0),
            )
            .expect("runtime status")
    }

    fn litellm_model_count(db: &TestDb) -> i64 {
        db.connection()
            .query_row("SELECT COUNT(*) FROM litellm_models", [], |row| row.get(0))
            .expect("count")
    }

    #[tokio::test]
    async fn register_active_healthy_returns_204_and_creates_litellm_models() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        seed_provider_plan(
            &db,
            "alice-workstation",
            vec![desired_config("ollama", vec!["llama3", "mistral"], 21_000)],
        );
        let token = seed_token(&db, "sub-alice", "alice-workstation");
        let (litellm, calls) = MockLiteLlm::success_for_models(&[
            "alice-workstation/ollama/llama3",
            "alice-workstation/ollama/mistral",
        ]);
        let app = test_app(&db, Arc::new(litellm));

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/register")
                    .header("content-type", "application/json")
                    .header("authorization", auth_header(&token))
                    .body(Body::from(register_request(
                        "alice-workstation",
                        "100.64.0.5",
                        vec![activated_provider_json(
                            "ollama",
                            21_000,
                            &["llama3", "mistral"],
                            true,
                            "Active",
                            None,
                        )],
                    )))
                    .unwrap(),
            )
            .await
            .expect("register");

        assert_eq!(resp.status(), StatusCode::NO_CONTENT);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(runtime_status(&db, agent_id, "ollama"), "active");
        assert_eq!(litellm_model_count(&db), 2);
    }

    #[tokio::test]
    async fn register_invalid_agent_name_returns_400() {
        let db = TestDb::new();
        db.seed_operator("sub-alice", "Alice");
        let token = seed_token(&db, "sub-alice", "alice-workstation");
        let (litellm, _) = MockLiteLlm::success_for_models(&[]);
        let app = test_app(&db, Arc::new(litellm));

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/register")
                    .header("content-type", "application/json")
                    .header("authorization", auth_header(&token))
                    .body(Body::from(register_request(
                        "Bad_Name",
                        "100.64.0.5",
                        vec![activated_provider_json(
                            "ollama",
                            21_000,
                            &["llama3"],
                            true,
                            "Active",
                            None,
                        )],
                    )))
                    .unwrap(),
            )
            .await
            .expect("register");

        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        let body = json_body(resp).await;
        assert_eq!(body["error"]["code"], "invalid_agent_name");
    }

    #[tokio::test]
    async fn register_missing_bearer_returns_401() {
        let db = TestDb::new();
        let (litellm, _) = MockLiteLlm::success_for_models(&[]);
        let app = test_app(&db, Arc::new(litellm));

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/register")
                    .header("content-type", "application/json")
                    .body(Body::from(register_request(
                        "alice-workstation",
                        "100.64.0.5",
                        vec![activated_provider_json(
                            "ollama",
                            21_000,
                            &["llama3"],
                            true,
                            "Active",
                            None,
                        )],
                    )))
                    .unwrap(),
            )
            .await
            .expect("register");

        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            json_body(resp).await["error"]["code"],
            INVALID_AGENT_TOKEN_CODE
        );
    }

    #[tokio::test]
    async fn register_agent_name_mismatch_returns_403() {
        let db = TestDb::new();
        db.seed_operator("sub-alice", "Alice");
        let token = seed_token(&db, "sub-alice", "alice-workstation");
        let (litellm, _) = MockLiteLlm::success_for_models(&[]);
        let app = test_app(&db, Arc::new(litellm));

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/register")
                    .header("content-type", "application/json")
                    .header("authorization", auth_header(&token))
                    .body(Body::from(register_request(
                        "other-workstation",
                        "100.64.0.5",
                        vec![activated_provider_json(
                            "ollama",
                            21_000,
                            &["llama3"],
                            true,
                            "Active",
                            None,
                        )],
                    )))
                    .unwrap(),
            )
            .await
            .expect("register");

        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            json_body(resp).await["error"]["code"],
            "agent_name_mismatch"
        );
    }

    #[tokio::test]
    async fn register_duplicate_provider_names_returns_400() {
        let db = TestDb::new();
        db.seed_operator("sub-alice", "Alice");
        let token = seed_token(&db, "sub-alice", "alice-workstation");
        let (litellm, _) = MockLiteLlm::success_for_models(&[]);
        let app = test_app(&db, Arc::new(litellm));

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/register")
                    .header("content-type", "application/json")
                    .header("authorization", auth_header(&token))
                    .body(Body::from(register_request(
                        "alice-workstation",
                        "100.64.0.5",
                        vec![
                            activated_provider_json(
                                "ollama",
                                21_000,
                                &["llama3"],
                                true,
                                "Active",
                                None,
                            ),
                            activated_provider_json(
                                "ollama",
                                21_001,
                                &["mistral"],
                                true,
                                "Active",
                                None,
                            ),
                        ],
                    )))
                    .unwrap(),
            )
            .await
            .expect("register");

        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            json_body(resp).await["error"]["code"],
            "duplicate_provider_names"
        );
    }

    #[tokio::test]
    async fn register_malformed_mesh_ip_returns_400() {
        let db = TestDb::new();
        db.seed_operator("sub-alice", "Alice");
        let token = seed_token(&db, "sub-alice", "alice-workstation");
        let (litellm, _) = MockLiteLlm::success_for_models(&[]);
        let app = test_app(&db, Arc::new(litellm));

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/register")
                    .header("content-type", "application/json")
                    .header("authorization", auth_header(&token))
                    .body(Body::from(register_request(
                        "alice-workstation",
                        "not-an-ip",
                        vec![activated_provider_json(
                            "ollama",
                            21_000,
                            &["llama3"],
                            true,
                            "Active",
                            None,
                        )],
                    )))
                    .unwrap(),
            )
            .await
            .expect("register");

        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            json_body(resp).await["error"]["code"],
            "malformed_mesh_ip"
        );
    }

    #[tokio::test]
    async fn register_unknown_provider_returns_409_without_partial_persist() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        seed_provider_plan(
            &db,
            "alice-workstation",
            vec![desired_config("ollama", vec!["llama3"], 21_000)],
        );
        let token = seed_token(&db, "sub-alice", "alice-workstation");
        let (litellm, calls) = MockLiteLlm::success_for_models(&[]);
        let app = test_app(&db, Arc::new(litellm));

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/register")
                    .header("content-type", "application/json")
                    .header("authorization", auth_header(&token))
                    .body(Body::from(register_request(
                        "alice-workstation",
                        "100.64.0.5",
                        vec![activated_provider_json(
                            "missing",
                            21_000,
                            &["llama3"],
                            true,
                            "Active",
                            None,
                        )],
                    )))
                    .unwrap(),
            )
            .await
            .expect("register");

        assert_eq!(resp.status(), StatusCode::CONFLICT);
        assert_eq!(
            json_body(resp).await["error"]["code"],
            "registration_plan_mismatch"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(runtime_status(&db, agent_id, "ollama"), "inactive");
        assert_eq!(litellm_model_count(&db), 0);
    }

    #[tokio::test]
    async fn register_mesh_port_mismatch_returns_409_without_partial_persist() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        seed_provider_plan(
            &db,
            "alice-workstation",
            vec![desired_config("ollama", vec!["llama3"], 21_000)],
        );
        let token = seed_token(&db, "sub-alice", "alice-workstation");
        let (litellm, calls) = MockLiteLlm::success_for_models(&[]);
        let app = test_app(&db, Arc::new(litellm));

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/register")
                    .header("content-type", "application/json")
                    .header("authorization", auth_header(&token))
                    .body(Body::from(register_request(
                        "alice-workstation",
                        "100.64.0.5",
                        vec![activated_provider_json(
                            "ollama",
                            21_099,
                            &["llama3"],
                            true,
                            "Active",
                            None,
                        )],
                    )))
                    .unwrap(),
            )
            .await
            .expect("register");

        assert_eq!(resp.status(), StatusCode::CONFLICT);
        assert_eq!(
            json_body(resp).await["error"]["code"],
            "registration_plan_mismatch"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(runtime_status(&db, agent_id, "ollama"), "inactive");
    }

    #[tokio::test]
    async fn register_active_unhealthy_persists_without_litellm() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        seed_provider_plan(
            &db,
            "alice-workstation",
            vec![desired_config("ollama", vec!["llama3"], 21_000)],
        );
        let token = seed_token(&db, "sub-alice", "alice-workstation");
        let (litellm, calls) = MockLiteLlm::success_for_models(&[]);
        let app = test_app(&db, Arc::new(litellm));

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/register")
                    .header("content-type", "application/json")
                    .header("authorization", auth_header(&token))
                    .body(Body::from(register_request(
                        "alice-workstation",
                        "100.64.0.5",
                        vec![activated_provider_json(
                            "ollama",
                            21_000,
                            &["llama3"],
                            false,
                            "Active",
                            Some("connection refused"),
                        )],
                    )))
                    .unwrap(),
            )
            .await
            .expect("register");

        assert_eq!(resp.status(), StatusCode::NO_CONTENT);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(runtime_status(&db, agent_id, "ollama"), "unavailable");
        assert_eq!(litellm_model_count(&db), 0);
    }

    #[tokio::test]
    async fn register_activation_failed_persists_without_litellm() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        seed_provider_plan(
            &db,
            "alice-workstation",
            vec![desired_config("ollama", vec!["llama3"], 21_000)],
        );
        let token = seed_token(&db, "sub-alice", "alice-workstation");
        let (litellm, calls) = MockLiteLlm::success_for_models(&[]);
        let app = test_app(&db, Arc::new(litellm));

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/register")
                    .header("content-type", "application/json")
                    .header("authorization", auth_header(&token))
                    .body(Body::from(register_request(
                        "alice-workstation",
                        "100.64.0.5",
                        vec![activated_provider_json(
                            "ollama",
                            21_000,
                            &["llama3"],
                            false,
                            "ActivationFailed",
                            Some("bind EADDRINUSE"),
                        )],
                    )))
                    .unwrap(),
            )
            .await
            .expect("register");

        assert_eq!(resp.status(), StatusCode::NO_CONTENT);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(runtime_status(&db, agent_id, "ollama"), "unavailable");
    }

    #[tokio::test]
    async fn register_mixed_providers_returns_204() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        seed_provider_plan(
            &db,
            "alice-workstation",
            vec![
                desired_config("ollama", vec!["llama3"], 21_000),
                desired_config("vllm", vec!["mistral"], 21_001),
            ],
        );
        let token = seed_token(&db, "sub-alice", "alice-workstation");
        let (litellm, calls) =
            MockLiteLlm::success_for_models(&["alice-workstation/ollama/llama3"]);
        let app = test_app(&db, Arc::new(litellm));

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/register")
                    .header("content-type", "application/json")
                    .header("authorization", auth_header(&token))
                    .body(Body::from(register_request(
                        "alice-workstation",
                        "100.64.0.5",
                        vec![
                            activated_provider_json(
                                "ollama",
                                21_000,
                                &["llama3"],
                                true,
                                "Active",
                                None,
                            ),
                            activated_provider_json(
                                "vllm",
                                21_001,
                                &["mistral"],
                                false,
                                "ActivationFailed",
                                Some("bind failed"),
                            ),
                        ],
                    )))
                    .unwrap(),
            )
            .await
            .expect("register");

        assert_eq!(resp.status(), StatusCode::NO_CONTENT);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(runtime_status(&db, agent_id, "ollama"), "active");
        assert_eq!(runtime_status(&db, agent_id, "vllm"), "unavailable");
        assert_eq!(litellm_model_count(&db), 1);
    }

    #[tokio::test]
    async fn register_reconciliation_degraded_returns_503() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        db.seed_agent("alice-workstation", operator_id);
        seed_provider_plan(
            &db,
            "alice-workstation",
            vec![desired_config("ollama", vec!["llama3"], 21_000)],
        );
        let token = seed_token(&db, "sub-alice", "alice-workstation");
        let (litellm, calls) = MockLiteLlm::success_for_models(&[]);
        let app = test_app(&db, Arc::new(litellm));
        db.connection()
            .execute(
                "INSERT INTO reconciliation_state (status, last_error, updated_at)
                 VALUES ('degraded', 'LiteLLM unavailable', ?1)",
                [T0],
            )
            .expect("seed degraded reconciliation");

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/register")
                    .header("content-type", "application/json")
                    .header("authorization", auth_header(&token))
                    .body(Body::from(register_request(
                        "alice-workstation",
                        "100.64.0.5",
                        vec![activated_provider_json(
                            "ollama",
                            21_000,
                            &["llama3"],
                            true,
                            "Active",
                            None,
                        )],
                    )))
                    .unwrap(),
            )
            .await
            .expect("register");

        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            json_body(resp).await["error"]["code"],
            RECONCILIATION_DEGRADED_CODE
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn register_litellm_failure_marks_provider_unavailable() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        seed_provider_plan(
            &db,
            "alice-workstation",
            vec![desired_config("ollama", vec!["llama3"], 21_000)],
        );
        let token = seed_token(&db, "sub-alice", "alice-workstation");
        let litellm = MockLiteLlm::failure(LiteLlmClientError::Unavailable);
        let app = test_app(&db, Arc::new(litellm));

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/register")
                    .header("content-type", "application/json")
                    .header("authorization", auth_header(&token))
                    .body(Body::from(register_request(
                        "alice-workstation",
                        "100.64.0.5",
                        vec![activated_provider_json(
                            "ollama",
                            21_000,
                            &["llama3"],
                            true,
                            "Active",
                            None,
                        )],
                    )))
                    .unwrap(),
            )
            .await
            .expect("register");

        assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(runtime_status(&db, agent_id, "ollama"), "unavailable");
        assert_eq!(litellm_model_count(&db), 0);
    }
