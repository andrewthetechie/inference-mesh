//! Integration-test harness for agent startup orchestration.

mod startup_harness;

pub use startup_harness::{
    is_deregister_call, is_enroll_call, is_heartbeat_call, is_provider_plan_call, is_register_call,
    FakeController, FakeDeregisterBoundary, FakeShutdown, FakeTimeSleeper, RecordedControllerCall,
    StartupHarness, StartupStage, MESH_IP, SECRET_SETUP_KEY, VALID_TOKEN,
};
