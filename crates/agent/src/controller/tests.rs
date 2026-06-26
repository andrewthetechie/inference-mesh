    use super::*;
    use std::sync::Mutex;

    use common::{
        ActivatedProvider, ProviderActivationStatus, ProviderHealth, ProviderHeartbeat,
        ProviderPlanAssignment,
    };

    use crate::token::agent_token_for_test;

    const SECRET_TOKEN: &str =
        "llmr_agent_deadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef";

    fn test_config() -> ControllerConfig {
        ControllerConfig {
            public_url: "https://controller.example.com".to_owned(),
            mesh_url: "http://100.64.0.1:7700".to_owned(),
        }
    }

    struct RecordingHttpTransport {
        last_url: Mutex<Option<String>>,
        last_auth: Mutex<Option<String>>,
        last_body: Mutex<Option<String>>,
        response: HttpResponse,
        transport_error: Option<HttpTransportError>,
    }

    impl RecordingHttpTransport {
        fn new(response: HttpResponse) -> Self {
            Self {
                last_url: Mutex::new(None),
                last_auth: Mutex::new(None),
                last_body: Mutex::new(None),
                response,
                transport_error: None,
            }
        }

        fn failing(error: HttpTransportError) -> Self {
            Self {
                last_url: Mutex::new(None),
                last_auth: Mutex::new(None),
                last_body: Mutex::new(None),
                response: HttpResponse {
                    status: 0,
                    body: String::new(),
                },
                transport_error: Some(error),
            }
        }

        fn take_request(&self) -> (String, String, String) {
            let url = self
                .last_url
                .lock()
                .expect("lock url")
                .clone()
                .expect("url recorded");
            let auth = self
                .last_auth
                .lock()
                .expect("lock auth")
                .clone()
                .expect("auth recorded");
            let body = self
                .last_body
                .lock()
                .expect("lock body")
                .clone()
                .expect("body recorded");
            (url, auth, body)
        }
    }

    impl HttpTransport for RecordingHttpTransport {
        fn post_json(
            &self,
            url: &str,
            bearer_token: &str,
            body: &str,
        ) -> Result<HttpResponse, HttpTransportError> {
            if let Some(err) = &self.transport_error {
                return Err(err.clone());
            }
            *self.last_url.lock().expect("lock url") = Some(url.to_owned());
            *self.last_auth.lock().expect("lock auth") = Some(bearer_token.to_owned());
            *self.last_body.lock().expect("lock body") = Some(body.to_owned());
            Ok(self.response.clone())
        }

        fn post_json_public(
            &self,
            url: &str,
            body: &str,
        ) -> Result<HttpResponse, HttpTransportError> {
            self.post_json(url, "", body)
        }

        fn get_json_public(&self, url: &str) -> Result<HttpResponse, HttpTransportError> {
            if let Some(err) = &self.transport_error {
                return Err(err.clone());
            }
            *self.last_url.lock().expect("lock url") = Some(url.to_owned());
            *self.last_auth.lock().expect("lock auth") = Some(String::new());
            *self.last_body.lock().expect("lock body") = Some(String::new());
            Ok(self.response.clone())
        }

        fn delete_bearer(
            &self,
            url: &str,
            bearer_token: &str,
        ) -> Result<HttpResponse, HttpTransportError> {
            self.post_json(url, bearer_token, "")
        }
    }

    fn client_with_transport(
        config: &ControllerConfig,
        transport: RecordingHttpTransport,
    ) -> HttpAgentController {
        HttpAgentController::with_transport(config, Arc::new(transport))
    }

    fn error_body(code: &str, message: &str) -> String {
        serde_json::json!({
            "error": {
                "code": code,
                "message": message,
            }
        })
        .to_string()
    }

    #[test]
    fn mesh_endpoints_use_mesh_url() {
        let recording = Arc::new(RecordingHttpTransport::new(HttpResponse {
            status: 200,
            body: r#"{"assignments":[],"rejections":[]}"#.to_owned(),
        }));
        let config = test_config();
        let client = HttpAgentController::with_transport(&config, recording.clone());

        client
            .request_provider_plan(
                SECRET_TOKEN,
                &ProviderPlanRequest {
                    agent_name: "alice-workstation".into(),
                    providers: vec![],
                },
            )
            .expect("provider plan");

        let (url, auth, body) = {
            let transport = recording.as_ref();
            transport.take_request()
        };
        assert_eq!(url, "http://100.64.0.1:7700/provider-plan");
        assert_eq!(auth, format_bearer(SECRET_TOKEN));
        assert!(!body.contains(SECRET_TOKEN));
        assert!(body.contains("alice-workstation"));
    }

    #[test]
    fn enroll_success_and_url_selection() {
        let recording = Arc::new(RecordingHttpTransport::new(HttpResponse {
            status: 200,
            body: r#"{"setup_key":"setup-123"}"#.to_owned(),
        }));
        let config = test_config();
        let client = HttpAgentController::with_transport(&config, recording.clone());

        let response = client
            .enroll("alice-workstation", SECRET_TOKEN)
            .expect("enroll");

        assert_eq!(response.setup_key, "setup-123");
        let (url, auth, body) = recording.take_request();
        assert_eq!(url, "https://controller.example.com/enroll");
        assert_eq!(auth, format_bearer(SECRET_TOKEN));
        assert!(!body.contains(SECRET_TOKEN));
        assert_eq!(body, r#"{"agent_name":"alice-workstation"}"#);
    }

    #[test]
    fn provider_plan_success() {
        let recording = Arc::new(RecordingHttpTransport::new(HttpResponse {
            status: 200,
            body: r#"{"assignments":[{"provider_name":"ollama","mesh_port":18080}],"rejections":[]}"#
                .to_owned(),
        }));
        let client = HttpAgentController::with_transport(&test_config(), recording.clone());

        let response = client
            .request_provider_plan(
                SECRET_TOKEN,
                &ProviderPlanRequest {
                    agent_name: "alice-workstation".into(),
                    providers: vec![],
                },
            )
            .expect("plan");

        assert_eq!(
            response.assignments,
            vec![ProviderPlanAssignment {
                provider_name: "ollama".into(),
                mesh_port: 18080,
            }]
        );
        let (url, _, _) = recording.take_request();
        assert_eq!(url, "http://100.64.0.1:7700/provider-plan");
    }

    #[test]
    fn register_heartbeat_deregister_return_on_204() {
        let recording = Arc::new(RecordingHttpTransport::new(HttpResponse {
            status: 204,
            body: String::new(),
        }));
        let client = HttpAgentController::with_transport(&test_config(), recording.clone());

        client
            .register_providers(
                SECRET_TOKEN,
                &RegisterProvidersRequest {
                    agent_name: "alice-workstation".into(),
                    mesh_ip: "10.0.0.5".into(),
                    providers: vec![ActivatedProvider {
                        provider_name: "ollama".into(),
                        litellm_adapter: "ollama".into(),
                        models: vec!["llama3".into()],
                        mesh_port: 18080,
                        health: ProviderHealth {
                            healthy: true,
                            status_message: None,
                        },
                        activation_status: ProviderActivationStatus::Active,
                    }],
                },
            )
            .expect("register");
        let (url, _, _) = recording.take_request();
        assert_eq!(url, "http://100.64.0.1:7700/register");

        let recording = Arc::new(RecordingHttpTransport::new(HttpResponse {
            status: 204,
            body: String::new(),
        }));
        let client = HttpAgentController::with_transport(&test_config(), recording.clone());
        client
            .heartbeat(
                SECRET_TOKEN,
                &HeartbeatRequest {
                    agent_name: "alice-workstation".into(),
                    providers: vec![ProviderHeartbeat {
                        provider_name: "ollama".into(),
                        health: ProviderHealth {
                            healthy: true,
                            status_message: None,
                        },
                    }],
                },
            )
            .expect("heartbeat");
        let (url, _, _) = recording.take_request();
        assert_eq!(url, "http://100.64.0.1:7700/heartbeat");

        let recording = Arc::new(RecordingHttpTransport::new(HttpResponse {
            status: 204,
            body: String::new(),
        }));
        let client = HttpAgentController::with_transport(&test_config(), recording.clone());
        client
            .deregister(
                SECRET_TOKEN,
                &DeregisterAgentRequest {
                    agent_name: "alice-workstation".into(),
                },
            )
            .expect("deregister");
        let (url, _, _) = recording.take_request();
        assert_eq!(url, "http://100.64.0.1:7700/deregister");
    }

    #[test]
    fn maps_401_invalid_agent_token() {
        let client = client_with_transport(
            &test_config(),
            RecordingHttpTransport::new(HttpResponse {
                status: 401,
                body: error_body("invalid_agent_token", "Agent token is missing, invalid, or revoked."),
            }),
        );

        let err = client
            .enroll("alice-workstation", SECRET_TOKEN)
            .expect_err("401");

        assert_eq!(
            err,
            AgentControllerError::InvalidAgentToken { status: 401 }
        );
    }

    #[test]
    fn maps_403_agent_name_mismatch() {
        let client = client_with_transport(
            &test_config(),
            RecordingHttpTransport::new(HttpResponse {
                status: 403,
                body: error_body("agent_name_mismatch", "Agent token is not valid for the requested agent name."),
            }),
        );

        let err = client
            .request_provider_plan(
                SECRET_TOKEN,
                &ProviderPlanRequest {
                    agent_name: "other-agent".into(),
                    providers: vec![],
                },
            )
            .expect_err("403");

        assert_eq!(err, AgentControllerError::AgentNameMismatch { status: 403 });
    }

    #[test]
    fn maps_400_invalid_request() {
        let client = client_with_transport(
            &test_config(),
            RecordingHttpTransport::new(HttpResponse {
                status: 400,
                body: error_body("invalid_agent_name", "bad agent name"),
            }),
        );

        let err = client
            .enroll("bad name", SECRET_TOKEN)
            .expect_err("400");

        assert_eq!(
            err,
            AgentControllerError::InvalidRequest {
                status: 400,
                code: "invalid_agent_name".to_owned(),
                message: "bad agent name".to_owned(),
            }
        );
    }

    #[test]
    fn maps_409_registration_plan_mismatch() {
        let client = client_with_transport(
            &test_config(),
            RecordingHttpTransport::new(HttpResponse {
                status: 409,
                body: error_body("registration_plan_mismatch", "plan mismatch"),
            }),
        );

        let err = client
            .register_providers(
                SECRET_TOKEN,
                &RegisterProvidersRequest {
                    agent_name: "alice-workstation".into(),
                    mesh_ip: "10.0.0.5".into(),
                    providers: vec![],
                },
            )
            .expect_err("409");

        assert_eq!(
            err,
            AgentControllerError::RegistrationPlanMismatch { status: 409 }
        );
    }

    #[test]
    fn maps_5xx_server_error() {
        let client = client_with_transport(
            &test_config(),
            RecordingHttpTransport::new(HttpResponse {
                status: 502,
                body: error_body("netbird_unavailable", "NetBird setup key could not be created"),
            }),
        );

        let err = client
            .enroll("alice-workstation", SECRET_TOKEN)
            .expect_err("502");

        assert_eq!(
            err,
            AgentControllerError::ServerError {
                status: 502,
                code: "netbird_unavailable".to_owned(),
                message: "NetBird setup key could not be created".to_owned(),
            }
        );
    }

    #[test]
    fn maps_transport_error() {
        let client = client_with_transport(
            &test_config(),
            RecordingHttpTransport::failing(HttpTransportError::RequestFailed),
        );

        let err = client
            .heartbeat(
                SECRET_TOKEN,
                &HeartbeatRequest {
                    agent_name: "alice-workstation".into(),
                    providers: vec![],
                },
            )
            .expect_err("transport");

        assert_eq!(err, AgentControllerError::TransportError);
    }

    #[test]
    fn maps_malformed_success_response() {
        let client = client_with_transport(
            &test_config(),
            RecordingHttpTransport::new(HttpResponse {
                status: 200,
                body: "not-json".to_owned(),
            }),
        );

        let err = client
            .enroll("alice-workstation", SECRET_TOKEN)
            .expect_err("malformed");

        assert_eq!(
            err,
            AgentControllerError::MalformedResponse { status: 200 }
        );
    }

    #[test]
    fn token_redaction_in_errors_and_debug() {
        let client = client_with_transport(
            &test_config(),
            RecordingHttpTransport::new(HttpResponse {
                status: 401,
                body: error_body("invalid_agent_token", SECRET_TOKEN),
            }),
        );

        let err = client
            .enroll("alice-workstation", SECRET_TOKEN)
            .expect_err("401");
        let display = err.to_string();
        let debug = format!("{err:?}");

        assert!(!display.contains(SECRET_TOKEN));
        assert!(!debug.contains(SECRET_TOKEN));

        let controller_debug = format!("{client:?}");
        assert!(!controller_debug.contains(SECRET_TOKEN));
    }

    #[test]
    fn verify_token_binding_uses_provider_plan() {
        let recording = Arc::new(RecordingHttpTransport::new(HttpResponse {
            status: 200,
            body: r#"{"assignments":[],"rejections":[]}"#.to_owned(),
        }));
        let client = HttpAgentController::with_transport(&test_config(), recording.clone());
        let token = agent_token_for_test(SECRET_TOKEN);

        client
            .verify_token_binding("alice-workstation", &token)
            .expect("binding ok");

        let (_, auth, body) = recording.take_request();
        assert_eq!(auth, format_bearer(SECRET_TOKEN));
        assert!(!body.contains(SECRET_TOKEN));
        assert!(body.contains(r#""providers":[]"#));
    }

    #[test]
    fn verify_token_binding_maps_invalid_token() {
        let client = client_with_transport(
            &test_config(),
            RecordingHttpTransport::new(HttpResponse {
                status: 401,
                body: error_body("invalid_agent_token", "revoked"),
            }),
        );
        let token = agent_token_for_test(SECRET_TOKEN);

        let err = client
            .verify_token_binding("alice-workstation", &token)
            .expect_err("invalid");

        assert_eq!(err, ControllerBindingError::InvalidToken);
    }

    #[test]
    fn verify_token_binding_maps_name_mismatch() {
        let client = client_with_transport(
            &test_config(),
            RecordingHttpTransport::new(HttpResponse {
                status: 403,
                body: error_body("agent_name_mismatch", "mismatch"),
            }),
        );
        let token = agent_token_for_test(SECRET_TOKEN);

        let err = client
            .verify_token_binding("alice-workstation", &token)
            .expect_err("mismatch");

        assert_eq!(err, ControllerBindingError::AgentNameMismatch);
    }

    #[test]
    fn join_url_strips_trailing_slash() {
        assert_eq!(
            join_url("https://controller.example.com/", "/enroll"),
            "https://controller.example.com/enroll"
        );
    }
