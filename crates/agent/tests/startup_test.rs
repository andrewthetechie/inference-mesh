//! Agent startup integration tests across config, token, NetBird, plan, proxy, health,
//! registration, heartbeat, and shutdown boundaries.

use std::time::Duration;

use agent::health::test_support::FakeResponse;
use agent::proxy::ProxyStartupError;
use agent::run::StartupError;
use agent::shutdown::{DeregistrationOutcome, DEFAULT_DEREGISTER_TIMEOUT_SECS};
use agent::testing::{
    is_deregister_call, is_enroll_call, is_heartbeat_call, is_provider_plan_call, is_register_call,
    FakeDeregisterBoundary, FakeShutdown, FakeTimeSleeper, RecordedControllerCall, StartupHarness,
    StartupStage, MESH_IP,
};
use agent::token::{AgentTokenError, ControllerBindingError};
use common::{ProviderActivationStatus, ProviderPlanAssignment};

#[test]
fn happy_path_startup_then_first_heartbeat_then_shutdown() {
    let harness = StartupHarness::baseline();
    let registered = harness.startup_until_registration().expect("register");
    harness.assert_startup_order();

    let calls = harness.controller.calls();
    assert!(
        calls.iter().any(is_enroll_call),
        "fresh enroll expected: {calls:?}"
    );
    assert_eq!(
        harness.netbird.reverse_proxy_calls(),
        vec![(18080, "10.10.0.29:11434".to_owned())]
    );

    let sleeper = FakeTimeSleeper::stop_after_ticks(2);
    let shutdown = FakeShutdown::default();
    let health_checker = agent::heartbeat::ClientProviderHealthChecker::new(
        harness.health_client.as_ref(),
    );
    let exit = agent::heartbeat::run_heartbeat_loop_with_sleeper(
        registered,
        harness.controller.as_ref(),
        &health_checker,
        Duration::from_secs(60),
        &shutdown,
        &sleeper,
    )
    .expect("one heartbeat tick");

    assert_eq!(sleeper.sleeps(), vec![Duration::from_secs(60), Duration::from_secs(60)]);
    assert_eq!(harness.controller.heartbeat_requests().len(), 1);
    assert_eq!(
        harness.controller.heartbeat_requests()[0].agent_name,
        "alice-workstation"
    );
    harness.record_stage(StartupStage::Heartbeat);

    let boundary = FakeDeregisterBoundary::with_result(Ok(()));
    let shutdown_exit = harness
        .graceful_shutdown(exit.registered_state, &boundary)
        .expect("shutdown");

    assert_eq!(
        shutdown_exit.deregistration,
        DeregistrationOutcome::Succeeded
    );
    assert_eq!(harness.controller.call_count(is_deregister_call), 1);
    assert_eq!(
        harness.controller.last_deregister_request().agent_name,
        "alice-workstation"
    );
    assert_eq!(
        boundary.recorded_timeouts(),
        vec![Duration::from_secs(DEFAULT_DEREGISTER_TIMEOUT_SECS)]
    );
    assert!(harness.recorded_stages().contains(&StartupStage::Heartbeat));
    assert!(harness.recorded_stages().contains(&StartupStage::Deregister));
}

#[test]
fn token_name_mismatch_stops_before_netbird() {
    let harness = StartupHarness::with_name_mismatch();

    let err = harness
        .startup_until_planned()
        .expect_err("token name mismatch");

    assert!(matches!(
        err,
        StartupError::Token(AgentTokenError::AgentNameMismatch { .. })
    ));
    harness.assert_no_runtime_calls_after_token_failure();
    assert_eq!(
        harness.controller.calls(),
        vec![RecordedControllerCall::VerifyTokenBinding]
    );
    assert!(
        !harness
            .controller
            .calls()
            .iter()
            .any(is_provider_plan_call)
    );
    assert!(
        !harness
            .controller
            .calls()
            .iter()
            .any(is_register_call)
    );
    assert!(
        !harness
            .controller
            .calls()
            .iter()
            .any(is_heartbeat_call)
    );
    assert!(
        !harness
            .controller
            .calls()
            .iter()
            .any(is_deregister_call)
    );
}

