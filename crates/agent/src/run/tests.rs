    use super::*;
    use std::io::Write;
    use std::sync::{Arc, Mutex};

    use common::{
        EnrollResponse, ProviderPlanAssignment, ProviderPlanRejection, ProviderPlanRequest,
        ProviderPlanResponse,
    };
    use tempfile::{NamedTempFile, TempDir};

    use crate::config::ControllerConfig;
    use crate::controller::{HttpAgentController, HttpResponse, HttpTransport, HttpTransportError};
    use crate::netbird::test_support::FakeNetbirdRuntime;
    use crate::token::ControllerBindingError;

    const VALID_TOKEN: &str =
        "llmr_agent_deadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef";
    const SECRET_SETUP_KEY: &str = "sk-super-secret-setup-key-12345";
    const MESH_IP: &str = "100.64.0.42";

    #[derive(Debug, Clone, PartialEq, Eq)]
    enum RecordedCall {
        VerifyTokenBinding,
        Enroll,
        ProviderPlan { provider_count: usize },
    }

    struct RecordingController {
        calls: Mutex<Vec<RecordedCall>>,
        enroll_result: Result<EnrollResponse, AgentControllerError>,
        verify_result: Result<(), ControllerBindingError>,
        plan_result: Result<ProviderPlanResponse, AgentControllerError>,
        last_plan_request: Mutex<Option<ProviderPlanRequest>>,
    }

    impl RecordingController {
        fn success_plan(assignments: Vec<ProviderPlanAssignment>) -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                enroll_result: Ok(EnrollResponse {
                    setup_key: SECRET_SETUP_KEY.to_owned(),
                }),
                verify_result: Ok(()),
                plan_result: Ok(ProviderPlanResponse {
                    assignments,
                    rejections: vec![],
                    ..Default::default()
                }),
                last_plan_request: Mutex::new(None),
            }
        }

        fn with_verify_result(result: Result<(), ControllerBindingError>) -> Self {
            let mut controller = Self::success_plan(vec![ProviderPlanAssignment {
                provider_name: "ollama".into(),
                mesh_port: 18080,
            }]);
            controller.verify_result = result;
            controller
        }

        fn with_enroll_failure(err: AgentControllerError) -> Self {
            let mut controller = Self::success_plan(vec![ProviderPlanAssignment {
                provider_name: "ollama".into(),
                mesh_port: 18080,
            }]);
            controller.enroll_result = Err(err);
            controller
        }

        fn with_plan_result(result: Result<ProviderPlanResponse, AgentControllerError>) -> Self {
            let mut controller = Self::success_plan(vec![]);
            controller.plan_result = result;
            controller
        }

        fn calls(&self) -> Vec<RecordedCall> {
            self.calls.lock().expect("lock").clone()
        }

        fn last_plan_request(&self) -> ProviderPlanRequest {
            self.last_plan_request
                .lock()
                .expect("lock")
                .clone()
                .expect("plan request recorded")
        }
    }

    impl AgentController for RecordingController {
        fn enroll(
            &self,
            _agent_name: &str,
            _token: &str,
        ) -> Result<EnrollResponse, AgentControllerError> {
            self.calls
                .lock()
                .expect("lock")
                .push(RecordedCall::Enroll);
            self.enroll_result.clone()
        }

        fn request_provider_plan(
            &self,
            _token: &str,
            request: &ProviderPlanRequest,
        ) -> Result<ProviderPlanResponse, AgentControllerError> {
            let provider_count = request.providers.len();
            if provider_count == 0 {
                self.calls
                    .lock()
                    .expect("lock")
                    .push(RecordedCall::VerifyTokenBinding);
            } else {
                *self.last_plan_request.lock().expect("lock") = Some(request.clone());
                self.calls.lock().expect("lock").push(RecordedCall::ProviderPlan {
                    provider_count,
                });
            }
            self.plan_result.clone()
        }

        fn register_providers(
            &self,
            _token: &str,
            _request: &common::RegisterProvidersRequest,
        ) -> Result<(), AgentControllerError> {
            unimplemented!("not used in startup tests")
        }

        fn heartbeat(
            &self,
            _token: &str,
            _request: &common::HeartbeatRequest,
        ) -> Result<(), AgentControllerError> {
            unimplemented!("not used in startup tests")
        }

        fn deregister(
            &self,
            _token: &str,
            _request: &common::DeregisterAgentRequest,
        ) -> Result<(), AgentControllerError> {
            unimplemented!("not used in startup tests")
        }
    }

    impl AgentControllerClient for RecordingController {
        fn verify_token_binding(
            &self,
            _agent_name: &str,
            _token: &AgentToken,
        ) -> Result<(), ControllerBindingError> {
            self.calls
                .lock()
                .expect("lock")
                .push(RecordedCall::VerifyTokenBinding);
            self.verify_result.clone()
        }
    }

    struct RoutingHttpTransport {
        urls: Mutex<Vec<String>>,
    }

    impl RoutingHttpTransport {
        fn new() -> Self {
            Self {
                urls: Mutex::new(Vec::new()),
            }
        }

        fn recorded_urls(&self) -> Vec<String> {
            self.urls.lock().expect("lock").clone()
        }
    }

    impl HttpTransport for RoutingHttpTransport {
        fn post_json(
            &self,
            url: &str,
            _bearer_token: &str,
            body: &str,
        ) -> Result<HttpResponse, HttpTransportError> {
            self.urls.lock().expect("lock").push(url.to_owned());

            if url.ends_with("/enroll") {
                return Ok(HttpResponse {
                    status: 200,
                    body: r#"{"setup_key":"setup-123"}"#.to_owned(),
                });
            }

            if url.ends_with("/provider-plan") {
                if body.contains(r#""providers":[]"#) {
                    return Ok(HttpResponse {
                        status: 200,
                        body: r#"{"assignments":[],"rejections":[]}"#.to_owned(),
                    });
                }
                return Ok(HttpResponse {
                    status: 200,
                    body: r#"{"assignments":[{"provider_name":"ollama","mesh_port":18080}],"rejections":[]}"#
                        .to_owned(),
                });
            }

            Err(HttpTransportError::RequestFailed)
        }

        fn post_json_public(
            &self,
            _url: &str,
            _body: &str,
        ) -> Result<HttpResponse, HttpTransportError> {
            Err(HttpTransportError::RequestFailed)
        }

        fn get_json_public(&self, _url: &str) -> Result<HttpResponse, HttpTransportError> {
            Err(HttpTransportError::RequestFailed)
        }

        fn delete_bearer(
            &self,
            _url: &str,
            _bearer_token: &str,
        ) -> Result<HttpResponse, HttpTransportError> {
            Err(HttpTransportError::RequestFailed)
        }
    }

    fn write_config(
        state_dir: &Path,
        token_path: &Path,
        agent_name: &str,
        providers_toml: &str,
    ) -> NamedTempFile {
        let contents = format!(
            r#"
agent_name = "{agent_name}"
agent_token_path = "{}"
agent_state_dir = "{}"

[controller]
public_url = "https://controller.example.com"
mesh_url = "http://100.64.0.1:7700"

[netbird]
management_url = "https://netbird.example.com"
{providers_toml}
"#,
            token_path.display(),
            state_dir.display(),
        );
        let mut file = NamedTempFile::new().expect("temp config");
        file.write_all(contents.as_bytes()).expect("write config");
        file
    }

    fn write_token(contents: &str) -> NamedTempFile {
        let mut file = NamedTempFile::new().expect("temp token");
        file.write_all(contents.as_bytes()).expect("write token");
        file
    }

    fn default_providers_toml() -> &'static str {
        r#"
