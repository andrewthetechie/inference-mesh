    use std::collections::HashSet;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    use common::{
        ActivatedProvider, ProviderActivationStatus, ProviderHealth, ProviderPlanAssignment,
        ProviderPlanResponse, RegisterProvidersRequest,
    };

    use crate::config::{
        validate_config, AgentConfig, ControllerConfig, NetbirdConfig, ProviderConfig,
    };
    use crate::controller::AgentControllerError;
    use crate::health::test_support::{FakeHealthClient, FakeResponse};
    use crate::health::{check_provider_health_with_client, ProviderHealthResult};
    use crate::netbird::test_support::{netbird_session_for_test, FakeProxyState, FakeSessionHandle};
    use crate::proxy::{
        start_proxies, PlannedStartupState, ProxyActivationStatus, ProxyStartupState,
        ProviderActivationResult,
    };
    use crate::register::{register_activated_providers, RegisteredStartupState};
    use crate::token::agent_token_for_test;

    use super::*;

    const MESH_IP: &str = "100.64.0.42";
    const VALID_TOKEN: &str =
        "llmr_agent_deadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef";

    #[derive(Debug, Default)]
    struct FakeShutdown {
        requested: AtomicBool,
    }

    impl FakeShutdown {
        fn request(&self) {
            self.requested.store(true, Ordering::SeqCst);
        }
    }

    impl ShutdownSignal for FakeShutdown {
        fn is_shutdown_requested(&self) -> bool {
            self.requested.load(Ordering::SeqCst)
        }
    }

    #[derive(Debug, Default)]
    struct RecordingSleeper {
        sleeps: Mutex<Vec<Duration>>,
    }

    impl RecordingSleeper {
        fn sleeps(&self) -> Vec<Duration> {
            self.sleeps.lock().expect("lock").clone()
        }
    }

    impl HeartbeatSleeper for RecordingSleeper {
        fn sleep(&self, duration: Duration, shutdown: &dyn ShutdownSignal) -> bool {
            self.sleeps.lock().expect("lock").push(duration);
            shutdown.is_shutdown_requested()
        }
    }

    #[derive(Debug)]
    struct RecordingHeartbeatController {
        calls: Mutex<Vec<HeartbeatRequest>>,
        results: Mutex<Vec<Result<(), AgentControllerError>>>,
    }

    impl RecordingHeartbeatController {
        fn always_ok() -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                results: Mutex::new(vec![Ok(())]),
            }
        }

        fn with_results(results: Vec<Result<(), AgentControllerError>>) -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                results: Mutex::new(results),
            }
        }

        fn calls(&self) -> Vec<HeartbeatRequest> {
            self.calls.lock().expect("lock").clone()
        }

        fn call_count(&self) -> usize {
            self.calls.lock().expect("lock").len()
        }

        fn next_result(&self) -> Result<(), AgentControllerError> {
            let mut results = self.results.lock().expect("lock");
            if results.len() > 1 {
                results.remove(0)
            } else {
                results[0].clone()
            }
        }
    }

    impl AgentController for RecordingHeartbeatController {
        fn enroll(
            &self,
            _agent_name: &str,
            _token: &str,
        ) -> Result<common::EnrollResponse, AgentControllerError> {
            unimplemented!("not used in heartbeat tests")
        }

        fn request_provider_plan(
            &self,
            _token: &str,
            _request: &common::ProviderPlanRequest,
        ) -> Result<ProviderPlanResponse, AgentControllerError> {
            unimplemented!("not used in heartbeat tests")
        }

        fn register_providers(
            &self,
            _token: &str,
            _request: &RegisterProvidersRequest,
        ) -> Result<(), AgentControllerError> {
            unimplemented!("not used in heartbeat tests")
        }

        fn heartbeat(
            &self,
            _token: &str,
            request: &HeartbeatRequest,
        ) -> Result<(), AgentControllerError> {
            self.calls
                .lock()
                .expect("lock")
                .push(request.clone());
            self.next_result()
        }

        fn deregister(
            &self,
            _token: &str,
            _request: &common::DeregisterAgentRequest,
        ) -> Result<(), AgentControllerError> {
            unimplemented!("not used in heartbeat tests")
        }
    }

    #[derive(Debug, Default)]
    struct CountingHealthChecker {
        refresh_count: Mutex<usize>,
        client: FakeHealthClient,
    }

    impl CountingHealthChecker {
        fn refresh_count(&self) -> usize {
            *self.refresh_count.lock().expect("lock")
        }
    }

    impl ProviderHealthChecker for CountingHealthChecker {
        fn refresh(
            &self,
            proxy_state: &ProxyStartupState,
        ) -> Result<Vec<ProviderHealthResult>, ProviderHealthError> {
            *self.refresh_count.lock().expect("lock") += 1;
            refresh_provider_health(proxy_state, &self.client)
        }
    }

    fn provider(
        name: &str,
        base_url: &str,
        health_url: Option<&str>,
        models: &[&str],
    ) -> ProviderConfig {
        ProviderConfig {
            name: name.to_owned(),
            base_url: base_url.to_owned(),
            litellm_adapter: "openai".to_owned(),
            models: models.iter().map(|m| (*m).to_owned()).collect(),
            health_url: health_url.map(str::to_owned),
            api_key: None,
            mesh_port: None,
        }
    }

    fn validated_config(providers: Vec<ProviderConfig>) -> crate::config::ValidatedAgentConfig {
        validate_config(AgentConfig {
            agent_name: "alice-workstation".to_owned(),
            agent_token_path: PathBuf::from("/etc/llm-router/agent-token"),
            agent_state_dir: PathBuf::from("/var/lib/llm-router-agent"),
            controller: ControllerConfig {
                public_url: "https://controller.example.com".to_owned(),
                mesh_url: "http://100.64.0.1:7700".to_owned(),
            },
            netbird: NetbirdConfig {
                management_url: "https://netbird.example.com".to_owned(),
            },
            providers,
        })
        .expect("validate config")
    }

    fn proxy_state(
        providers: Vec<ProviderConfig>,
        assignments: Vec<ProviderPlanAssignment>,
        proxy_state: Arc<FakeProxyState>,
    ) -> ProxyStartupState {
        let planned = PlannedStartupState {
            config: validated_config(providers),
            token: agent_token_for_test(VALID_TOKEN),
            netbird_session: netbird_session_for_test(
                MESH_IP.parse().expect("ip"),
                Box::new(FakeSessionHandle::new(
                    MESH_IP.parse().expect("ip"),
                    proxy_state,
                )),
            ),
            provider_plan: ProviderPlanResponse {
                assignments,
                rejections: vec![],
                ..Default::default()
            },
        };
        start_proxies(planned).expect("proxies start")
    }

    fn activation(
        name: &str,
        status: ProxyActivationStatus,
        error: Option<&str>,
    ) -> ProviderActivationResult {
        ProviderActivationResult {
            provider_name: name.to_owned(),
            mesh_port: 18080,
            litellm_adapter: "openai".to_owned(),
            models: vec!["model-a".to_owned()],
            activation_status: status,
            activation_error: error.map(str::to_owned),
        }
    }

    fn proxy_state_from_activations(
        providers: Vec<ProviderConfig>,
        activations: Vec<ProviderActivationResult>,
    ) -> ProxyStartupState {
        ProxyStartupState {
            planned: PlannedStartupState {
                config: validated_config(providers),
                token: agent_token_for_test(VALID_TOKEN),
                netbird_session: netbird_session_for_test(
                    MESH_IP.parse().expect("ip"),
                    Box::new(FakeSessionHandle::new(
                        MESH_IP.parse().expect("ip"),
                        Arc::new(FakeProxyState::default()),
                    )),
                ),
                provider_plan: ProviderPlanResponse {
                    assignments: activations
                        .iter()
                        .map(|a| ProviderPlanAssignment {
                            provider_name: a.provider_name.clone(),
                            mesh_port: a.mesh_port,
                        })
                        .collect(),
                    rejections: vec![],
                    ..Default::default()
                },
            },
            activations,
        }
    }

    fn registered_from_proxy(proxy: ProxyStartupState, client: &FakeHealthClient) -> RegisteredStartupState {
        let health = check_provider_health_with_client(proxy, client).expect("health");
        let token = health.proxy.planned.token.clone();
        struct NoopRegister;
        impl AgentController for NoopRegister {
            fn enroll(
                &self,
                _agent_name: &str,
                _token: &str,
            ) -> Result<common::EnrollResponse, AgentControllerError> {
                unimplemented!()
            }
            fn request_provider_plan(
                &self,
                _token: &str,
                _request: &common::ProviderPlanRequest,
            ) -> Result<ProviderPlanResponse, AgentControllerError> {
                unimplemented!()
            }
            fn register_providers(
                &self,
                _token: &str,
                _request: &RegisterProvidersRequest,
            ) -> Result<(), AgentControllerError> {
                Ok(())
            }
            fn heartbeat(
                &self,
                _token: &str,
                _request: &HeartbeatRequest,
            ) -> Result<(), AgentControllerError> {
                unimplemented!()
            }
            fn deregister(
                &self,
                _token: &str,
                _request: &common::DeregisterAgentRequest,
            ) -> Result<(), AgentControllerError> {
                unimplemented!()
            }
        }
        register_activated_providers(health, &NoopRegister, &token).expect("register")
    }

    #[derive(Debug, Default)]
    struct ShutdownAfterSleeps {
        sleeps: Mutex<Vec<Duration>>,
        stop_after: usize,
    }

    impl ShutdownAfterSleeps {
        fn stop_after_sleeps(stop_after: usize) -> Self {
            Self {
                sleeps: Mutex::new(Vec::new()),
                stop_after,
            }
        }

        fn sleeps(&self) -> Vec<Duration> {
            self.sleeps.lock().expect("lock").clone()
        }
    }

    impl HeartbeatSleeper for ShutdownAfterSleeps {
        fn sleep(&self, duration: Duration, _shutdown: &dyn ShutdownSignal) -> bool {
            self.sleeps.lock().expect("lock").push(duration);
            self.sleeps.lock().expect("lock").len() >= self.stop_after
        }
    }

    #[derive(Default)]
    struct EventLog(Mutex<Vec<&'static str>>);

    struct LoggingSleeper {
        log: Arc<EventLog>,
        stop_after: usize,
        sleeps: Mutex<Vec<Duration>>,
    }

    impl LoggingSleeper {
        fn stop_after_sleeps(stop_after: usize, log: Arc<EventLog>) -> Self {
            Self {
                log,
                stop_after,
                sleeps: Mutex::new(Vec::new()),
            }
        }

        fn events(&self) -> Vec<&'static str> {
            self.log.0.lock().expect("lock").clone()
        }
    }

    impl HeartbeatSleeper for LoggingSleeper {
        fn sleep(&self, duration: Duration, _shutdown: &dyn ShutdownSignal) -> bool {
            self.log.0.lock().expect("lock").push("sleep");
            self.sleeps.lock().expect("lock").push(duration);
            self.sleeps.lock().expect("lock").len() >= self.stop_after
        }
    }

    struct LoggingHeartbeatController {
        log: Arc<EventLog>,
        inner: RecordingHeartbeatController,
    }

    impl LoggingHeartbeatController {
        fn always_ok(log: Arc<EventLog>) -> Self {
            Self {
                log,
                inner: RecordingHeartbeatController::always_ok(),
            }
        }

        fn call_count(&self) -> usize {
            self.inner.call_count()
        }
    }

    impl AgentController for LoggingHeartbeatController {
        fn enroll(
            &self,
            agent_name: &str,
            token: &str,
        ) -> Result<common::EnrollResponse, AgentControllerError> {
            self.inner.enroll(agent_name, token)
        }

        fn request_provider_plan(
            &self,
            token: &str,
            request: &common::ProviderPlanRequest,
        ) -> Result<ProviderPlanResponse, AgentControllerError> {
            self.inner.request_provider_plan(token, request)
        }

        fn register_providers(
            &self,
            token: &str,
            request: &RegisterProvidersRequest,
        ) -> Result<(), AgentControllerError> {
            self.inner.register_providers(token, request)
        }

        fn heartbeat(
            &self,
            token: &str,
            request: &HeartbeatRequest,
        ) -> Result<(), AgentControllerError> {
            self.log.0.lock().expect("lock").push("heartbeat");
            self.inner.heartbeat(token, request)
        }

        fn deregister(
            &self,
            token: &str,
            request: &common::DeregisterAgentRequest,
        ) -> Result<(), AgentControllerError> {
            self.inner.deregister(token, request)
        }
    }

    fn run_ticks(
        registered: RegisteredStartupState,
        controller: &RecordingHeartbeatController,
        health_checker: &dyn ProviderHealthChecker,
        cadence: Duration,
        ticks: usize,
    ) -> HeartbeatLoopExit {
        let sleeper = ShutdownAfterSleeps::stop_after_sleeps(ticks + 1);
        run_heartbeat_loop_with_sleeper(
            registered,
            controller,
            health_checker,
            cadence,
            &FakeShutdown::default(),
            &sleeper,
        )
        .expect("heartbeat ticks")
    }

    #[test]
    fn first_heartbeat_after_one_full_cadence() {
        let fake = FakeHealthClient::new();
        let proxy = proxy_state(
            vec![provider("ollama", "http://10.0.0.1:11434", None, &["llama3"])],
            vec![ProviderPlanAssignment {
                provider_name: "ollama".into(),
                mesh_port: 18080,
            }],
            Arc::new(FakeProxyState::default()),
        );
        let registered = registered_from_proxy(proxy, &fake);
        let controller = RecordingHeartbeatController::always_ok();
        let health_checker = CountingHealthChecker::default();
        let shutdown = FakeShutdown::default();
        let sleeper = RecordingSleeper::default();
        let cadence = Duration::from_secs(60);

        shutdown.request();
        run_heartbeat_loop_with_sleeper(
            registered,
            &controller,
            &health_checker,
            cadence,
            &shutdown,
            &sleeper,
        )
        .expect("exit on shutdown");

        assert_eq!(controller.call_count(), 0);
        assert_eq!(health_checker.refresh_count(), 0);
        assert_eq!(sleeper.sleeps(), vec![cadence]);

        let log = Arc::new(EventLog::default());
        let proxy = proxy_state(
            vec![provider("ollama", "http://10.0.0.1:11434", None, &["llama3"])],
            vec![ProviderPlanAssignment {
                provider_name: "ollama".into(),
                mesh_port: 18080,
            }],
            Arc::new(FakeProxyState::default()),
        );
        let registered = registered_from_proxy(proxy, &fake);
        let controller = LoggingHeartbeatController::always_ok(Arc::clone(&log));
        let health_checker = CountingHealthChecker::default();
        let sleeper = LoggingSleeper::stop_after_sleeps(2, Arc::clone(&log));

        run_heartbeat_loop_with_sleeper(
            registered,
            &controller,
            &health_checker,
            cadence,
            &FakeShutdown::default(),
            &sleeper,
        )
        .expect("one tick");

        assert_eq!(controller.call_count(), 1);
        assert_eq!(health_checker.refresh_count(), 1);
        assert_eq!(sleeper.events(), vec!["sleep", "heartbeat", "sleep"]);
    }

    #[test]
    fn fixed_delay_between_ticks() {
        let fake = FakeHealthClient::new();
        let proxy = proxy_state(
            vec![provider("ollama", "http://10.0.0.1:11434", None, &["llama3"])],
            vec![ProviderPlanAssignment {
                provider_name: "ollama".into(),
                mesh_port: 18080,
            }],
            Arc::new(FakeProxyState::default()),
        );
        let registered = registered_from_proxy(proxy, &fake);
        let controller = RecordingHeartbeatController::always_ok();
        let health_checker = CountingHealthChecker::default();
        let cadence = Duration::from_secs(60);
        let sleeper = ShutdownAfterSleeps::stop_after_sleeps(3);

        run_heartbeat_loop_with_sleeper(
            registered,
            &controller,
            &health_checker,
            cadence,
            &FakeShutdown::default(),
            &sleeper,
        )
        .expect("two ticks");

        assert_eq!(controller.call_count(), 2);
        assert_eq!(health_checker.refresh_count(), 2);
        assert_eq!(sleeper.sleeps(), vec![cadence, cadence, cadence]);
    }

    #[test]
    fn refreshes_health_before_each_tick() {
        let fake = FakeHealthClient::new();
        let url = "http://10.0.0.1:11434/api/tags";
        fake.set_response(url, FakeResponse::Status(200));

        let proxy = proxy_state(
            vec![provider("ollama", "http://10.0.0.1:11434", Some(url), &["llama3"])],
            vec![ProviderPlanAssignment {
                provider_name: "ollama".into(),
                mesh_port: 18080,
            }],
            Arc::new(FakeProxyState::default()),
        );
        let registered = registered_from_proxy(proxy, &fake);
        let controller = RecordingHeartbeatController::always_ok();
        let health_checker = CountingHealthChecker {
            client: FakeHealthClient::new(),
            ..CountingHealthChecker::default()
        };
        health_checker.client.set_response(url, FakeResponse::Status(200));

        run_ticks(
            registered,
            &controller,
            &health_checker,
            Duration::from_secs(60),
            1,
        );

        assert_eq!(health_checker.refresh_count(), 1);
        assert_eq!(health_checker.client.call_count(), 1);
        assert_eq!(controller.call_count(), 1);
    }

    #[test]
    fn preserves_provider_order_in_payload() {
        let fake = FakeHealthClient::new();
        let proxy = proxy_state(
            vec![
                provider("first", "http://10.0.0.1:1", None, &["a"]),
                provider("second", "http://10.0.0.2:2", None, &["b"]),
            ],
            vec![
                ProviderPlanAssignment {
                    provider_name: "first".into(),
                    mesh_port: 18080,
                },
                ProviderPlanAssignment {
                    provider_name: "second".into(),
                    mesh_port: 18081,
                },
            ],
            Arc::new(FakeProxyState::default()),
        );
        let registered = registered_from_proxy(proxy, &fake);
        let controller = RecordingHeartbeatController::always_ok();
        let health_checker = CountingHealthChecker::default();

        run_ticks(
            registered,
            &controller,
            &health_checker,
            Duration::from_secs(60),
            1,
        );

        let request = controller.calls().pop().expect("heartbeat");
        assert_eq!(request.agent_name, "alice-workstation");
        assert_eq!(request.providers.len(), 2);
        assert_eq!(request.providers[0].provider_name, "first");
        assert_eq!(request.providers[1].provider_name, "second");
    }

    #[test]
    fn unhealthy_active_provider_included_in_payload() {
        let fake = FakeHealthClient::new();
        let url = "http://10.0.0.1:11434/api/tags";
        fake.set_response(url, FakeResponse::Status(503));

        let proxy = proxy_state(
            vec![provider("ollama", "http://10.0.0.1:11434", Some(url), &["llama3"])],
            vec![ProviderPlanAssignment {
                provider_name: "ollama".into(),
                mesh_port: 18080,
            }],
            Arc::new(FakeProxyState::default()),
        );
        let registered = registered_from_proxy(proxy, &fake);
        let controller = RecordingHeartbeatController::always_ok();
        let health_checker = ClientProviderHealthChecker::new(&fake);

        run_ticks(
            registered,
            &controller,
            &health_checker,
            Duration::from_secs(60),
            1,
        );

        let provider = &controller.calls()[0].providers[0];
        assert_eq!(provider.provider_name, "ollama");
        assert!(!provider.health.healthy);
        assert_eq!(
            provider.health.status_message.as_deref(),
            Some("health check returned HTTP 503")
        );
    }

    #[test]
    fn activation_failed_provider_included_with_error_text() {
        let fake = FakeHealthClient::new();
        let proxy = proxy_state_from_activations(
            vec![provider("ollama", "http://10.0.0.1:11434", None, &["llama3"])],
            vec![activation(
                "ollama",
                ProxyActivationStatus::Failed,
                Some("reverse proxy bind failed"),
            )],
        );
        let registered = registered_from_proxy(proxy, &fake);
        let controller = RecordingHeartbeatController::always_ok();
        let health_checker = CountingHealthChecker::default();

        run_ticks(
            registered,
            &controller,
            &health_checker,
            Duration::from_secs(60),
            1,
        );

        let provider = &controller.calls()[0].providers[0];
        assert!(!provider.health.healthy);
        assert_eq!(
            provider.health.status_message.as_deref(),
            Some("reverse proxy bind failed")
        );
        assert_eq!(fake.call_count(), 0);
    }

    #[test]
    fn retriable_transport_error_continues_loop() {
        let fake = FakeHealthClient::new();
        let proxy = proxy_state(
            vec![provider("ollama", "http://10.0.0.1:11434", None, &["llama3"])],
            vec![ProviderPlanAssignment {
                provider_name: "ollama".into(),
                mesh_port: 18080,
            }],
            Arc::new(FakeProxyState::default()),
        );
        let registered = registered_from_proxy(proxy, &fake);
        let controller = RecordingHeartbeatController::with_results(vec![
            Err(AgentControllerError::TransportError),
            Ok(()),
        ]);
        let health_checker = CountingHealthChecker::default();
        let sleeper = ShutdownAfterSleeps::stop_after_sleeps(3);

        run_heartbeat_loop_with_sleeper(
            registered,
            &controller,
            &health_checker,
            Duration::from_secs(60),
            &FakeShutdown::default(),
            &sleeper,
        )
        .expect("loop");

        assert_eq!(controller.call_count(), 2);
    }

    #[test]
    fn retriable_server_error_continues_loop() {
        let fake = FakeHealthClient::new();
        let proxy = proxy_state(
            vec![provider("ollama", "http://10.0.0.1:11434", None, &["llama3"])],
            vec![ProviderPlanAssignment {
                provider_name: "ollama".into(),
                mesh_port: 18080,
            }],
            Arc::new(FakeProxyState::default()),
        );
        let registered = registered_from_proxy(proxy, &fake);
        let controller = RecordingHeartbeatController::with_results(vec![
            Err(AgentControllerError::ServerError {
                status: 503,
                code: "unavailable".into(),
                message: "try again".into(),
            }),
            Ok(()),
        ]);
        let health_checker = CountingHealthChecker::default();
        let sleeper = ShutdownAfterSleeps::stop_after_sleeps(3);

        run_heartbeat_loop_with_sleeper(
            registered,
            &controller,
            &health_checker,
            Duration::from_secs(60),
            &FakeShutdown::default(),
            &sleeper,
        )
        .expect("loop");

        assert_eq!(controller.call_count(), 2);
    }

    #[test]
    fn fatal_400_stops_loop() {
        assert_fatal_error(AgentControllerError::InvalidRequest {
            status: 400,
            code: "bad_request".into(),
            message: "invalid payload".into(),
        });
    }

    #[test]
    fn fatal_401_stops_loop() {
        assert_fatal_error(AgentControllerError::InvalidAgentToken { status: 401 });
    }

    #[test]
    fn fatal_403_stops_loop() {
        assert_fatal_error(AgentControllerError::AgentNameMismatch { status: 403 });
    }

    #[test]
    fn fatal_409_stops_loop() {
        assert_fatal_error(AgentControllerError::RegistrationPlanMismatch { status: 409 });
    }

    fn assert_fatal_error(err: AgentControllerError) {
        let fake = FakeHealthClient::new();
        let proxy = proxy_state(
            vec![provider("ollama", "http://10.0.0.1:11434", None, &["llama3"])],
            vec![ProviderPlanAssignment {
                provider_name: "ollama".into(),
                mesh_port: 18080,
            }],
            Arc::new(FakeProxyState::default()),
        );
        let registered = registered_from_proxy(proxy, &fake);
        let controller = RecordingHeartbeatController::with_results(vec![Err(err.clone())]);
        let health_checker = CountingHealthChecker::default();
        let shutdown = FakeShutdown::default();
        let sleeper = RecordingSleeper::default();

        let loop_err = run_heartbeat_loop_with_sleeper(
            registered,
            &controller,
            &health_checker,
            Duration::from_secs(60),
            &shutdown,
            &sleeper,
        )
        .expect_err("fatal");

        assert!(matches!(loop_err, HeartbeatLoopError::Controller(_)));
        assert_eq!(controller.call_count(), 1);
        assert!(!loop_err.to_string().contains(VALID_TOKEN));
    }

    #[test]
    fn shutdown_interrupts_idle_sleep_without_tick() {
        let fake = FakeHealthClient::new();
        let proxy = proxy_state(
            vec![provider("ollama", "http://10.0.0.1:11434", None, &["llama3"])],
            vec![ProviderPlanAssignment {
                provider_name: "ollama".into(),
                mesh_port: 18080,
            }],
            Arc::new(FakeProxyState::default()),
        );
        let registered = registered_from_proxy(proxy, &fake);
        let controller = RecordingHeartbeatController::always_ok();
        let health_checker = CountingHealthChecker::default();
        let shutdown = FakeShutdown::default();
        let sleeper = RecordingSleeper::default();

        shutdown.request();
        run_heartbeat_loop_with_sleeper(
            registered,
            &controller,
            &health_checker,
            Duration::from_secs(60),
            &shutdown,
            &sleeper,
        )
        .expect("shutdown exit");

        assert_eq!(controller.call_count(), 0);
        assert_eq!(health_checker.refresh_count(), 0);
    }

    #[test]
    fn no_duplicate_provider_entries() {
        let fake = FakeHealthClient::new();
        let proxy = proxy_state(
            vec![
                provider("first", "http://10.0.0.1:1", None, &["a"]),
                provider("second", "http://10.0.0.2:2", None, &["b"]),
            ],
            vec![
                ProviderPlanAssignment {
                    provider_name: "first".into(),
                    mesh_port: 18080,
                },
                ProviderPlanAssignment {
                    provider_name: "second".into(),
                    mesh_port: 18081,
                },
            ],
            Arc::new(FakeProxyState::default()),
        );
        let registered = registered_from_proxy(proxy, &fake);
        let controller = RecordingHeartbeatController::always_ok();
        let health_checker = CountingHealthChecker::default();

        run_ticks(
            registered,
            &controller,
            &health_checker,
            Duration::from_secs(60),
            1,
        );

        let calls = controller.calls();
        let names: HashSet<_> = calls[0]
            .providers
            .iter()
            .map(|p| p.provider_name.as_str())
            .collect();
        assert_eq!(names.len(), 2);
    }

    #[test]
    fn heartbeat_payload_matches_refreshed_health_not_stale_registration() {
        let fake = FakeHealthClient::new();
        let url = "http://10.0.0.1:11434/api/tags";
        fake.set_response(url, FakeResponse::Status(200));

        let proxy = proxy_state(
            vec![provider("ollama", "http://10.0.0.1:11434", Some(url), &["llama3"])],
            vec![ProviderPlanAssignment {
                provider_name: "ollama".into(),
                mesh_port: 18080,
            }],
            Arc::new(FakeProxyState::default()),
        );
        let registered = registered_from_proxy(proxy, &fake);
        assert!(registered.health.health_results[0].health.healthy);

        fake.set_response(url, FakeResponse::Status(500));
        let controller = RecordingHeartbeatController::always_ok();
        let health_checker = ClientProviderHealthChecker::new(&fake);

        run_ticks(
            registered,
            &controller,
            &health_checker,
            Duration::from_secs(60),
            1,
        );

        assert!(!controller.calls()[0].providers[0].health.healthy);
    }

    #[allow(dead_code)]
    fn _registration_fields_unused_in_heartbeat_dto() {
        let _ = ActivatedProvider::try_new(
            "ollama".into(),
            18080,
            "openai".into(),
            vec!["llama3".into()],
            ProviderHealth {
                healthy: true,
                status_message: None,
            },
            ProviderActivationStatus::Active,
        );
    }