#[test]
fn one_proxy_bind_failure_reports_activation_failed_in_register() {
    let harness = StartupHarness::with_two_providers();
    harness.netbird.fail_reverse_proxy_on_port(18081);

    let registered = harness.startup_until_registration().expect("register");
    let request = harness.controller.last_register_request();
    let failed = request
        .providers
        .iter()
        .find(|p| p.provider_name == "second")
        .expect("second provider registered");
    let succeeded = request
        .providers
        .iter()
        .find(|p| p.provider_name == "first")
        .expect("first provider registered");

    assert_eq!(
        failed.activation_status,
        ProviderActivationStatus::ActivationFailed
    );
    assert!(!failed.health.healthy);
    assert!(
        failed
            .health
            .status_message
            .as_ref()
            .is_some_and(|msg: &String| msg.contains("18081"))
    );
    assert_eq!(
        succeeded.activation_status,
        ProviderActivationStatus::Active
    );
    assert_eq!(registered.health.health_results.len(), 2);
}

#[test]
fn health_url_failure_reports_unhealthy_but_active() {
    let harness = StartupHarness::with_providers(
        "alice-workstation",
        r#"
[[provider]]
name = "ollama"
base_url = "http://10.10.0.29:11434"
litellm_adapter = "openai"
models = ["llama3"]
health_url = "http://10.10.0.29:11434/api/tags"
"#,
        vec![ProviderPlanAssignment {
            provider_name: "ollama".into(),
            mesh_port: 18080,
        }],
    );
    harness
        .health_client
        .set_response("http://10.10.0.29:11434/api/tags", FakeResponse::Status(503));

    harness.startup_until_registration().expect("register");

    let provider = harness.controller.last_register_request().providers[0].clone();
    assert_eq!(provider.activation_status, ProviderActivationStatus::Active);
    assert!(!provider.health.healthy);
    assert_eq!(
        provider.health.status_message.as_deref(),
        Some("health check returned HTTP 503")
    );
}

#[test]
fn restart_with_persistent_netbird_state_skips_setup_key_request() {
    let harness = StartupHarness::baseline();
    harness.write_persistent_netbird_state();
    harness
        .controller
        .set_plan_assignments(vec![ProviderPlanAssignment {
            provider_name: "ollama".into(),
            mesh_port: 19090,
        }]);

    let registered = harness.startup_until_registration().expect("restart register");

    assert_eq!(harness.netbird.reconnect_call_count(), 1);
    assert_eq!(harness.netbird.start_call_count(), 0);
    assert_eq!(harness.controller.call_count(is_enroll_call), 0);
    assert_eq!(harness.controller.call_count(is_provider_plan_call), 1);
    assert_eq!(
        harness.netbird.reverse_proxy_calls(),
        vec![(19090, "10.10.0.29:11434".to_owned())]
    );
    assert_eq!(
        registered.health.proxy.planned.provider_plan.assignments[0].mesh_port,
        19090
    );

    let exit = harness
        .run_heartbeat_ticks(registered, 1)
        .expect("heartbeat after restart");
    assert_eq!(harness.controller.heartbeat_requests().len(), 1);
    assert_eq!(
        harness.controller.heartbeat_requests()[0].providers[0].provider_name,
        "ollama"
    );

    let _ = exit;
}

#[test]
fn restart_uses_fresh_provider_plan_ports_not_stale_config_mesh_port() {
    let mut harness = StartupHarness::baseline();
    harness.write_persistent_netbird_state();
    harness.rebuild_config_with_stale_mesh_port(9999);
    harness.controller.set_plan_assignments(vec![ProviderPlanAssignment {
        provider_name: "ollama".into(),
        mesh_port: 19191,
    }]);

    harness.startup_until_registration().expect("register");

    assert_eq!(
        harness.netbird.reverse_proxy_calls(),
        vec![(19191, "10.10.0.29:11434".to_owned())]
    );
    assert_eq!(
        harness.controller.last_register_request().providers[0].mesh_port,
        19191
    );
}

