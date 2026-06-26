//! Per-provider health probes after reverse proxy activation.

use std::collections::HashMap;
use std::fmt;
use std::time::Duration;

use common::ProviderHealth;

use crate::proxy::{ProxyActivationStatus, ProxyStartupState, ProviderActivationResult};

/// Default HTTP health probe timeout in milliseconds.
pub const DEFAULT_HEALTH_TIMEOUT_MS: u64 = 5_000;

/// Successful startup state after config, proxies, and health checks.
#[derive(Debug)]
pub struct HealthCheckedStartupState {
    pub proxy: ProxyStartupState,
    pub health_results: Vec<ProviderHealthResult>,
}

/// Health snapshot for one provider, including fields needed for registration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderHealthResult {
    pub provider_name: String,
    pub mesh_port: u16,
    pub litellm_adapter: String,
    pub models: Vec<String>,
    pub activation_status: ProxyActivationStatus,
    pub health: ProviderHealth,
}

/// Errors during the provider health check phase.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderHealthError {
    ProviderConfigMissing { provider_name: String },
}

impl fmt::Display for ProviderHealthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ProviderConfigMissing { provider_name } => {
                write!(
                    f,
                    "provider {provider_name} missing from agent configuration"
                )
            }
        }
    }
}

impl std::error::Error for ProviderHealthError {}

/// Outcome of a single HTTP health probe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HealthHttpResult {
    Success { status_code: u16 },
    HttpError { status_code: u16 },
    Timeout,
    NetworkError { message: String },
}

/// Injectable HTTP client for health probes.
pub trait HealthHttpClient: Send + Sync {
    fn get(&self, url: &str, timeout_ms: u64) -> HealthHttpResult;
}

/// Production health probe client using blocking reqwest.
#[derive(Debug, Default, Clone, Copy)]
pub struct ReqwestHealthClient;

impl HealthHttpClient for ReqwestHealthClient {
    fn get(&self, url: &str, timeout_ms: u64) -> HealthHttpResult {
        let client = match reqwest::blocking::Client::builder()
            .timeout(Duration::from_millis(timeout_ms))
            .build()
        {
            Ok(client) => client,
            Err(err) => {
                return HealthHttpResult::NetworkError {
                    message: safe_network_message(&err.to_string()),
                };
            }
        };

        let response = match client.get(url).send() {
            Ok(response) => response,
            Err(err) => {
                if err.is_timeout() {
                    return HealthHttpResult::Timeout;
                }
                return HealthHttpResult::NetworkError {
                    message: safe_network_message(&err.to_string()),
                };
            }
        };

        let status_code = response.status().as_u16();
        if (200..300).contains(&status_code) {
            HealthHttpResult::Success { status_code }
        } else {
            HealthHttpResult::HttpError { status_code }
        }
    }
}

/// Run health checks for all proxy activations using the production HTTP client.
pub fn check_provider_health(
    proxy_state: ProxyStartupState,
) -> Result<HealthCheckedStartupState, ProviderHealthError> {
    check_provider_health_with_client(proxy_state, &ReqwestHealthClient)
}

/// Refresh health for all proxy activations without consuming proxy state.
pub fn refresh_provider_health(
    proxy_state: &ProxyStartupState,
    client: &dyn HealthHttpClient,
) -> Result<Vec<ProviderHealthResult>, ProviderHealthError> {
    let health_urls = health_url_map(proxy_state);
    let mut health_results = Vec::with_capacity(proxy_state.activations.len());

    for activation in &proxy_state.activations {
        let health_url = health_urls
            .get(activation.provider_name.as_str())
            .ok_or_else(|| ProviderHealthError::ProviderConfigMissing {
                provider_name: activation.provider_name.clone(),
            })?;

        let health = probe_provider_health(activation, health_url.as_deref(), client);
        health_results.push(ProviderHealthResult {
            provider_name: activation.provider_name.clone(),
            mesh_port: activation.mesh_port,
            litellm_adapter: activation.litellm_adapter.clone(),
            models: activation.models.clone(),
            activation_status: activation.activation_status.clone(),
            health,
        });
    }

    Ok(health_results)
}

