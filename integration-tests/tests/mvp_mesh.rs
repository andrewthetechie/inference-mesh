//! MVP mesh smoke scenarios (`cargo test --workspace --test mvp_mesh`).
//!
//! # Production seam coverage
//!
//! These tests drive the agent startup library path (`startup_until_provider_plan_with_deps`,
//! proxies, health checks, registration) against in-process controller routers from
//! `test-support`. They do **not** invoke the `agent start` CLI or the controller binary
//! `main`; those production entrypoints are regression-tested separately:
//!
//! - `crates/agent/src/cli.rs` — `agent start` must call an injected runner, not `NotImplemented`
//! - `crates/controller/src/runtime.rs` — dual listeners serve `/auth/start` and `/provider-plan`
//! - `crates/controller/tests/lifecycle_test.rs` — token revoke and provider omission

use test_support::{
    published_model, smoke_mode_from_env, SmokeHarness, SmokeMode, DEFAULT_AGENT_NAME,
    DEFAULT_MODEL, DEFAULT_PROVIDER_NAME, SECONDARY_MODEL, SECONDARY_PROVIDER_NAME,
};

fn require_ci_smoke() {
    assert_eq!(
        smoke_mode_from_env(),
        SmokeMode::CiSmoke,
        "these tests require ci-smoke mode"
    );
}

#[test]
fn healthy_register_visible_model_successful_routed_request() {
    require_ci_smoke();
    let mut harness = SmokeHarness::start_ci_smoke();
    let model = harness.expected_model_name();

    let _session = harness.start_agent().expect("agent startup");
    assert_eq!(harness.inspection().published_model_names(), vec![model.clone()]);
    assert!(harness.litellm.contains_model(&model));

    let response = harness
        .chat_via_litellm(&model)
        .expect("routed request");
    assert_eq!(
        response.body["choices"][0]["message"]["content"],
        "smoke-ok"
    );
    assert_eq!(harness.provider.receipt_count(), 1);
    assert_eq!(
        harness.provider.receipts()[0].model.as_deref(),
        Some("openai/llama3")
    );
}

#[test]
fn graceful_deregister_removes_model_and_blocks_calls() {
    require_ci_smoke();
    let mut harness = SmokeHarness::start_ci_smoke();
    let model = harness.expected_model_name();
    let session = harness.start_agent().expect("agent startup");
    assert!(harness.litellm.contains_model(&model));

    harness
        .graceful_deregister(session)
        .expect("deregister");
    assert!(harness.inspection().published_model_names().is_empty());
    assert!(!harness.litellm.contains_model(&model));

    let err = harness
        .chat_via_litellm(&model)
        .expect_err("model removed");
    assert!(matches!(
        err,
        test_support::fake_litellm::LiteLlmChatError::ModelNotFound
    ));
}

#[test]
fn heartbeat_timeout_removes_model_and_blocks_calls() {
    require_ci_smoke();
    let mut harness = SmokeHarness::start_ci_smoke();
    let model = harness.expected_model_name();
    let session = harness.start_agent().expect("agent startup");
    assert!(harness.litellm.contains_model(&model));

    harness.send_heartbeat_tick(&session).expect("heartbeat");
    harness.advance_past_offline_timeout();
    let outcome = harness.run_offline_scan();
    assert_eq!(outcome.agents_taken_offline, vec![DEFAULT_AGENT_NAME.to_owned()]);
    assert!(harness.inspection().published_model_names().is_empty());

    let err = harness
        .chat_via_litellm(&model)
        .expect_err("model removed");
    assert!(matches!(
        err,
        test_support::fake_litellm::LiteLlmChatError::ModelNotFound
    ));
}

