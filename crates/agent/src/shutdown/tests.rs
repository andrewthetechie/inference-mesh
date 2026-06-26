use super::*;

fn graceful_shutdown_idempotent(
    registration: Option<RegisteredStartupState>,
    controller: &dyn AgentController,
    token: &AgentToken,
    heartbeat_handle: &mut dyn HeartbeatHandle,
    timeout: Duration,
    deregister_boundary: &dyn DeregisterBoundary,
    coordinator: &ShutdownCoordinator,
) -> Result<ShutdownExit, ShutdownError> {
    heartbeat_handle.request_shutdown();
    match heartbeat_handle.wait_for_exit() {
        Ok(_exit) => {}
        Err(HeartbeatLoopError::RequestBuild(_)) => {}
        Err(err) => return Err(err.into()),
    }

    let Some(registered_state) = registration else {
        return Ok(ShutdownExit {
            deregistration: DeregistrationOutcome::SkippedNotRegistered,
        });
    };

    if !coordinator.try_begin_deregister() {
        return Ok(ShutdownExit {
            deregistration: DeregistrationOutcome::SkippedNotRegistered,
        });
    }

    let agent_name = registered_state
        .health
        .proxy
        .planned
        .config
        .inner()
        .agent_name
        .clone();
    let request = DeregisterAgentRequest::try_new(agent_name)
        .map_err(|err| ShutdownError::RequestBuild(err.to_string()))?;
    let token_str = token.expose_plaintext();

    match deregister_boundary.deregister_with_timeout(controller, token_str, &request, timeout) {
        Ok(()) => Ok(ShutdownExit {
            deregistration: DeregistrationOutcome::Succeeded,
        }),
        Err(err) => {
            log_deregister_failure(&err);
            Ok(ShutdownExit {
                deregistration: DeregistrationOutcome::FailedBestEffort { error: err },
            })
        }
    }
}

    use std::collections::VecDeque;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    use common::{
        ProviderPlanAssignment, ProviderPlanResponse, RegisterProvidersRequest,
    };

    use crate::config::{
        validate_config, AgentConfig, ControllerConfig, NetbirdConfig, ProviderConfig,
    };
    use crate::controller::AgentControllerError;
    use crate::health::test_support::{FakeHealthClient, FakeResponse};
    use crate::health::check_provider_health_with_client;
    use crate::heartbeat::{
        run_heartbeat_loop_with_sleeper, HeartbeatSleeper, DEFAULT_HEARTBEAT_CADENCE_SECS,
    };
    use crate::netbird::test_support::{netbird_session_for_test, FakeSessionHandle};
    use crate::proxy::{
        start_proxies, PlannedStartupState, ProxyStartupState,
    };
    use crate::token::agent_token_for_test;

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

    impl HeartbeatSleeper for RecordingSleeper {
        fn sleep(&self, duration: Duration, shutdown: &dyn ShutdownSignal) -> bool {
            self.sleeps.lock().expect("lock").push(duration);
            shutdown.is_shutdown_requested()
        }
    }

    struct TestHeartbeatHandle {
        shutdown: Arc<FakeShutdown>,
        registered: Option<RegisteredStartupState>,
        controller: Arc<dyn AgentController>,
        health_checker: Arc<dyn ProviderHealthChecker>,
        cadence: Duration,
        sleeper: Arc<RecordingSleeper>,
        exit: Mutex<Option<Result<HeartbeatLoopExit, HeartbeatLoopError>>>,
        events: Mutex<Vec<&'static str>>,
    }

    impl TestHeartbeatHandle {
        fn new(
            registered: RegisteredStartupState,
            controller: Arc<dyn AgentController>,
            health_checker: Arc<dyn ProviderHealthChecker>,
            cadence: Duration,
        ) -> Self {
            Self {
                shutdown: Arc::new(FakeShutdown::default()),
                registered: Some(registered),
                controller,
                health_checker,
                cadence,
                sleeper: Arc::new(RecordingSleeper::default()),
                exit: Mutex::new(None),
                events: Mutex::new(Vec::new()),
            }
        }

        fn events(&self) -> Vec<&'static str> {
            self.events.lock().expect("lock").clone()
        }
    }

    impl HeartbeatHandle for TestHeartbeatHandle {
        fn request_shutdown(&self) {
            self.shutdown.request();
        }

        fn wait_for_exit(&mut self) -> Result<HeartbeatLoopExit, HeartbeatLoopError> {
            let mut cached = self.exit.lock().expect("lock");
            if let Some(result) = cached.take() {
                return result;
            }

            let registered = self
                .registered
                .take()
                .ok_or_else(|| HeartbeatLoopError::RequestBuild("already joined".into()))?;
            let result = run_heartbeat_loop_with_sleeper(
                registered,
                self.controller.as_ref(),
                self.health_checker.as_ref(),
                self.cadence,
                self.shutdown.as_ref(),
                self.sleeper.as_ref(),
            );
            *cached = Some(result);
            self.events
                .lock()
                .expect("lock")
                .push("heartbeat_stopped");
            cached.take().expect("cached exit")
        }
    }

    #[derive(Debug)]
    struct RecordingDeregisterController {
        calls: Mutex<Vec<DeregisterAgentRequest>>,
        results: Mutex<VecDeque<Result<(), AgentControllerError>>>,
        events: Mutex<Vec<String>>,
    }

    impl RecordingDeregisterController {
        fn with_results(results: Vec<Result<(), AgentControllerError>>) -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                results: Mutex::new(results.into()),
                events: Mutex::new(Vec::new()),
            }
        }

        fn call_count(&self) -> usize {
            self.calls.lock().expect("lock").len()
        }

        fn last_request(&self) -> DeregisterAgentRequest {
            self.calls
                .lock()
                .expect("lock")
                .last()
                .cloned()
                .expect("deregister called")
        }
    }

    impl AgentController for RecordingDeregisterController {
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
            unimplemented!()
        }

        fn heartbeat(
            &self,
            _token: &str,
            _request: &common::HeartbeatRequest,
        ) -> Result<(), AgentControllerError> {
            unimplemented!()
        }

        fn deregister(
            &self,
            _token: &str,
            request: &DeregisterAgentRequest,
        ) -> Result<(), AgentControllerError> {
            self.calls.lock().expect("lock").push(request.clone());
            self.events
                .lock()
                .expect("lock")
                .push("deregister".into());
            self.results
                .lock()
                .expect("lock")
                .pop_front()
                .unwrap_or(Ok(()))
        }
    }

    #[derive(Debug, Default)]
    struct FakeDeregisterBoundary {
        delays: Mutex<VecDeque<Duration>>,
        results: Mutex<VecDeque<Result<(), AgentControllerError>>>,
        events: Mutex<Vec<String>>,
    }

    impl FakeDeregisterBoundary {
        fn with_delay_result(delay: Duration, result: Result<(), AgentControllerError>) -> Self {
            Self {
                delays: Mutex::new(VecDeque::from([delay])),
                results: Mutex::new(VecDeque::from([result])),
                events: Mutex::new(Vec::new()),
            }
        }

        fn with_result(result: Result<(), AgentControllerError>) -> Self {
            Self {
                delays: Mutex::new(VecDeque::new()),
                results: Mutex::new(VecDeque::from([result])),
                events: Mutex::new(Vec::new()),
            }
        }

        fn events(&self) -> Vec<String> {
            self.events.lock().expect("lock").clone()
        }
    }

    impl DeregisterBoundary for FakeDeregisterBoundary {
        fn deregister_with_timeout(
            &self,
            controller: &dyn AgentController,
            token: &str,
            request: &DeregisterAgentRequest,
            timeout: Duration,
        ) -> Result<(), AgentControllerError> {
            self.events
                .lock()
                .expect("lock")
                .push(format!("deregister_timeout={timeout:?}"));
            let delay = self
                .delays
                .lock()
                .expect("lock")
                .pop_front()
                .unwrap_or(Duration::ZERO);
            if delay > timeout {
                return Err(AgentControllerError::TransportError);
            }
            let _delay = delay;
            let result = self
                .results
                .lock()
                .expect("lock")
                .pop_front()
                .unwrap_or(Ok(()));
            if result.is_ok() {
                controller.deregister(token, request)?;
            }
            result
        }
    }

    fn provider(name: &str, base_url: &str) -> ProviderConfig {
        ProviderConfig {
            name: name.to_owned(),
            base_url: base_url.to_owned(),
            litellm_adapter: "openai".to_owned(),
            models: vec!["model-a".to_owned()],
            health_url: None,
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

    fn registered_state() -> RegisteredStartupState {
        let fake = FakeHealthClient::new();
        fake.set_response(
            "http://10.0.0.1:11434/api/tags",
            FakeResponse::Status(200),
        );
        let planned = PlannedStartupState {
            config: validated_config(vec![provider(
                "ollama",
                "http://10.0.0.1:11434",
            )]),
            token: agent_token_for_test(VALID_TOKEN),
            netbird_session: netbird_session_for_test(
                MESH_IP.parse().expect("ip"),
                Box::new(FakeSessionHandle::new(
                    MESH_IP.parse().expect("ip"),
                    Arc::new(crate::netbird::test_support::FakeProxyState::default()),
                )),
            ),
            provider_plan: ProviderPlanResponse {
                assignments: vec![ProviderPlanAssignment {
                    provider_name: "ollama".into(),
                    mesh_port: 18080,
                }],
                rejections: vec![],
                ..Default::default()
            },
        };
        let proxy = start_proxies(planned).expect("proxies");
        let health = check_provider_health_with_client(proxy, &fake).expect("health");
        RegisteredStartupState { health }
    }

    struct NoopHealthChecker;

    impl ProviderHealthChecker for NoopHealthChecker {
        fn refresh(
            &self,
            _proxy_state: &ProxyStartupState,
        ) -> Result<Vec<crate::health::ProviderHealthResult>, crate::health::ProviderHealthError>
        {
            Ok(vec![])
        }
    }

    #[test]
    fn successful_deregister_after_heartbeat_stops() {
        let registered = registered_state();
        let token = registered.health.proxy.planned.token.clone();
        let deregister_registration = registered_state();
        let controller = Arc::new(RecordingDeregisterController::with_results(vec![Ok(())]));
        let mut handle = TestHeartbeatHandle::new(
            registered,
            controller.clone(),
            Arc::new(NoopHealthChecker),
            Duration::from_secs(DEFAULT_HEARTBEAT_CADENCE_SECS),
        );

        let exit = graceful_shutdown_with_boundary(
            Some(deregister_registration),
            controller.as_ref(),
            &token,
            &mut handle,
            Duration::from_secs(DEFAULT_DEREGISTER_TIMEOUT_SECS),
            &FakeDeregisterBoundary::with_result(Ok(())),
        )
        .expect("shutdown");

        assert_eq!(
            exit.deregistration,
            DeregistrationOutcome::Succeeded
        );
        assert_eq!(controller.call_count(), 1);
        assert_eq!(controller.last_request().agent_name, "alice-workstation");
    }

    #[test]
    fn pre_registration_shutdown_skips_deregister() {
        let controller = Arc::new(RecordingDeregisterController::with_results(vec![Ok(())]));
        let token = agent_token_for_test(VALID_TOKEN);
        let mut handle = CompletedHeartbeatHandle;

        let exit = graceful_shutdown_with_boundary(
            None,
            controller.as_ref(),
            &token,
            &mut handle,
            Duration::from_secs(DEFAULT_DEREGISTER_TIMEOUT_SECS),
            &FakeDeregisterBoundary::with_result(Ok(())),
        )
        .expect("shutdown");

        assert_eq!(
            exit.deregistration,
            DeregistrationOutcome::SkippedNotRegistered
        );
        assert_eq!(controller.call_count(), 0);
    }

    #[test]
    fn deregister_timeout_is_best_effort_non_fatal() {
        let registered = registered_state();
        let token = registered.health.proxy.planned.token.clone();
        let controller = Arc::new(RecordingDeregisterController::with_results(vec![Ok(())]));
        let boundary = FakeDeregisterBoundary::with_delay_result(
            Duration::from_secs(10),
            Ok(()),
        );
        let mut handle = CompletedHeartbeatHandle;

        let exit = graceful_shutdown_with_boundary(
            Some(registered),
            controller.as_ref(),
            &token,
            &mut handle,
            Duration::from_secs(5),
            &boundary,
        )
        .expect("shutdown");

        assert_eq!(
            exit.deregistration,
            DeregistrationOutcome::FailedBestEffort {
                error: AgentControllerError::TransportError,
            }
        );
        assert_eq!(controller.call_count(), 0);
        assert!(boundary.events()[0].contains("timeout=5s"));
    }

    #[test]
    fn deregister_5xx_is_best_effort_non_fatal() {
        let registered = registered_state();
        let token = registered.health.proxy.planned.token.clone();
        let controller = Arc::new(RecordingDeregisterController::with_results(vec![Ok(())]));
        let err = AgentControllerError::ServerError {
            status: 503,
            code: "unavailable".into(),
            message: "try later".into(),
        };
        let mut handle = CompletedHeartbeatHandle;

        let exit = graceful_shutdown_with_boundary(
            Some(registered),
            controller.as_ref(),
            &token,
            &mut handle,
            Duration::from_secs(5),
            &FakeDeregisterBoundary::with_result(Err(err.clone())),
        )
        .expect("shutdown");

        assert_eq!(
            exit.deregistration,
            DeregistrationOutcome::FailedBestEffort { error: err }
        );
        assert_eq!(controller.call_count(), 0);
    }

    #[test]
    fn deregister_400_logs_protocol_error_but_exits() {
        assert_protocol_error_shutdown(AgentControllerError::InvalidRequest {
            status: 400,
            code: "bad_request".into(),
            message: "invalid".into(),
        });
    }

    #[test]
    fn deregister_401_logs_protocol_error_but_exits() {
        assert_protocol_error_shutdown(AgentControllerError::InvalidAgentToken { status: 401 });
    }

    #[test]
    fn deregister_403_logs_protocol_error_but_exits() {
        assert_protocol_error_shutdown(AgentControllerError::AgentNameMismatch { status: 403 });
    }

    fn assert_protocol_error_shutdown(err: AgentControllerError) {
        let registered = registered_state();
        let token = registered.health.proxy.planned.token.clone();
        let controller = Arc::new(RecordingDeregisterController::with_results(vec![Ok(())]));
        let mut handle = CompletedHeartbeatHandle;

        let exit = graceful_shutdown_with_boundary(
            Some(registered),
            controller.as_ref(),
            &token,
            &mut handle,
            Duration::from_secs(5),
            &FakeDeregisterBoundary::with_result(Err(err.clone())),
        )
        .expect("shutdown");

        assert_eq!(
            exit.deregistration,
            DeregistrationOutcome::FailedBestEffort { error: err }
        );
        let message = format!("{:?}", exit.deregistration);
        assert!(!message.contains(VALID_TOKEN));
    }

    #[test]
    fn heartbeat_stops_before_deregister() {
        let registered = registered_state();
        let token = registered.health.proxy.planned.token.clone();
        let deregister_registration = registered_state();
        let controller = Arc::new(RecordingDeregisterController::with_results(vec![Ok(())]));
        let mut handle = TestHeartbeatHandle::new(
            registered,
            controller.clone(),
            Arc::new(NoopHealthChecker),
            Duration::from_secs(DEFAULT_HEARTBEAT_CADENCE_SECS),
        );

        let boundary = FakeDeregisterBoundary::default();
        let _ = graceful_shutdown_with_boundary(
            Some(deregister_registration),
            controller.as_ref(),
            &token,
            &mut handle,
            Duration::from_secs(5),
            &boundary,
        )
        .expect("shutdown");

        let heartbeat_events = handle.events();
        assert_eq!(heartbeat_events, vec!["heartbeat_stopped"]);
        let events = boundary.events();
        assert_eq!(events.len(), 1);
        assert!(events[0].starts_with("deregister_timeout="));
        assert_eq!(controller.call_count(), 1);
    }

    #[test]
    fn repeated_shutdown_signals_attempt_deregister_at_most_once() {
        let registered = registered_state();
        let token = registered.health.proxy.planned.token.clone();
        let controller = Arc::new(RecordingDeregisterController::with_results(vec![
            Ok(()),
            Ok(()),
        ]));
        let coordinator = ShutdownCoordinator::new();
        let boundary = FakeDeregisterBoundary::with_result(Ok(()));
        let mut handle = CompletedHeartbeatHandle;

        let first = graceful_shutdown_idempotent(
            Some(registered),
            controller.as_ref(),
            &token,
            &mut handle,
            Duration::from_secs(5),
            &boundary,
            &coordinator,
        )
        .expect("first shutdown");
        assert_eq!(
            first.deregistration,
            DeregistrationOutcome::Succeeded
        );

        let mut handle2 = CompletedHeartbeatHandle;
        let second = graceful_shutdown_idempotent(
            Some(registered_state()),
            controller.as_ref(),
            &token,
            &mut handle2,
            Duration::from_secs(5),
            &boundary,
            &coordinator,
        )
        .expect("second shutdown");
        assert_eq!(
            second.deregistration,
            DeregistrationOutcome::SkippedNotRegistered
        );
        assert_eq!(controller.call_count(), 1);
    }

    #[test]
    fn shutdown_does_not_wait_indefinitely() {
        let registered = registered_state();
        let token = registered.health.proxy.planned.token.clone();
        let controller = Arc::new(RecordingDeregisterController::with_results(vec![Ok(())]));
        let boundary = FakeDeregisterBoundary::with_delay_result(
            Duration::from_secs(3600),
            Ok(()),
        );
        let mut handle = CompletedHeartbeatHandle;

        let started = std::time::Instant::now();
        let exit = graceful_shutdown_with_boundary(
            Some(registered),
            controller.as_ref(),
            &token,
            &mut handle,
            Duration::from_secs(5),
            &boundary,
        )
        .expect("shutdown");
        let elapsed = started.elapsed();

        assert!(elapsed < Duration::from_secs(1));
        assert!(matches!(
            exit.deregistration,
            DeregistrationOutcome::FailedBestEffort {
                error: AgentControllerError::TransportError
            }
        ));
    }
