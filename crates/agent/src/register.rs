//! Register activated providers with the controller after health checks.

use std::fmt;

use common::{
    ActivatedProvider, ProviderActivationStatus, ProviderHealth, RegisterProvidersRequest,
};

use crate::controller::{AgentController, AgentControllerError};
use crate::health::{HealthCheckedStartupState, ProviderHealthResult};
use crate::proxy::{ProxyActivationStatus, ProxyStartupState};
use crate::token::AgentToken;

/// Successful startup state after provider registration with the controller.
#[derive(Debug)]
pub struct RegisteredStartupState {
    pub health: HealthCheckedStartupState,
}

/// Errors during provider registration (startup-fatal).
#[derive(Debug)]
pub enum RegistrationError {
    NoProvidersToRegister,
    RequestBuild(String),
    Controller(AgentControllerError),
}

impl fmt::Display for RegistrationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoProvidersToRegister => {
                write!(f, "no providers available to register with the controller")
            }
            Self::RequestBuild(message) => {
                write!(f, "failed to build provider registration request: {message}")
            }
            Self::Controller(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for RegistrationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::NoProvidersToRegister | Self::RequestBuild(_) => None,
            Self::Controller(err) => Some(err),
        }
    }
}

/// Register activated providers with the controller using health check results.
pub fn register_activated_providers(
    health_state: HealthCheckedStartupState,
    controller: &dyn AgentController,
    token: &AgentToken,
) -> Result<RegisteredStartupState, RegistrationError> {
    if health_state.health_results.is_empty() {
        return Err(RegistrationError::NoProvidersToRegister);
    }

    let request = build_register_request(&health_state)?;
    controller
        .register_providers(token.expose_plaintext(), &request)
        .map_err(RegistrationError::Controller)?;

    Ok(RegisteredStartupState {
        health: health_state,
    })
}

fn build_register_request(
    health_state: &HealthCheckedStartupState,
) -> Result<RegisterProvidersRequest, RegistrationError> {
    let inner = health_state.proxy.planned.config.inner();
    let mesh_ip = health_state.proxy.planned.netbird_session.mesh_ip.to_string();

    let providers = health_state
        .health_results
        .iter()
        .map(|result| build_activated_provider(result, &health_state.proxy))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|err| RegistrationError::RequestBuild(err.to_string()))?;

    RegisterProvidersRequest::try_new(inner.agent_name.clone(), mesh_ip, providers)
        .map_err(|err| RegistrationError::RequestBuild(err.to_string()))
}

fn build_activated_provider(
    result: &ProviderHealthResult,
    proxy: &ProxyStartupState,
) -> Result<ActivatedProvider, common::NamingError> {
    let (activation_status, health) = match result.activation_status {
        ProxyActivationStatus::Succeeded => (
            ProviderActivationStatus::Active,
            result.health.clone(),
        ),
        ProxyActivationStatus::Failed => (
            ProviderActivationStatus::ActivationFailed,
            activation_failed_health(result, proxy),
        ),
    };

    ActivatedProvider::try_new(
        result.provider_name.clone(),
        result.mesh_port,
        result.litellm_adapter.clone(),
        result.models.clone(),
        health,
        activation_status,
    )
}