/// Run health checks with an injectable HTTP client (tests).
pub fn check_provider_health_with_client(
    proxy_state: ProxyStartupState,
    client: &dyn HealthHttpClient,
) -> Result<HealthCheckedStartupState, ProviderHealthError> {
    let health_results = refresh_provider_health(&proxy_state, client)?;

    Ok(HealthCheckedStartupState {
        proxy: proxy_state,
        health_results,
    })
}

fn health_url_map(proxy_state: &ProxyStartupState) -> HashMap<String, Option<String>> {
    proxy_state
        .planned
        .config
        .inner()
        .providers
        .iter()
        .map(|p| (p.name.clone(), p.health_url.clone()))
        .collect()
}

fn probe_provider_health(
    activation: &ProviderActivationResult,
    health_url: Option<&str>,
    client: &dyn HealthHttpClient,
) -> ProviderHealth {
    if activation.activation_status == ProxyActivationStatus::Failed {
        return ProviderHealth {
            healthy: false,
            status_message: activation.activation_error.clone(),
        };
    }

    match health_url {
        None => ProviderHealth {
            healthy: true,
            status_message: None,
        },
        Some(url) => health_from_http(client.get(url, DEFAULT_HEALTH_TIMEOUT_MS)),
    }
}

fn health_from_http(result: HealthHttpResult) -> ProviderHealth {
    match result {
        HealthHttpResult::Success { .. } => ProviderHealth {
            healthy: true,
            status_message: None,
        },
        HealthHttpResult::HttpError { status_code } => ProviderHealth {
            healthy: false,
            status_message: Some(format!("health check returned HTTP {status_code}")),
        },
        HealthHttpResult::Timeout => ProviderHealth {
            healthy: false,
            status_message: Some("health check timed out".to_owned()),
        },
        HealthHttpResult::NetworkError { message } => ProviderHealth {
            healthy: false,
            status_message: Some(message),
        },
    }
}

fn safe_network_message(raw: &str) -> String {
    if raw.len() > 200 {
        format!("{}…", &raw[..200])
    } else {
        raw.to_owned()
    }
}

#[cfg(any(test, debug_assertions))]
pub mod test_support {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use super::{HealthHttpClient, HealthHttpResult};

    #[derive(Debug, Clone)]
    pub enum FakeResponse {
        Status(u16),
        Timeout,
        NetworkError(String),
    }

    #[derive(Debug, Default)]
    pub struct FakeHealthClient {
        responses: Mutex<HashMap<String, FakeResponse>>,
        calls: Mutex<Vec<(String, u64)>>,
        default_sleep: Mutex<Option<Duration>>,
    }

    impl FakeHealthClient {
        pub fn new() -> Self {
            Self::default()
        }

        pub fn set_response(&self, url: &str, response: FakeResponse) {
            self.responses
                .lock()
                .expect("lock")
                .insert(url.to_owned(), response);
        }

        pub fn set_sleep(&self, duration: Duration) {
            *self.default_sleep.lock().expect("lock") = Some(duration);
        }

        pub fn call_count(&self) -> usize {
            self.calls.lock().expect("lock").len()
        }

        pub fn calls(&self) -> Vec<(String, u64)> {
            self.calls.lock().expect("lock").clone()
        }
    }

    impl HealthHttpClient for FakeHealthClient {
        fn get(&self, url: &str, timeout_ms: u64) -> HealthHttpResult {
            self.calls
                .lock()
                .expect("lock")
                .push((url.to_owned(), timeout_ms));

            if let Some(sleep) = *self.default_sleep.lock().expect("lock") {
                std::thread::sleep(sleep);
            }

            match self.responses.lock().expect("lock").get(url) {
                Some(FakeResponse::Status(code)) => {
                    if (200..300).contains(code) {
                        HealthHttpResult::Success {
                            status_code: *code,
                        }
                    } else {
                        HealthHttpResult::HttpError {
                            status_code: *code,
                        }
                    }
                }
                Some(FakeResponse::Timeout) => HealthHttpResult::Timeout,
                Some(FakeResponse::NetworkError(message)) => HealthHttpResult::NetworkError {
                    message: message.clone(),
                },
                None => HealthHttpResult::NetworkError {
                    message: "no fake response configured".to_owned(),
                },
            }
        }
    }

    pub type SharedFakeHealthClient = Arc<FakeHealthClient>;
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::Duration;

    use common::{ProviderPlanAssignment, ProviderPlanResponse};