#[test]
fn all_proxy_failed_startup_skips_heartbeat() {
    let harness = StartupHarness::baseline();
    harness.netbird.fail_all_reverse_proxies();

    let err = harness.startup_until_proxies().expect_err("all proxies failed");
    assert!(matches!(
        err,
        agent::run::StartupOrProxyError::Proxy(ProxyStartupError::AllProvidersFailed { .. })
    ));
    assert_eq!(harness.controller.call_count(is_register_call), 0);
    assert_eq!(harness.controller.call_count(is_heartbeat_call), 0);
}

#[test]
fn provider_plan_request_includes_full_desired_provider_set_in_order() {
    let harness = StartupHarness::with_two_providers();
    harness.startup_until_planned().expect("plan");

    let request = harness.controller.last_plan_request();
    assert_eq!(request.agent_name, "alice-workstation");
    assert_eq!(request.providers.len(), 2);
    assert_eq!(request.providers[0].provider_name, "first");
    assert_eq!(request.providers[1].provider_name, "second");
}

#[test]
fn heartbeat_preserves_provider_order_and_current_health() {
    let harness = StartupHarness::with_providers(
        "alice-workstation",
        r#"
[[provider]]
name = "first"
base_url = "http://10.0.0.1:1"
litellm_adapter = "openai"
models = ["a"]
health_url = "http://10.0.0.1:1/health"

[[provider]]
name = "second"
base_url = "http://10.0.0.2:2/v1"
litellm_adapter = "openai"
models = ["b"]
health_url = "http://10.0.0.2:2/health"
"#,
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
    );
    harness
        .health_client
        .set_response("http://10.0.0.1:1/health", FakeResponse::Status(200));
    harness
        .health_client
        .set_response("http://10.0.0.2:2/health", FakeResponse::Status(500));

    let registered = harness.startup_until_registration().expect("register");
    harness
        .run_heartbeat_ticks(registered, 1)
        .expect("heartbeat");

    let request = harness.controller.heartbeat_requests().pop().expect("heartbeat");
    assert_eq!(request.providers.len(), 2);
    assert_eq!(request.providers[0].provider_name, "first");
    assert_eq!(request.providers[1].provider_name, "second");
    assert!(request.providers[0].health.healthy);
    assert!(!request.providers[1].health.healthy);
}

#[test]
fn graceful_shutdown_deregister_timeout_is_exactly_five_seconds() {
    let harness = StartupHarness::baseline();
    let registered = harness.startup_until_registration().expect("register");
    let boundary = FakeDeregisterBoundary::with_delay_result(
        Duration::from_secs(10),
        Ok(()),
    );

    let exit = harness
        .graceful_shutdown(registered, &boundary)
        .expect("shutdown");

    assert!(matches!(
        exit.deregistration,
        DeregistrationOutcome::FailedBestEffort { .. }
    ));
    assert_eq!(
        boundary.recorded_timeouts(),
        vec![Duration::from_secs(5)]
    );
    assert_eq!(harness.controller.call_count(is_deregister_call), 0);
}

#[test]
fn controller_verify_mismatch_configuration() {
    let harness = StartupHarness::baseline();
    harness
        .controller
        .set_verify_result(Err(ControllerBindingError::AgentNameMismatch));

    let err = harness.startup_until_planned().expect_err("mismatch");
    assert!(matches!(err, StartupError::Token(_)));
}

#[test]
fn mesh_ip_recorded_after_netbird_connect() {
    let harness = StartupHarness::baseline();
    let planned = harness.startup_until_planned().expect("planned");

    assert_eq!(
        planned.netbird_session.mesh_ip,
        MESH_IP.parse::<std::net::IpAddr>().expect("mesh ip")
    );
    assert!(harness.recorded_stages().contains(&StartupStage::MeshIp));
}
