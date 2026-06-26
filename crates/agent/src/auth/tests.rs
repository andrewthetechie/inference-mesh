    use super::*;
    use std::sync::{Arc, Mutex};

    use crate::config::{AgentConfig, ControllerConfig, NetbirdConfig};
    use crate::config::ControllerConfig as HttpControllerConfig;
    use crate::controller::{HttpAgentController, HttpResponse, HttpTransport, HttpTransportError};

    const SECRET_HANDLE: &str = "poll-secret-handle-deadbeef";
    const AUTH_URL: &str = "https://authentik.example.com/authorize?state=abc";

    struct FixedConfigLoader {
        config: ValidatedAgentConfig,
    }

    impl ConfigLoader for FixedConfigLoader {
        fn load_validated_config(&self) -> Result<ValidatedAgentConfig, AgentAuthError> {
            Ok(self.config.clone())
        }
    }

    struct ScriptAuthClient {
        start_response: AuthStartResponse,
        poll_responses: Mutex<Vec<Result<AuthPollResponse, AgentAuthError>>>,
    }

    impl ScriptAuthClient {
        fn pending_then_complete(start: AuthStartResponse) -> Self {
            Self {
                start_response: start,
                poll_responses: Mutex::new(vec![
                    Ok(AuthPollResponse::Pending),
                    Ok(AuthPollResponse::Complete {
                        display_name: "Alice Smith".to_owned(),
                        expires_at: "2025-06-01T13:00:00.000Z".to_owned(),
                    }),
                ]),
            }
        }
    }

    impl AgentAuthClient for ScriptAuthClient {
        fn start_operator_auth(&self, login_hint: &str) -> Result<AuthStartResponse, AgentAuthError> {
            assert_eq!(login_hint, "alice");
            Ok(self.start_response.clone())
        }

        fn poll_operator_auth(&self, polling_handle: &str) -> Result<AuthPollResponse, AgentAuthError> {
            assert_eq!(polling_handle, SECRET_HANDLE);
            let mut responses = self.poll_responses.lock().expect("poll responses");
            if responses.is_empty() {
                return Ok(AuthPollResponse::Pending);
            }
            responses.remove(0)
        }
    }

    struct RecordingBrowserOpener {
        opened: Mutex<Vec<String>>,
        result: Result<(), BrowserOpenError>,
    }

    impl BrowserOpener for RecordingBrowserOpener {
        fn open_url(&self, url: &str) -> Result<(), BrowserOpenError> {
            self.opened.lock().expect("opened").push(url.to_owned());
            self.result.clone()
        }
    }

    struct ScriptClock {
        now: Mutex<String>,
        sleeps: Mutex<Vec<Duration>>,
    }

    impl ScriptClock {
        fn new(now: &str) -> Self {
            Self {
                now: Mutex::new(now.to_owned()),
                sleeps: Mutex::new(Vec::new()),
            }
        }

    }

    impl AuthClock for ScriptClock {
        fn now_iso(&self) -> String {
            self.now.lock().expect("now").clone()
        }

        fn sleep(&self, duration: Duration) {
            self.sleeps.lock().expect("sleeps").push(duration);
        }
    }

    struct RecordingPresenter {
        printed_urls: Mutex<Vec<String>>,
        browser_warnings: Mutex<u32>,
        poll_warnings: Mutex<u32>,
    }

    impl RecordingPresenter {
        fn new() -> Self {
            Self {
                printed_urls: Mutex::new(Vec::new()),
                browser_warnings: Mutex::new(0),
                poll_warnings: Mutex::new(0),
            }
        }
    }

    impl AuthPresenter for RecordingPresenter {
        fn print_authorization_url(&self, url: &str) {
            self.printed_urls.lock().expect("urls").push(url.to_owned());
        }

        fn warn_browser_open_failed(&self) {
            *self.browser_warnings.lock().expect("browser") += 1;
        }

        fn warn_poll_transport_failed(&self) {
            *self.poll_warnings.lock().expect("poll") += 1;
        }
    }

    fn test_validated_config(state_dir: PathBuf) -> ValidatedAgentConfig {
        validate_config(AgentConfig {
            agent_name: "alice-workstation".to_owned(),
            agent_token_path: PathBuf::from("/etc/llm-router/agent-token"),
            agent_state_dir: state_dir,
            controller: ControllerConfig {
                public_url: "https://controller.example.com".to_owned(),
                mesh_url: "http://100.64.0.1:7700".to_owned(),
            },
            netbird: NetbirdConfig {
                management_url: "https://netbird.example.com".to_owned(),
            },
            providers: vec![],
        })
        .expect("validate config")
    }

    fn start_response() -> AuthStartResponse {
        AuthStartResponse::for_test(
            AUTH_URL,
            SECRET_HANDLE,
            "2025-06-01T12:10:00.000Z",
        )
    }

    #[test]
    fn auth_start_request_uses_public_url_and_login_hint_shape() {
        struct SequenceTransport {
            responses: Mutex<Vec<HttpResponse>>,
            urls: Mutex<Vec<String>>,
            auths: Mutex<Vec<String>>,
            bodies: Mutex<Vec<String>>,
        }

        impl HttpTransport for SequenceTransport {
            fn post_json(
                &self,
                _url: &str,
                _bearer_token: &str,
                _body: &str,
            ) -> Result<HttpResponse, HttpTransportError> {
                unreachable!("auth start test should not use bearer POST")
            }

            fn post_json_public(
                &self,
                url: &str,
                body: &str,
            ) -> Result<HttpResponse, HttpTransportError> {
                self.urls.lock().expect("urls").push(url.to_owned());
                self.auths.lock().expect("auth").push(String::new());
                self.bodies.lock().expect("bodies").push(body.to_owned());
                Ok(self.responses.lock().expect("responses").remove(0))
            }

            fn get_json_public(&self, url: &str) -> Result<HttpResponse, HttpTransportError> {
                self.urls.lock().expect("urls").push(url.to_owned());
                Ok(self.responses.lock().expect("responses").remove(0))
            }

            fn delete_bearer(
                &self,
                url: &str,
                bearer_token: &str,
            ) -> Result<HttpResponse, HttpTransportError> {
                self.post_json(url, bearer_token, "")
            }
        }

        let transport = Arc::new(SequenceTransport {
            responses: Mutex::new(vec![HttpResponse {
                status: 200,
                body: format!(
                    r#"{{"authorization_url":"{AUTH_URL}","polling_handle":"{SECRET_HANDLE}","expires_at":"2025-06-01T12:10:00.000Z"}}"#
                ),
            }]),
            urls: Mutex::new(Vec::new()),
            auths: Mutex::new(Vec::new()),
            bodies: Mutex::new(Vec::new()),
        });

        let client = HttpAgentController::with_transport(
            &HttpControllerConfig {
                public_url: "https://controller.example.com".to_owned(),
                mesh_url: "http://100.64.0.1:7700".to_owned(),
            },
            transport.clone(),
        );

        let response = client
            .start_operator_auth("alice")
            .expect("auth start");

        assert_eq!(response.authorization_url, AUTH_URL);
        assert_eq!(response.expires_at, "2025-06-01T12:10:00.000Z");

        let urls = transport.urls.lock().expect("urls").clone();
        assert_eq!(urls, vec!["https://controller.example.com/auth/start"]);
        assert_eq!(
            transport.bodies.lock().expect("bodies")[0],
            r#"{"login_hint":"alice"}"#
        );
        assert!(transport.auths.lock().expect("auth")[0].is_empty());
        assert!(format!("{response:?}").contains("<redacted>"));
        assert!(!format!("{response:?}").contains(SECRET_HANDLE));
    }

    #[test]
    fn auth_poll_uses_public_url_not_mesh() {
        struct SequenceTransport {
            responses: Mutex<Vec<HttpResponse>>,
            urls: Mutex<Vec<String>>,
        }

        impl HttpTransport for SequenceTransport {
            fn post_json(
                &self,
                _url: &str,
                _bearer_token: &str,
                _body: &str,
            ) -> Result<HttpResponse, HttpTransportError> {
                unreachable!("poll test should not POST")
            }

            fn post_json_public(
                &self,
                _url: &str,
                _body: &str,
            ) -> Result<HttpResponse, HttpTransportError> {
                unreachable!("poll test should not POST")
            }

            fn get_json_public(&self, url: &str) -> Result<HttpResponse, HttpTransportError> {
                self.urls.lock().expect("urls").push(url.to_owned());
                Ok(self.responses.lock().expect("responses").remove(0))
            }

            fn delete_bearer(
                &self,
                url: &str,
                bearer_token: &str,
            ) -> Result<HttpResponse, HttpTransportError> {
                self.post_json(url, bearer_token, "")
            }
        }

        let transport = Arc::new(SequenceTransport {
            responses: Mutex::new(vec![HttpResponse {
                status: 200,
                body: r#"{"status":"pending"}"#.to_owned(),
            }]),
            urls: Mutex::new(Vec::new()),
        });

        let client = HttpAgentController::with_transport(
            &HttpControllerConfig {
                public_url: "https://controller.example.com".to_owned(),
                mesh_url: "http://100.64.0.1:7700".to_owned(),
            },
            transport.clone(),
        );

        let response = client
            .poll_operator_auth(SECRET_HANDLE)
            .expect("poll");
        assert_eq!(response, AuthPollResponse::Pending);
        assert_eq!(
            transport.urls.lock().expect("urls")[0],
            format!("https://controller.example.com/auth/poll/{SECRET_HANDLE}")
        );
        assert_ne!(
            transport.urls.lock().expect("urls")[0],
            format!("http://100.64.0.1:7700/auth/poll/{SECRET_HANDLE}")
        );
    }

    #[test]
    fn run_operator_auth_prints_url_and_opens_browser() {
        let dir = tempfile::tempdir().expect("temp dir");
        let config_loader = FixedConfigLoader {
            config: test_validated_config(dir.path().to_path_buf()),
        };
        let client = ScriptAuthClient::pending_then_complete(start_response());
        let browser = RecordingBrowserOpener {
            opened: Mutex::new(Vec::new()),
            result: Ok(()),
        };
        let clock = ScriptClock::new("2025-06-01T12:00:00.000Z");
        let presenter = RecordingPresenter::new();

        let session = run_operator_auth_with_presenter(
            "alice",
            &config_loader,
            &client,
            &browser,
            &clock,
            &presenter,
            Duration::from_millis(1),
        )
        .expect("auth complete");

        assert_eq!(presenter.printed_urls.lock().expect("urls").len(), 1);
        assert_eq!(presenter.printed_urls.lock().expect("urls")[0], AUTH_URL);
        assert_eq!(browser.opened.lock().expect("opened")[0], AUTH_URL);
        assert_eq!(session.display_name(), "Alice Smith");
        assert_eq!(
            *clock.sleeps.lock().expect("sleeps"),
            vec![Duration::from_millis(1)]
        );
    }

    #[test]
    fn run_operator_auth_continues_when_browser_open_fails() {
        let dir = tempfile::tempdir().expect("temp dir");
        let config_loader = FixedConfigLoader {
            config: test_validated_config(dir.path().to_path_buf()),
        };
        let client = ScriptAuthClient::pending_then_complete(start_response());
        let browser = RecordingBrowserOpener {
            opened: Mutex::new(Vec::new()),
            result: Err(BrowserOpenError::Unavailable),
        };
        let clock = ScriptClock::new("2025-06-01T12:00:00.000Z");
        let presenter = RecordingPresenter::new();

        run_operator_auth_with_presenter(
            "alice",
            &config_loader,
            &client,
            &browser,
            &clock,
            &presenter,
            Duration::from_millis(1),
        )
        .expect("auth complete");

        assert_eq!(*presenter.browser_warnings.lock().expect("browser"), 1);
    }

    #[test]
    fn run_operator_auth_pending_to_complete_persists_session() {
        let dir = tempfile::tempdir().expect("temp dir");
        let config_loader = FixedConfigLoader {
            config: test_validated_config(dir.path().to_path_buf()),
        };
        let client = ScriptAuthClient::pending_then_complete(start_response());
        let browser = RecordingBrowserOpener {
            opened: Mutex::new(Vec::new()),
            result: Ok(()),
        };
        let clock = ScriptClock::new("2025-06-01T12:00:00.000Z");
        let presenter = RecordingPresenter::new();

        let session = run_operator_auth_with_presenter(
            "alice",
            &config_loader,
            &client,
            &browser,
            &clock,
            &presenter,
            Duration::from_millis(1),
        )
        .expect("auth complete");

        let loaded = load_operator_session(dir.path()).expect("load session");
        assert_eq!(loaded, session);
        assert_eq!(loaded.display_name(), "Alice Smith");
        assert_eq!(loaded.expires_at(), "2025-06-01T13:00:00.000Z");
    }

    #[test]
    fn run_operator_auth_poll_cadence_without_busy_looping() {
        let dir = tempfile::tempdir().expect("temp dir");
        let config_loader = FixedConfigLoader {
            config: test_validated_config(dir.path().to_path_buf()),
        };
        let client = ScriptAuthClient {
            start_response: start_response(),
            poll_responses: Mutex::new(vec![
                Ok(AuthPollResponse::Pending),
                Ok(AuthPollResponse::Pending),
                Ok(AuthPollResponse::Complete {
                    display_name: "Alice Smith".to_owned(),
                    expires_at: "2025-06-01T13:00:00.000Z".to_owned(),
                }),
            ]),
        };
        let browser = RecordingBrowserOpener {
            opened: Mutex::new(Vec::new()),
            result: Ok(()),
        };
        let clock = ScriptClock::new("2025-06-01T12:00:00.000Z");
        let presenter = RecordingPresenter::new();
        let interval = Duration::from_secs(2);

        run_operator_auth_with_presenter(
            "alice",
            &config_loader,
            &client,
            &browser,
            &clock,
            &presenter,
            interval,
        )
        .expect("auth complete");

        assert_eq!(
            *clock.sleeps.lock().expect("sleeps"),
            vec![interval, interval]
        );
    }

    #[test]
    fn run_operator_auth_unknown_handle_is_terminal() {
        let dir = tempfile::tempdir().expect("temp dir");
        let config_loader = FixedConfigLoader {
            config: test_validated_config(dir.path().to_path_buf()),
        };
        let client = ScriptAuthClient {
            start_response: start_response(),
            poll_responses: Mutex::new(vec![Err(AgentAuthError::AuthPollUnknownHandle)]),
        };
        let browser = RecordingBrowserOpener {
            opened: Mutex::new(Vec::new()),
            result: Ok(()),
        };
        let clock = ScriptClock::new("2025-06-01T12:00:00.000Z");
        let presenter = RecordingPresenter::new();

        let err = run_operator_auth_with_presenter(
            "alice",
            &config_loader,
            &client,
            &browser,
            &clock,
            &presenter,
            Duration::from_millis(1),
        )
        .expect_err("unknown handle");

        assert_eq!(err, AgentAuthError::AuthPollUnknownHandle);
        assert!(clock.sleeps.lock().expect("sleeps").is_empty());
    }

    #[test]
    fn run_operator_auth_failed_and_expired_statuses() {
        let dir = tempfile::tempdir().expect("temp dir");
        let config_loader = FixedConfigLoader {
            config: test_validated_config(dir.path().to_path_buf()),
        };
        let browser = RecordingBrowserOpener {
            opened: Mutex::new(Vec::new()),
            result: Ok(()),
        };
        let clock = ScriptClock::new("2025-06-01T12:00:00.000Z");
        let presenter = RecordingPresenter::new();

        let failed_client = ScriptAuthClient {
            start_response: start_response(),
            poll_responses: Mutex::new(vec![Ok(AuthPollResponse::Failed)]),
        };
        assert_eq!(
            run_operator_auth_with_presenter(
                "alice",
                &config_loader,
                &failed_client,
                &browser,
                &clock,
                &presenter,
                Duration::from_millis(1),
            )
            .expect_err("failed"),
            AgentAuthError::AuthFailed
        );

        let expired_client = ScriptAuthClient {
            start_response: start_response(),
            poll_responses: Mutex::new(vec![Ok(AuthPollResponse::Expired)]),
        };
        assert_eq!(
            run_operator_auth_with_presenter(
                "alice",
                &config_loader,
                &expired_client,
                &browser,
                &clock,
                &presenter,
                Duration::from_millis(1),
            )
            .expect_err("expired"),
            AgentAuthError::AuthExpired
        );
    }

    #[test]
    fn run_operator_auth_retries_transient_poll_transport_failure() {
        let dir = tempfile::tempdir().expect("temp dir");
        let config_loader = FixedConfigLoader {
            config: test_validated_config(dir.path().to_path_buf()),
        };
        let client = ScriptAuthClient {
            start_response: start_response(),
            poll_responses: Mutex::new(vec![
                Err(AgentAuthError::AuthPollTransportFailed),
                Ok(AuthPollResponse::Complete {
                    display_name: "Alice Smith".to_owned(),
                    expires_at: "2025-06-01T13:00:00.000Z".to_owned(),
                }),
            ]),
        };
        let browser = RecordingBrowserOpener {
            opened: Mutex::new(Vec::new()),
            result: Ok(()),
        };
        let clock = ScriptClock::new("2025-06-01T12:00:00.000Z");
        let presenter = RecordingPresenter::new();

        run_operator_auth_with_presenter(
            "alice",
            &config_loader,
            &client,
            &browser,
            &clock,
            &presenter,
            Duration::from_millis(1),
        )
        .expect("auth complete");

        assert_eq!(*presenter.poll_warnings.lock().expect("poll"), 1);
        assert_eq!(
            *clock.sleeps.lock().expect("sleeps"),
            vec![Duration::from_millis(1)]
        );
    }

    #[test]
    fn run_operator_auth_local_expiry_cutoff() {
        let dir = tempfile::tempdir().expect("temp dir");
        let config_loader = FixedConfigLoader {
            config: test_validated_config(dir.path().to_path_buf()),
        };
        let client = ScriptAuthClient {
            start_response: start_response(),
            poll_responses: Mutex::new(vec![]),
        };
        let browser = RecordingBrowserOpener {
            opened: Mutex::new(Vec::new()),
            result: Ok(()),
        };
        let clock = ScriptClock::new("2025-06-01T12:10:00.000Z");
        let presenter = RecordingPresenter::new();

        assert_eq!(
            run_operator_auth_with_presenter(
                "alice",
                &config_loader,
                &client,
                &browser,
                &clock,
                &presenter,
                Duration::from_millis(1),
            )
            .expect_err("local expiry"),
            AgentAuthError::AuthExpired
        );
    }

    #[test]
    fn save_operator_session_replaces_prior_session_atomically() {
        let dir = tempfile::tempdir().expect("temp dir");
        let first = StoredOperatorSession::new(
            "first-handle",
            "First Operator",
            "2025-06-01T12:00:00.000Z",
        );
        let second = StoredOperatorSession::new(
            "second-handle",
            "Second Operator",
            "2025-06-01T13:00:00.000Z",
        );

        save_operator_session(dir.path(), &first).expect("save first");
        save_operator_session(dir.path(), &second).expect("save second");

        let loaded = load_operator_session(dir.path()).expect("load");
        assert_eq!(loaded, second);
        assert!(!dir.path().join(format!("{OPERATOR_SESSION_FILENAME}.tmp")).exists());
    }

    #[test]
    fn operator_session_file_has_restrictive_permissions_on_unix() {
        let dir = tempfile::tempdir().expect("temp dir");
        let session = StoredOperatorSession::new(
            SECRET_HANDLE,
            "Alice Smith",
            "2025-06-01T13:00:00.000Z",
        );
        save_operator_session(dir.path(), &session).expect("save");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(operator_session_path(dir.path()))
                .expect("metadata")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn session_storage_redacts_secrets_in_debug_and_display() {
        let session = StoredOperatorSession::new(
            SECRET_HANDLE,
            "Alice Smith",
            "2025-06-01T13:00:00.000Z",
        );
        let debug = format!("{session:?}");
        let display = session.to_string();
        let err = AgentAuthError::SessionPersist {
            message: "test".to_owned(),
        }
        .to_string();

        assert!(debug.contains("<redacted>"));
        assert!(!debug.contains(SECRET_HANDLE));
        assert!(display.contains("Alice Smith"));
        assert!(!display.contains(SECRET_HANDLE));
        assert!(!err.contains(SECRET_HANDLE));
    }

    #[test]
    fn auth_poll_unknown_handle_maps_from_http_404() {
        struct Transport {
            response: HttpResponse,
        }

        impl HttpTransport for Transport {
            fn post_json(
                &self,
                _url: &str,
                _bearer_token: &str,
                _body: &str,
            ) -> Result<HttpResponse, HttpTransportError> {
                unreachable!()
            }

            fn post_json_public(
                &self,
                _url: &str,
                _body: &str,
            ) -> Result<HttpResponse, HttpTransportError> {
                unreachable!()
            }

            fn get_json_public(&self, _url: &str) -> Result<HttpResponse, HttpTransportError> {
                Ok(self.response.clone())
            }

            fn delete_bearer(
                &self,
                _url: &str,
                _bearer_token: &str,
            ) -> Result<HttpResponse, HttpTransportError> {
                Ok(self.response.clone())
            }
        }

        let client = HttpAgentController::with_transport(
            &HttpControllerConfig {
                public_url: "https://controller.example.com".to_owned(),
                mesh_url: "http://100.64.0.1:7700".to_owned(),
            },
            Arc::new(Transport {
                response: HttpResponse {
                    status: 404,
                    body: r#"{"error":"unknown polling handle"}"#.to_owned(),
                },
            }),
        );

        assert_eq!(
            client.poll_operator_auth(SECRET_HANDLE).expect_err("404"),
            AgentAuthError::AuthPollUnknownHandle
        );
    }

mod tokens {
    use super::super::*;
    use std::sync::{Arc, Mutex};

    use crate::config::{validate_config, AgentConfig, ControllerConfig, NetbirdConfig};
    use crate::config::ControllerConfig as HttpControllerConfig;
    use crate::controller::{HttpAgentController, HttpResponse, HttpTransport, HttpTransportError};

    const SECRET_HANDLE: &str = "poll-secret-handle-deadbeef";
    const SECRET_AGENT_TOKEN: &str =
        "llmr_agent_deadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef";

    struct FixedConfigLoader {
        config: ValidatedAgentConfig,
    }

    impl ConfigLoader for FixedConfigLoader {
        fn load_validated_config(&self) -> Result<ValidatedAgentConfig, AgentAuthError> {
            Ok(self.config.clone())
        }
    }

    struct ScriptClock {
        now: String,
    }

    impl AuthClock for ScriptClock {
        fn now_iso(&self) -> String {
            self.now.clone()
        }

        fn sleep(&self, _duration: Duration) {}
    }

    struct RecordingPresenter {
        printed: Mutex<Vec<String>>,
    }

    impl RecordingPresenter {
        fn new() -> Self {
            Self {
                printed: Mutex::new(Vec::new()),
            }
        }
    }

    impl TokenPresenter for RecordingPresenter {
        fn print_created_token(&self, token: &str) {
            self.printed.lock().expect("printed").push(token.to_owned());
        }
    }

    fn test_validated_config(state_dir: PathBuf) -> ValidatedAgentConfig {
        validate_config(AgentConfig {
            agent_name: "alice-workstation".to_owned(),
            agent_token_path: PathBuf::from("/etc/llm-router/agent-token"),
            agent_state_dir: state_dir,
            controller: ControllerConfig {
                public_url: "https://controller.example.com".to_owned(),
                mesh_url: "http://100.64.0.1:7700".to_owned(),
            },
            netbird: NetbirdConfig {
                management_url: "https://netbird.example.com".to_owned(),
            },
            providers: vec![],
        })
        .expect("validate config")
    }

    fn save_valid_session(dir: &Path) {
        save_operator_session(
            dir,
            &StoredOperatorSession::new(
                SECRET_HANDLE,
                "Alice Smith",
                "2099-01-01T13:00:00.000Z",
            ),
        )
        .expect("save session");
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

    struct TokenTransport {
        responses: Mutex<Vec<HttpResponse>>,
        urls: Mutex<Vec<String>>,
        auths: Mutex<Vec<String>>,
        bodies: Mutex<Vec<String>>,
        methods: Mutex<Vec<String>>,
        transport_error: Option<HttpTransportError>,
    }

    impl TokenTransport {
        fn with_responses(responses: Vec<HttpResponse>) -> Self {
            Self {
                responses: Mutex::new(responses),
                urls: Mutex::new(Vec::new()),
                auths: Mutex::new(Vec::new()),
                bodies: Mutex::new(Vec::new()),
                methods: Mutex::new(Vec::new()),
                transport_error: None,
            }
        }

        fn failing(error: HttpTransportError) -> Self {
            Self {
                responses: Mutex::new(Vec::new()),
                urls: Mutex::new(Vec::new()),
                auths: Mutex::new(Vec::new()),
                bodies: Mutex::new(Vec::new()),
                methods: Mutex::new(Vec::new()),
                transport_error: Some(error),
            }
        }
    }

    impl HttpTransport for TokenTransport {
        fn post_json(
            &self,
            url: &str,
            bearer_token: &str,
            body: &str,
        ) -> Result<HttpResponse, HttpTransportError> {
            if let Some(err) = &self.transport_error {
                return Err(err.clone());
            }
            self.methods.lock().expect("methods").push("POST".to_owned());
            self.urls.lock().expect("urls").push(url.to_owned());
            self.auths.lock().expect("auths").push(bearer_token.to_owned());
            self.bodies.lock().expect("bodies").push(body.to_owned());
            Ok(self.responses.lock().expect("responses").remove(0))
        }

        fn post_json_public(
            &self,
            _url: &str,
            _body: &str,
        ) -> Result<HttpResponse, HttpTransportError> {
            unreachable!("token tests should not use unauthenticated public POST")
        }

        fn get_json_public(&self, _url: &str) -> Result<HttpResponse, HttpTransportError> {
            unreachable!("token tests should not use public GET")
        }

        fn delete_bearer(
            &self,
            url: &str,
            bearer_token: &str,
        ) -> Result<HttpResponse, HttpTransportError> {
            if let Some(err) = &self.transport_error {
                return Err(err.clone());
            }
            self.methods
                .lock()
                .expect("methods")
                .push("DELETE".to_owned());
            self.urls.lock().expect("urls").push(url.to_owned());
            self.auths.lock().expect("auths").push(bearer_token.to_owned());
            self.bodies.lock().expect("bodies").push(String::new());
            Ok(self.responses.lock().expect("responses").remove(0))
        }
    }

    fn token_client(transport: TokenTransport) -> HttpAgentController {
        HttpAgentController::with_transport(
            &HttpControllerConfig {
                public_url: "https://controller.example.com".to_owned(),
                mesh_url: "http://100.64.0.1:7700".to_owned(),
            },
            Arc::new(transport),
        )
    }

    #[test]
    fn missing_operator_session_fails_before_http() {
        let dir = tempfile::tempdir().expect("temp dir");
        let config_loader = FixedConfigLoader {
            config: test_validated_config(dir.path().to_path_buf()),
        };
        let client = token_client(TokenTransport::with_responses(vec![]));

        let err = run_create_agent_token(
            "worker-1",
            &config_loader,
            &client,
            &ScriptClock {
                now: "2025-01-01T00:00:00.000Z".to_owned(),
            },
        )
        .expect_err("missing session");

        assert_eq!(err, AgentAuthError::OperatorSessionRequired);
    }

    #[test]
    fn expired_local_session_fails_before_http() {
        let dir = tempfile::tempdir().expect("temp dir");
        save_operator_session(
            dir.path(),
            &StoredOperatorSession::new(
                SECRET_HANDLE,
                "Alice Smith",
                "2020-01-01T00:00:00.000Z",
            ),
        )
        .expect("save session");

        let config_loader = FixedConfigLoader {
            config: test_validated_config(dir.path().to_path_buf()),
        };
        let client = token_client(TokenTransport::with_responses(vec![]));

        let err = run_create_agent_token(
            "worker-1",
            &config_loader,
            &client,
            &ScriptClock {
                now: "2025-01-01T00:00:00.000Z".to_owned(),
            },
        )
        .expect_err("expired session");

        assert_eq!(err, AgentAuthError::OperatorSessionExpired);
    }

    #[test]
    fn create_success_uses_public_url_and_prints_exact_token() {
        let dir = tempfile::tempdir().expect("temp dir");
        save_valid_session(dir.path());
        let config_loader = FixedConfigLoader {
            config: test_validated_config(dir.path().to_path_buf()),
        };

        let transport = Arc::new(TokenTransport::with_responses(vec![HttpResponse {
            status: 201,
            body: format!("{SECRET_AGENT_TOKEN}\n"),
        }]));
        let client = HttpAgentController::with_transport(
            &HttpControllerConfig {
                public_url: "https://controller.example.com".to_owned(),
                mesh_url: "http://100.64.0.1:7700".to_owned(),
            },
            transport.clone(),
        );

        let created = run_create_agent_token(
            "worker-1",
            &config_loader,
            &client,
            &ScriptClock {
                now: "2025-01-01T00:00:00.000Z".to_owned(),
            },
        )
        .expect("create");

        assert_eq!(created.expose_plaintext(), SECRET_AGENT_TOKEN);

        let presenter = RecordingPresenter::new();
        presenter.print_created_token(created.expose_plaintext());
        assert_eq!(presenter.printed.lock().expect("printed")[0], SECRET_AGENT_TOKEN);

        assert_eq!(
            transport.urls.lock().expect("urls")[0],
            "https://controller.example.com/agent-tokens"
        );
        assert_ne!(
            transport.urls.lock().expect("urls")[0],
            "http://100.64.0.1:7700/agent-tokens"
        );
        assert_eq!(
            transport.auths.lock().expect("auths")[0],
            format!("Bearer {SECRET_HANDLE}")
        );
        assert_eq!(
            transport.bodies.lock().expect("bodies")[0],
            r#"{"agent_name":"worker-1"}"#
        );
    }

    #[test]
    fn create_invalid_agent_name_maps_to_typed_error() {
        let dir = tempfile::tempdir().expect("temp dir");
        save_valid_session(dir.path());
        let config_loader = FixedConfigLoader {
            config: test_validated_config(dir.path().to_path_buf()),
        };
        let client = token_client(TokenTransport::with_responses(vec![HttpResponse {
            status: 400,
            body: error_body("invalid_agent_name", "agent_name must be a slug"),
        }]));

        let err = run_create_agent_token(
            "Bad_Name",
            &config_loader,
            &client,
            &ScriptClock {
                now: "2025-01-01T00:00:00.000Z".to_owned(),
            },
        )
        .expect_err("invalid name");

        assert_eq!(
            err,
            AgentAuthError::InvalidAgentName {
                message: "agent_name must be a slug".to_owned(),
            }
        );
    }

    #[test]
    fn create_cross_owner_conflict_maps_to_guidance() {
        let dir = tempfile::tempdir().expect("temp dir");
        save_valid_session(dir.path());
        let config_loader = FixedConfigLoader {
            config: test_validated_config(dir.path().to_path_buf()),
        };
        let client = token_client(TokenTransport::with_responses(vec![HttpResponse {
            status: 409,
            body: error_body("agent_name_conflict", "conflict"),
        }]));

        let err = run_create_agent_token(
            "worker-1",
            &config_loader,
            &client,
            &ScriptClock {
                now: "2025-01-01T00:00:00.000Z".to_owned(),
            },
        )
        .expect_err("conflict");

        assert_eq!(err, AgentAuthError::AgentNameConflict);
        assert!(err.to_string().contains("globally unique"));
    }

    #[test]
    fn create_active_token_exists_maps_to_guidance() {
        let dir = tempfile::tempdir().expect("temp dir");
        save_valid_session(dir.path());
        let config_loader = FixedConfigLoader {
            config: test_validated_config(dir.path().to_path_buf()),
        };
        let client = token_client(TokenTransport::with_responses(vec![HttpResponse {
            status: 409,
            body: error_body("active_token_exists", "exists"),
        }]));

        let err = run_create_agent_token(
            "worker-1",
            &config_loader,
            &client,
            &ScriptClock {
                now: "2025-01-01T00:00:00.000Z".to_owned(),
            },
        )
        .expect_err("exists");

        assert_eq!(err, AgentAuthError::ActiveTokenExists);
        assert!(err.to_string().contains("revoke"));
    }

    #[test]
    fn revoke_success_uses_public_delete() {
        let dir = tempfile::tempdir().expect("temp dir");
        save_valid_session(dir.path());
        let config_loader = FixedConfigLoader {
            config: test_validated_config(dir.path().to_path_buf()),
        };
        let transport = Arc::new(TokenTransport::with_responses(vec![HttpResponse {
            status: 204,
            body: String::new(),
        }]));
        let client = HttpAgentController::with_transport(
            &HttpControllerConfig {
                public_url: "https://controller.example.com".to_owned(),
                mesh_url: "http://100.64.0.1:7700".to_owned(),
            },
            transport.clone(),
        );

        run_revoke_agent_token(
            "worker-1",
            &config_loader,
            &client,
            &ScriptClock {
                now: "2025-01-01T00:00:00.000Z".to_owned(),
            },
        )
        .expect("revoke");

        assert_eq!(transport.methods.lock().expect("methods")[0], "DELETE");
        assert_eq!(
            transport.urls.lock().expect("urls")[0],
            "https://controller.example.com/agent-tokens/worker-1"
        );
        assert_ne!(
            transport.urls.lock().expect("urls")[0],
            "http://100.64.0.1:7700/agent-tokens/worker-1"
        );
        assert_eq!(
            transport.auths.lock().expect("auths")[0],
            format!("Bearer {SECRET_HANDLE}")
        );
    }

    #[test]
    fn revoke_forbidden_maps_to_agent_name_not_owned() {
        let dir = tempfile::tempdir().expect("temp dir");
        save_valid_session(dir.path());
        let config_loader = FixedConfigLoader {
            config: test_validated_config(dir.path().to_path_buf()),
        };
        let client = token_client(TokenTransport::with_responses(vec![HttpResponse {
            status: 403,
            body: error_body("agent_name_not_owned", "forbidden"),
        }]));

        let err = run_revoke_agent_token(
            "worker-1",
            &config_loader,
            &client,
            &ScriptClock {
                now: "2025-01-01T00:00:00.000Z".to_owned(),
            },
        )
        .expect_err("forbidden");

        assert_eq!(err, AgentAuthError::AgentNameNotOwned);
    }

    #[test]
    fn revoke_not_found_maps_to_guidance() {
        let dir = tempfile::tempdir().expect("temp dir");
        save_valid_session(dir.path());
        let config_loader = FixedConfigLoader {
            config: test_validated_config(dir.path().to_path_buf()),
        };
        let client = token_client(TokenTransport::with_responses(vec![HttpResponse {
            status: 404,
            body: error_body("active_token_not_found", "missing"),
        }]));

        let err = run_revoke_agent_token(
            "worker-1",
            &config_loader,
            &client,
            &ScriptClock {
                now: "2025-01-01T00:00:00.000Z".to_owned(),
            },
        )
        .expect_err("not found");

        assert_eq!(err, AgentAuthError::ActiveTokenNotFound);
        assert!(err.to_string().contains("no active agent token"));
    }

    #[test]
    fn invalid_remote_session_401_maps_to_rerun_auth_guidance() {
        let dir = tempfile::tempdir().expect("temp dir");
        save_valid_session(dir.path());
        let config_loader = FixedConfigLoader {
            config: test_validated_config(dir.path().to_path_buf()),
        };
        let client = token_client(TokenTransport::with_responses(vec![HttpResponse {
            status: 401,
            body: error_body("invalid_operator_session", "expired"),
        }]));

        let err = run_create_agent_token(
            "worker-1",
            &config_loader,
            &client,
            &ScriptClock {
                now: "2025-01-01T00:00:00.000Z".to_owned(),
            },
        )
        .expect_err("401");

        assert_eq!(err, AgentAuthError::InvalidOperatorSession);
        assert!(err.to_string().contains("agent auth <username>"));
    }

    #[test]
    fn malformed_create_response_is_typed_error() {
        let dir = tempfile::tempdir().expect("temp dir");
        save_valid_session(dir.path());
        let config_loader = FixedConfigLoader {
            config: test_validated_config(dir.path().to_path_buf()),
        };
        let client = token_client(TokenTransport::with_responses(vec![HttpResponse {
            status: 201,
            body: "not-a-token".to_owned(),
        }]));

        let err = run_create_agent_token(
            "worker-1",
            &config_loader,
            &client,
            &ScriptClock {
                now: "2025-01-01T00:00:00.000Z".to_owned(),
            },
        )
        .expect_err("malformed");

        assert_eq!(
            err,
            AgentAuthError::TokenCreateMalformedResponse { status: 201 }
        );
    }

    #[test]
    fn create_transport_failure_is_typed_error() {
        let dir = tempfile::tempdir().expect("temp dir");
        save_valid_session(dir.path());
        let config_loader = FixedConfigLoader {
            config: test_validated_config(dir.path().to_path_buf()),
        };
        let client = token_client(TokenTransport::failing(HttpTransportError::RequestFailed));

        let err = run_create_agent_token(
            "worker-1",
            &config_loader,
            &client,
            &ScriptClock {
                now: "2025-01-01T00:00:00.000Z".to_owned(),
            },
        )
        .expect_err("transport");

        assert_eq!(err, AgentAuthError::TokenCreateTransportFailed);
    }

    #[test]
    fn token_and_session_redaction_in_diagnostics() {
        let session = StoredOperatorSession::new(
            SECRET_HANDLE,
            "Alice Smith",
            "2099-01-01T13:00:00.000Z",
        );
        let created = CreatedAgentToken::for_test(SECRET_AGENT_TOKEN);
        let err = AgentAuthError::InvalidOperatorSession;

        let session_debug = format!("{session:?}");
        let created_debug = format!("{created:?}");
        let err_debug = format!("{err:?}");
        let err_display = err.to_string();

        assert!(session_debug.contains("<redacted>"));
        assert!(!session_debug.contains(SECRET_HANDLE));
        assert!(created_debug.contains("<redacted>"));
        assert!(!created_debug.contains(SECRET_AGENT_TOKEN));
        assert!(!err_debug.contains(SECRET_HANDLE));
        assert!(!err_display.contains(SECRET_HANDLE));
        assert!(!err_display.contains(SECRET_AGENT_TOKEN));
    }
}