[[provider]]
name = "ollama"
base_url = "http://10.10.0.29:11434"
litellm_adapter = "openai"
models = ["llama3"]
"#
    }

    fn multi_provider_toml() -> &'static str {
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
models = ["b", "c"]
api_key = "replace-me"
mesh_port = 20042
"#
    }

    #[test]
    fn call_ordering_config_token_netbird_plan() {
        let state_dir = TempDir::new().expect("state dir");
        let token_file = write_token(VALID_TOKEN);
        let config_file = write_config(
            state_dir.path(),
            token_file.path(),
            "alice-workstation",
            default_providers_toml(),
        );
        let controller = RecordingController::success_plan(vec![ProviderPlanAssignment {
            provider_name: "ollama".into(),
            mesh_port: 18080,
        }]);
        let runtime = FakeNetbirdRuntime::new(MESH_IP.parse().expect("ip"));

        startup_until_provider_plan_with_deps(
            config_file.path(),
            &controller,
            &controller,
            &runtime,
        )
        .expect("startup");

        assert_eq!(
            controller.calls(),
            vec![
                RecordedCall::VerifyTokenBinding,
                RecordedCall::Enroll,
                RecordedCall::ProviderPlan { provider_count: 1 },
            ]
        );
        assert_eq!(runtime.start_call_count(), 1);
    }

    #[test]
    fn early_stop_on_config_failure() {
        let state_dir = TempDir::new().expect("state dir");
        let token_file = write_token(VALID_TOKEN);
        let config_file = write_config(
            state_dir.path(),
            token_file.path(),
            "INVALID NAME",
            default_providers_toml(),
        );
        let controller = RecordingController::success_plan(vec![]);
        let runtime = FakeNetbirdRuntime::new(MESH_IP.parse().expect("ip"));

        let err = startup_until_provider_plan_with_deps(
            config_file.path(),
            &controller,
            &controller,
            &runtime,
        )
        .expect_err("config validation");

        assert!(matches!(err, StartupError::ConfigValidation(_)));
        assert!(controller.calls().is_empty());
        assert_eq!(runtime.start_call_count(), 0);
    }

    #[test]
    fn early_stop_on_token_failure() {
        let state_dir = TempDir::new().expect("state dir");
        let token_file = write_token(VALID_TOKEN);
        let config_file = write_config(
            state_dir.path(),
            token_file.path(),
            "alice-workstation",
            default_providers_toml(),
        );
        let controller =
            RecordingController::with_verify_result(Err(ControllerBindingError::InvalidToken));
        let runtime = FakeNetbirdRuntime::new(MESH_IP.parse().expect("ip"));

        let err = startup_until_provider_plan_with_deps(
            config_file.path(),
            &controller,
            &controller,
            &runtime,
        )
        .expect_err("token failure");

        assert!(matches!(err, StartupError::Token(AgentTokenError::InvalidToken)));
        assert_eq!(controller.calls(), vec![RecordedCall::VerifyTokenBinding]);
        assert_eq!(runtime.start_call_count(), 0);
    }

    #[test]
    fn early_stop_on_netbird_failure() {
        let state_dir = TempDir::new().expect("state dir");
        let token_file = write_token(VALID_TOKEN);
        let config_file = write_config(
            state_dir.path(),
            token_file.path(),
            "alice-workstation",
            default_providers_toml(),
        );
        let controller = RecordingController::with_enroll_failure(
            AgentControllerError::InvalidAgentToken { status: 401 },
        );
        let runtime = FakeNetbirdRuntime::new(MESH_IP.parse().expect("ip"));

        let err = startup_until_provider_plan_with_deps(
            config_file.path(),
            &controller,
            &controller,
            &runtime,
        )
        .expect_err("netbird failure");

        assert!(matches!(err, StartupError::Netbird(_)));
        assert_eq!(
            controller.calls(),
            vec![RecordedCall::VerifyTokenBinding, RecordedCall::Enroll]
        );
        assert!(!controller
            .calls()
            .iter()
            .any(|call| matches!(call, RecordedCall::ProviderPlan { .. })));
        assert_eq!(runtime.start_call_count(), 0);
    }

    #[test]
    fn desired_state_payload_includes_all_providers_in_order() {
        let state_dir = TempDir::new().expect("state dir");
        let token_file = write_token(VALID_TOKEN);
        let config_file = write_config(
            state_dir.path(),
            token_file.path(),
            "alice-workstation",
            multi_provider_toml(),
        );
        let controller = RecordingController::success_plan(vec![
            ProviderPlanAssignment {
                provider_name: "first".into(),
                mesh_port: 18080,
            },
            ProviderPlanAssignment {
                provider_name: "second".into(),
                mesh_port: 18081,
            },
        ]);
        let runtime = FakeNetbirdRuntime::new(MESH_IP.parse().expect("ip"));

        startup_until_provider_plan_with_deps(
            config_file.path(),
            &controller,
            &controller,
            &runtime,
        )
        .expect("startup");

        let request = controller.last_plan_request();
        assert_eq!(request.agent_name, "alice-workstation");
        assert_eq!(request.providers.len(), 2);
        assert_eq!(request.providers[0].provider_name, "first");
        assert_eq!(request.providers[0].base_url, "http://10.0.0.1:1");
        assert_eq!(
            request.providers[0].health_url.as_deref(),
            Some("http://10.0.0.1:1/health")
        );
        assert_eq!(request.providers[1].provider_name, "second");
        assert_eq!(request.providers[1].base_url, "http://10.0.0.2:2/v1");
        assert_eq!(request.providers[1].models, vec!["b", "c"]);
        assert_eq!(request.providers[1].api_key.as_deref(), Some("replace-me"));
        assert_eq!(request.providers[1].mesh_port, Some(20042));
    }

    #[test]
    fn mesh_url_usage_for_provider_plan() {
        let state_dir = TempDir::new().expect("state dir");
        let token_file = write_token(VALID_TOKEN);
        let config_file = write_config(
            state_dir.path(),
            token_file.path(),
            "alice-workstation",
            default_providers_toml(),
        );

        let transport = Arc::new(RoutingHttpTransport::new());
        let controller = HttpAgentController::with_transport(
            &ControllerConfig {
                public_url: "https://controller.example.com".to_owned(),
                mesh_url: "http://100.64.0.1:7700".to_owned(),
            },
            transport.clone(),
        );
        let runtime = FakeNetbirdRuntime::new(MESH_IP.parse().expect("ip"));

        startup_until_provider_plan_with_deps(
            config_file.path(),
            &controller,
            &controller,
            &runtime,
        )
        .expect("startup");

        let urls = transport.recorded_urls();
        assert!(urls.iter().any(|url| url == "http://100.64.0.1:7700/provider-plan"));
        assert!(urls.iter().any(|url| url == "https://controller.example.com/enroll"));
    }

    #[test]
    fn plan_rejection_when_all_providers_rejected() {
        let state_dir = TempDir::new().expect("state dir");
        let token_file = write_token(VALID_TOKEN);
        let config_file = write_config(
            state_dir.path(),
            token_file.path(),
            "alice-workstation",
            default_providers_toml(),
        );
        let controller = RecordingController::with_plan_result(Ok(ProviderPlanResponse {
            assignments: vec![],
            rejections: vec![ProviderPlanRejection {
                provider_name: "ollama".into(),
                error: "port pool exhausted".into(),
            }],
            ..Default::default()
        }));
        let runtime = FakeNetbirdRuntime::new(MESH_IP.parse().expect("ip"));

        let err = startup_until_provider_plan_with_deps(
            config_file.path(),
            &controller,
            &controller,
            &runtime,
        )
        .expect_err("plan rejected");

        assert!(matches!(err, StartupError::PlanRejected { .. }));
        let message = err.to_string();
        assert!(message.contains("ollama"));
        assert!(message.contains("port pool exhausted"));
        assert!(!message.contains(VALID_TOKEN));
    }

    #[test]
    fn success_path_returns_planned_startup_state() {
        let state_dir = TempDir::new().expect("state dir");
        let token_file = write_token(VALID_TOKEN);
        let config_file = write_config(
            state_dir.path(),
            token_file.path(),
            "alice-workstation",
            default_providers_toml(),
        );
        let controller = RecordingController::success_plan(vec![ProviderPlanAssignment {
            provider_name: "ollama".into(),
            mesh_port: 18080,
        }]);
        let runtime = FakeNetbirdRuntime::new(MESH_IP.parse().expect("ip"));

        let state = startup_until_provider_plan_with_deps(
            config_file.path(),
            &controller,
            &controller,
            &runtime,
        )
        .expect("startup");

        assert_eq!(state.config.inner().agent_name, "alice-workstation");
        assert_eq!(state.token.expose_plaintext(), VALID_TOKEN);
        assert_eq!(
            state.netbird_session.mesh_ip,
            MESH_IP.parse::<std::net::IpAddr>().expect("mesh ip")
        );
        assert_eq!(state.provider_plan.assignments.len(), 1);
        assert_eq!(state.provider_plan.assignments[0].provider_name, "ollama");
        assert_eq!(state.provider_plan.assignments[0].mesh_port, 18080);

        let token_debug = format!("{:?}", state.token);
        assert!(!token_debug.contains(VALID_TOKEN));
    }