    use crate::config::{
        validate_config, AgentConfig, ControllerConfig, NetbirdConfig, ProviderConfig,
    };
    use crate::netbird::test_support::{netbird_session_for_test, FakeProxyState, FakeSessionHandle};
    use crate::proxy::{
        start_proxies, PlannedStartupState, ProxyActivationStatus, ProxyStartupState,
        ProviderActivationResult,
    };
    use crate::token::agent_token_for_test;

    use super::test_support::{FakeHealthClient, FakeResponse};
    use super::*;

    const MESH_IP: &str = "100.64.0.42";
    const VALID_TOKEN: &str =
        "llmr_agent_deadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef";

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

    #[test]
    fn health_url_2xx_success() {
        let url = "http://10.0.0.1:11434/api/tags";
        let fake = Arc::new(FakeHealthClient::new());
        fake.set_response(url, FakeResponse::Status(200));

        let state = proxy_state(
            vec![provider("ollama", "http://10.0.0.1:11434", Some(url), &["llama3"])],
            vec![ProviderPlanAssignment {
                provider_name: "ollama".into(),
                mesh_port: 18080,
            }],
            Arc::new(FakeProxyState::default()),
        );

        let checked =
            check_provider_health_with_client(state, fake.as_ref()).expect("health check");

        assert_eq!(checked.health_results.len(), 1);
        assert!(checked.health_results[0].health.healthy);
        assert!(checked.health_results[0].health.status_message.is_none());
        assert_eq!(fake.call_count(), 1);
    }

    #[test]
    fn health_url_500_failure() {
        let url = "http://10.0.0.1:11434/api/tags";
        let fake = Arc::new(FakeHealthClient::new());
        fake.set_response(url, FakeResponse::Status(500));

        let state = proxy_state(
            vec![provider("ollama", "http://10.0.0.1:11434", Some(url), &["llama3"])],
            vec![ProviderPlanAssignment {
                provider_name: "ollama".into(),
                mesh_port: 18080,
            }],
            Arc::new(FakeProxyState::default()),
        );

        let checked =
            check_provider_health_with_client(state, fake.as_ref()).expect("health check");

        assert!(!checked.health_results[0].health.healthy);
        assert_eq!(
            checked.health_results[0].health.status_message.as_deref(),
            Some("health check returned HTTP 500")
        );
    }

    #[test]
    fn health_url_timeout() {
        let url = "http://10.0.0.1:11434/api/tags";
        let fake = Arc::new(FakeHealthClient::new());
        fake.set_response(url, FakeResponse::Timeout);

        let state = proxy_state(
            vec![provider("ollama", "http://10.0.0.1:11434", Some(url), &["llama3"])],
            vec![ProviderPlanAssignment {
                provider_name: "ollama".into(),
                mesh_port: 18080,
            }],
            Arc::new(FakeProxyState::default()),
        );

        let checked =
            check_provider_health_with_client(state, fake.as_ref()).expect("health check");

        assert!(!checked.health_results[0].health.healthy);
        assert_eq!(
            checked.health_results[0].health.status_message.as_deref(),
            Some("health check timed out")
        );
    }

    #[test]
    fn health_url_network_error() {
        let url = "http://10.0.0.1:11434/api/tags";
        let fake = Arc::new(FakeHealthClient::new());
        fake.set_response(
            url,
            FakeResponse::NetworkError("connection refused".to_owned()),
        );

        let state = proxy_state(
            vec![provider("ollama", "http://10.0.0.1:11434", Some(url), &["llama3"])],
            vec![ProviderPlanAssignment {
                provider_name: "ollama".into(),
                mesh_port: 18080,
            }],
            Arc::new(FakeProxyState::default()),
        );

        let checked =
            check_provider_health_with_client(state, fake.as_ref()).expect("health check");

        assert!(!checked.health_results[0].health.healthy);
        assert_eq!(
            checked.health_results[0].health.status_message.as_deref(),
            Some("connection refused")
        );
    }

    #[test]
    fn no_health_url_proxy_success_is_healthy() {
        let fake = Arc::new(FakeHealthClient::new());
        let state = proxy_state(
            vec![provider("ollama", "http://10.0.0.1:11434", None, &["llama3"])],
            vec![ProviderPlanAssignment {
                provider_name: "ollama".into(),
                mesh_port: 18080,
            }],
            Arc::new(FakeProxyState::default()),
        );

        let checked =
            check_provider_health_with_client(state, fake.as_ref()).expect("health check");

        assert!(checked.health_results[0].health.healthy);
        assert_eq!(fake.call_count(), 0);
    }