#[test]
fn health_fail_recover_deletes_and_recreates_model_once() {
    require_ci_smoke();
    let mut harness = SmokeHarness::start_ci_smoke();
    let model = harness.expected_model_name();
    let session = harness.start_agent().expect("agent startup");
    assert!(harness.litellm.contains_model(&model));

    harness.trigger_health_transition(false);
    harness
        .send_heartbeat_tick(&session)
        .expect("unhealthy heartbeat");
    assert!(harness.inspection().published_model_names().is_empty());

    let err = harness
        .chat_via_litellm(&model)
        .expect_err("model absent while unhealthy");
    assert!(matches!(
        err,
        test_support::fake_litellm::LiteLlmChatError::ModelNotFound
    ));

    harness.trigger_health_transition(true);
    harness
        .send_heartbeat_tick(&session)
        .expect("healthy heartbeat");
    assert_eq!(harness.inspection().published_model_names(), vec![model.clone()]);
    assert_eq!(harness.litellm.model_count(), 1);

    harness
        .chat_via_litellm(&model)
        .expect("callable after recovery");
}

#[test]
fn restart_with_persistent_state_skips_setup_key_and_uses_fresh_plan() {
    require_ci_smoke();
    let mut harness = SmokeHarness::start_ci_smoke();
    let model = published_model(DEFAULT_AGENT_NAME, DEFAULT_PROVIDER_NAME, DEFAULT_MODEL);

    let _first = harness.start_agent().expect("first startup");
    assert_eq!(harness.netbird_broker.setup_key_request_count(), 1);
    let first_port = harness
        .inspection()
        .assigned_mesh_port(DEFAULT_AGENT_NAME, DEFAULT_PROVIDER_NAME)
        .expect("assigned port");

    let _second = harness
        .restart_agent_preserve_state()
        .expect("restart startup");
    assert_eq!(harness.netbird_broker.setup_key_request_count(), 1);
    let second_port = harness
        .inspection()
        .assigned_mesh_port(DEFAULT_AGENT_NAME, DEFAULT_PROVIDER_NAME)
        .expect("assigned port after restart");
    assert_eq!(first_port, second_port, "mesh port assignment stays stable");
    assert!(
        !harness.netbird_runtime.reverse_proxy_calls().is_empty(),
        "restart still runs fresh proxy activation from provider plan"
    );
    assert!(harness.litellm.contains_model(&model));
}

#[test]
fn provider_omission_removes_model_and_preserves_port() {
    require_ci_smoke();
    let mut harness = SmokeHarness::start_ci_smoke_dual_provider();
    let ollama_model = published_model(DEFAULT_AGENT_NAME, DEFAULT_PROVIDER_NAME, DEFAULT_MODEL);
    let vllm_model = published_model(DEFAULT_AGENT_NAME, SECONDARY_PROVIDER_NAME, SECONDARY_MODEL);

    let session = harness.start_agent().expect("dual-provider startup");
    assert!(harness.litellm.contains_model(&ollama_model));
    assert!(harness.litellm.contains_model(&vllm_model));

    let vllm_port = harness
        .inspection()
        .assigned_mesh_port(DEFAULT_AGENT_NAME, SECONDARY_PROVIDER_NAME)
        .expect("vllm mesh port");

    harness
        .omit_providers_from_plan(&session, &[DEFAULT_PROVIDER_NAME])
        .expect("provider plan omission");

    assert!(!harness.litellm.contains_model(&vllm_model));
    assert!(harness.litellm.contains_model(&ollama_model));
    assert_eq!(
        harness
            .inspection()
            .assigned_mesh_port(DEFAULT_AGENT_NAME, SECONDARY_PROVIDER_NAME),
        Some(vllm_port)
    );
    assert_eq!(
        harness
            .inspection()
            .desired_active(DEFAULT_AGENT_NAME, SECONDARY_PROVIDER_NAME),
        Some(false)
    );
    assert_eq!(
        harness
            .inspection()
            .desired_active(DEFAULT_AGENT_NAME, DEFAULT_PROVIDER_NAME),
        Some(true)
    );
}