fn activation_failed_health(
    result: &ProviderHealthResult,
    proxy: &ProxyStartupState,
) -> ProviderHealth {
    let status_message = proxy
        .activations
        .iter()
        .find(|activation| activation.provider_name == result.provider_name)
        .and_then(|activation| activation.activation_error.clone())
        .or(result.health.status_message.clone());

    ProviderHealth {
        healthy: false,
        status_message,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    use common::{ProviderPlanAssignment, ProviderPlanResponse};

    use crate::config::{
        validate_config, AgentConfig, ControllerConfig, NetbirdConfig, ProviderConfig,
    };
    use crate::controller::AgentControllerError;
    use crate::health::check_provider_health_with_client;
    use crate::health::test_support::{FakeHealthClient, FakeResponse};
    use crate::netbird::test_support::{netbird_session_for_test, FakeProxyState, FakeSessionHandle};
    use crate::proxy::{
        start_proxies, PlannedStartupState, ProxyActivationStatus, ProxyStartupError,
        ProxyStartupState, ProviderActivationResult,
    };
    use crate::token::agent_token_for_test;

    use super::*;

    fn provider_names_unique(providers: &[ActivatedProvider]) -> bool {
        let mut seen = HashSet::with_capacity(providers.len());
        providers
            .iter()
            .all(|provider| seen.insert(provider.provider_name.as_str()))
    }

    const MESH_IP: &str = "100.64.0.42";
    const VALID_TOKEN: &str =
        "llmr_agent_deadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef";

    #[derive(Debug)]
    struct RecordingRegisterController {
        calls: Mutex<Vec<(String, RegisterProvidersRequest)>>,
        result: Mutex<Result<(), AgentControllerError>>,
    }

    impl RecordingRegisterController {
        fn success() -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                result: Mutex::new(Ok(())),
            }
        }

        fn with_result(result: Result<(), AgentControllerError>) -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                result: Mutex::new(result),
            }
        }

        fn calls(&self) -> Vec<(String, RegisterProvidersRequest)> {
            self.calls.lock().expect("lock").clone()
        }

        fn call_count(&self) -> usize {
            self.calls.lock().expect("lock").len()
        }
    }

    impl AgentController for RecordingRegisterController {
        fn enroll(
            &self,
            _agent_name: &str,
            _token: &str,
        ) -> Result<common::EnrollResponse, AgentControllerError> {
            unimplemented!("not used in register tests")
        }

        fn request_provider_plan(
            &self,
            _token: &str,
            _request: &common::ProviderPlanRequest,
        ) -> Result<ProviderPlanResponse, AgentControllerError> {
            unimplemented!("not used in register tests")
        }

        fn register_providers(
            &self,
            token: &str,
            request: &RegisterProvidersRequest,
        ) -> Result<(), AgentControllerError> {
            self.calls
                .lock()
                .expect("lock")
                .push((token.to_owned(), request.clone()));
            self.result.lock().expect("lock").clone()
        }

        fn heartbeat(
            &self,
            _token: &str,
            _request: &common::HeartbeatRequest,
        ) -> Result<(), AgentControllerError> {
            unimplemented!("not used in register tests")
        }

        fn deregister(
            &self,
            _token: &str,
            _request: &common::DeregisterAgentRequest,
        ) -> Result<(), AgentControllerError> {
            unimplemented!("not used in register tests")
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

    fn health_checked(
        proxy: ProxyStartupState,
        client: &FakeHealthClient,
    ) -> HealthCheckedStartupState {
        check_provider_health_with_client(proxy, client).expect("health check")
    }

    fn register(
        health_state: HealthCheckedStartupState,
        controller: &RecordingRegisterController,
    ) -> RegisteredStartupState {
        let token = health_state.proxy.planned.token.clone();
        register_activated_providers(health_state, controller, &token).expect("register")
    }

    fn last_request(controller: &RecordingRegisterController) -> RegisterProvidersRequest {
        controller
            .calls()
            .last()
            .map(|(_, request)| request.clone())
            .expect("register request recorded")
    }

    fn last_provider(controller: &RecordingRegisterController) -> ActivatedProvider {
        last_request(controller).providers[0].clone()
    }

    #[test]
    fn register_healthy_provider_payload() {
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
        let health = health_checked(proxy, &fake);
        let controller = RecordingRegisterController::success();

        register(health, &controller);

        let provider = last_provider(&controller);
        assert_eq!(provider.provider_name, "ollama");
        assert_eq!(provider.activation_status, ProviderActivationStatus::Active);
        assert!(provider.health.healthy);
        assert!(provider.health.status_message.is_none());
    }

    #[test]
    fn register_unhealthy_but_active_provider() {
        let fake = FakeHealthClient::new();
        let url = "http://10.0.0.1:11434/api/tags";
        fake.set_response(url, FakeResponse::Status(500));

        let proxy = proxy_state(
            vec![provider("ollama", "http://10.0.0.1:11434", Some(url), &["llama3"])],
            vec![ProviderPlanAssignment {
                provider_name: "ollama".into(),
                mesh_port: 18080,
            }],
            Arc::new(FakeProxyState::default()),
        );
        let health = health_checked(proxy, &fake);
        let controller = RecordingRegisterController::success();

        register(health, &controller);

        let provider = last_provider(&controller);
        assert_eq!(provider.activation_status, ProviderActivationStatus::Active);
        assert!(!provider.health.healthy);
        assert_eq!(
            provider.health.status_message.as_deref(),
            Some("health check returned HTTP 500")
        );
    }

    #[test]
    fn register_activation_failure_payload() {
        let fake = FakeHealthClient::new();
        let proxy = proxy_state_from_activations(
            vec![provider("ollama", "http://10.0.0.1:11434", None, &["llama3"])],
            vec![activation(
                "ollama",
                ProxyActivationStatus::Failed,
                Some("reverse proxy bind failed"),
            )],
        );
        let health = health_checked(proxy, &fake);
        let controller = RecordingRegisterController::success();

        register(health, &controller);

        let provider = last_provider(&controller);
        assert_eq!(
            provider.activation_status,
            ProviderActivationStatus::ActivationFailed
        );
        assert!(!provider.health.healthy);
        assert_eq!(
            provider.health.status_message.as_deref(),
            Some("reverse proxy bind failed")
        );
    }

    #[test]
    fn register_multiple_providers_in_config_order() {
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
        let health = health_checked(proxy, &fake);
        let controller = RecordingRegisterController::success();

        register(health, &controller);

        let request = last_request(&controller);
        assert_eq!(request.providers.len(), 2);
        assert_eq!(request.providers[0].provider_name, "first");
        assert_eq!(request.providers[1].provider_name, "second");
    }

    #[test]
    fn register_no_duplicate_provider_entries() {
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
        let health = health_checked(proxy, &fake);
        let controller = RecordingRegisterController::success();

        register(health, &controller);

        assert!(provider_names_unique(&last_request(&controller).providers));
    }

    #[test]
    fn register_204_success_handling() {
        let fake = FakeHealthClient::new();
        let proxy = proxy_state(
            vec![provider("ollama", "http://10.0.0.1:11434", None, &["llama3"])],
            vec![ProviderPlanAssignment {
                provider_name: "ollama".into(),
                mesh_port: 18080,
            }],
            Arc::new(FakeProxyState::default()),
        );
        let health = health_checked(proxy, &fake);
        let controller = RecordingRegisterController::success();

        let registered = register(health, &controller);

        assert_eq!(controller.call_count(), 1);
        assert_eq!(registered.health.health_results.len(), 1);
        assert_eq!(
            controller.calls()[0].0,
            VALID_TOKEN
        );
        let request = last_request(&controller);
        assert_eq!(request.agent_name, "alice-workstation");
        assert_eq!(request.mesh_ip, MESH_IP);
    }

    #[test]
    fn register_controller_rejection_maps_to_registration_error() {
        let fake = FakeHealthClient::new();
        let make_health = || {
            let proxy = proxy_state(
                vec![provider("ollama", "http://10.0.0.1:11434", None, &["llama3"])],
                vec![ProviderPlanAssignment {
                    provider_name: "ollama".into(),
                    mesh_port: 18080,
                }],
                Arc::new(FakeProxyState::default()),
            );
            health_checked(proxy, &fake)
        };

        let health = make_health();
        let token = health.proxy.planned.token.clone();

        let controller_401 = RecordingRegisterController::with_result(Err(
            AgentControllerError::InvalidAgentToken { status: 401 },
        ));
        let err = register_activated_providers(health, &controller_401, &token).expect_err("401");
        assert!(matches!(err, RegistrationError::Controller(_)));
        assert!(err.to_string().contains("401"));

        let health = make_health();
        let controller_409 = RecordingRegisterController::with_result(Err(
            AgentControllerError::RegistrationPlanMismatch { status: 409 },
        ));
        let err = register_activated_providers(health, &controller_409, &token).expect_err("409");
        assert!(matches!(err, RegistrationError::Controller(_)));
        assert!(err.to_string().contains("409"));
    }

    #[test]
    fn all_proxy_failed_skips_registration() {
        let proxy_state = Arc::new(FakeProxyState::default());
        *proxy_state.fail_mesh_port.lock().expect("lock") = Some(18080);

        let planned = PlannedStartupState {
            config: validated_config(vec![provider(
                "ollama",
                "http://10.0.0.1:11434",
                None,
                &["llama3"],
            )]),
            token: agent_token_for_test(VALID_TOKEN),
            netbird_session: netbird_session_for_test(
                MESH_IP.parse().expect("ip"),
                Box::new(FakeSessionHandle::new(
                    MESH_IP.parse().expect("ip"),
                    Arc::clone(&proxy_state),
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

        let err = start_proxies(planned).expect_err("all proxies failed");
        assert!(matches!(
            err,
            ProxyStartupError::AllProvidersFailed { .. }
        ));

        let controller = RecordingRegisterController::success();
        assert_eq!(controller.call_count(), 0);
    }

    #[test]
    fn all_unhealthy_but_active_still_registers() {
        let fake = FakeHealthClient::new();
        let url_a = "http://10.0.0.1:1/health";
        let url_b = "http://10.0.0.2:2/health";
        fake.set_response(url_a, FakeResponse::Status(503));
        fake.set_response(url_b, FakeResponse::Timeout);

        let proxy = proxy_state(
            vec![
                provider("first", "http://10.0.0.1:1", Some(url_a), &["a"]),
                provider("second", "http://10.0.0.2:2", Some(url_b), &["b"]),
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
        let health = health_checked(proxy, &fake);
        let controller = RecordingRegisterController::success();

        register(health, &controller);

        let request = last_request(&controller);
        assert_eq!(request.providers.len(), 2);
        assert!(request
            .providers
            .iter()
            .all(|p| p.activation_status == ProviderActivationStatus::Active));
        assert!(request.providers.iter().all(|p| !p.health.healthy));
    }

    #[test]
    fn empty_health_results_returns_no_providers_error() {
        let health = HealthCheckedStartupState {
            proxy: proxy_state_from_activations(vec![], vec![]),
            health_results: vec![],
        };
        let controller = RecordingRegisterController::success();
        let token = health.proxy.planned.token.clone();

        let err =
            register_activated_providers(health, &controller, &token).expect_err("empty");

        assert!(matches!(
            err,
            RegistrationError::NoProvidersToRegister
        ));
        assert_eq!(controller.call_count(), 0);
    }
}
