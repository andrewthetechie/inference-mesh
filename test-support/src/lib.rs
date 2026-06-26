//! Shared helpers for MVP mesh smoke and integration tests.
//!
//! # Run modes
//!
//! - **`ci-smoke`** (default): deterministic in-process fakes for NetBird, Provider, and
//!   LiteLLM. No external Authentik, NetBird, or LiteLLM services required. Select with
//!   `LLM_ROUTER_SMOKE_MODE=ci-smoke` or leave unset.
//! - **`local-full-smoke`** (optional): documented hook for heavier local validation that may
//!   point `LLM_ROUTER_LITELLM_URL` at a real LiteLLM process while keeping other boundaries
//!   faked. Not required for CI acceptance.

pub mod controller_server;
pub mod fake_litellm;
pub mod fake_netbird;
pub mod fake_provider;
pub mod fake_time;
pub mod fixtures;
pub mod harness;
pub mod http_log;
pub mod inspection;
pub mod mesh_routes;

pub use controller_server::ControllerServer;
pub use fake_litellm::{FakeLiteLlm, LiteLlmChatResponse, SharedFakeLiteLlm};
pub use fake_netbird::{FakeNetBirdBroker, SharedFakeNetbirdRuntime};
pub use fake_provider::{FakeProvider, SharedFakeProvider};
pub use fake_time::FakeClock;
pub use fixtures::{
    published_model, smoke_config, smoke_token, SmokeFixtures, DEFAULT_AGENT_NAME,
    DEFAULT_MODEL, DEFAULT_PROVIDER_NAME, SECONDARY_MODEL, SECONDARY_PROVIDER_NAME,
    VALID_AGENT_TOKEN,
};
pub use harness::{AgentSession, SmokeHarness, SmokeMode};
pub use http_log::{HttpCall, HttpCallLog, SharedHttpCallLog};
pub use inspection::SmokeInspection;
pub use mesh_routes::SharedMeshRouteTable;

/// Returns the configured smoke run mode from the environment.
pub fn smoke_mode_from_env() -> SmokeMode {
    match std::env::var("LLM_ROUTER_SMOKE_MODE")
        .unwrap_or_else(|_| "ci-smoke".to_owned())
        .as_str()
    {
        "local-full-smoke" => SmokeMode::LocalFullSmoke,
        _ => SmokeMode::CiSmoke,
    }
}

/// Skip the test when not running in `local-full-smoke` mode.
pub fn require_local_full_smoke() {
    if smoke_mode_from_env() != SmokeMode::LocalFullSmoke {
        eprintln!("skipping: set LLM_ROUTER_SMOKE_MODE=local-full-smoke");
        std::process::exit(0);
    }
}