    #[test]
    fn no_health_url_proxy_failure_is_unhealthy() {
        let fake = Arc::new(FakeHealthClient::new());
        let state = proxy_state_from_activations(
            vec![provider("ollama", "http://10.0.0.1:11434", None, &["llama3"])],
            vec![activation(
                "ollama",
                ProxyActivationStatus::Failed,
                Some("bind failed on port 18080"),
            )],
        );

        let checked =
            check_provider_health_with_client(state, fake.as_ref()).expect("health check");

        assert!(!checked.health_results[0].health.healthy);
        assert_eq!(
            checked.health_results[0].health.status_message.as_deref(),
            Some("bind failed on port 18080")
        );
        assert_eq!(fake.call_count(), 0);
    }

    #[test]
    fn proxy_activation_failure_skips_http_probe() {
        let url = "http://10.0.0.1:11434/api/tags";
        let fake = Arc::new(FakeHealthClient::new());
        fake.set_response(url, FakeResponse::Status(200));

        let state = proxy_state_from_activations(
            vec![provider("ollama", "http://10.0.0.1:11434", Some(url), &["llama3"])],
            vec![activation(
                "ollama",
                ProxyActivationStatus::Failed,
                Some("reverse proxy bind failed"),
            )],
        );

        let checked =
            check_provider_health_with_client(state, fake.as_ref()).expect("health check");

        assert!(!checked.health_results[0].health.healthy);
        assert_eq!(
            checked.health_results[0].health.status_message.as_deref(),
            Some("reverse proxy bind failed")
        );
        assert_eq!(fake.call_count(), 0);
    }

    #[test]
    fn preserves_provider_order_from_activations() {
        let fake = Arc::new(FakeHealthClient::new());
        let state = proxy_state(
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

        let checked =
            check_provider_health_with_client(state, fake.as_ref()).expect("health check");

        assert_eq!(checked.health_results[0].provider_name, "first");
        assert_eq!(checked.health_results[1].provider_name, "second");
    }

    #[test]
    fn health_result_includes_registration_fields() {
        let fake = Arc::new(FakeHealthClient::new());
        let state = proxy_state(
            vec![provider("ollama", "http://10.0.0.1:11434", None, &["llama3", "mistral"])],
            vec![ProviderPlanAssignment {
                provider_name: "ollama".into(),
                mesh_port: 18080,
            }],
            Arc::new(FakeProxyState::default()),
        );

        let checked =
            check_provider_health_with_client(state, fake.as_ref()).expect("health check");

        let result = &checked.health_results[0];
        assert_eq!(result.provider_name, "ollama");
        assert_eq!(result.mesh_port, 18080);
        assert_eq!(result.litellm_adapter, "openai");
        assert_eq!(result.models, vec!["llama3", "mistral"]);
        assert_eq!(result.activation_status, ProxyActivationStatus::Succeeded);
    }

    #[test]
    fn fake_client_records_timeout_ms() {
        let url = "http://10.0.0.1/health";
        let fake = Arc::new(FakeHealthClient::new());
        fake.set_response(url, FakeResponse::Status(200));

        let state = proxy_state(
            vec![provider("ollama", "http://10.0.0.1:1", Some(url), &["m"])],
            vec![ProviderPlanAssignment {
                provider_name: "ollama".into(),
                mesh_port: 18080,
            }],
            Arc::new(FakeProxyState::default()),
        );

        check_provider_health_with_client(state, fake.as_ref()).expect("health check");

        assert_eq!(
            fake.calls(),
            vec![(url.to_owned(), DEFAULT_HEALTH_TIMEOUT_MS)]
        );
    }

    #[test]
    fn fake_client_sleep_simulates_timeout_path() {
        let fake = FakeHealthClient::new();
        fake.set_sleep(Duration::from_millis(10));
        fake.set_response("http://example/health", FakeResponse::Timeout);

        let result = fake.get("http://example/health", 5_000);
        assert_eq!(result, HealthHttpResult::Timeout);
    }
}
