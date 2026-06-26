//! Reverse proxy startup from a controller provider plan.

use std::collections::HashMap;
use std::fmt;

use common::{ProviderPlanAssignment, ProviderPlanResponse};
use url::Url;

use crate::config::{ProviderConfig, ValidatedAgentConfig};
use crate::netbird::{NetbirdRuntimeError, NetbirdSession};
use crate::token::AgentToken;

/// Successful startup state after config, token, mesh join, and provider plan.
#[derive(Debug)]
pub struct PlannedStartupState {
    pub config: ValidatedAgentConfig,
    pub token: AgentToken,
    pub netbird_session: NetbirdSession,
    pub provider_plan: ProviderPlanResponse,
}

/// Per-provider reverse proxy activation outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProxyActivationStatus {
    Succeeded,
    Failed,
}

/// Result of activating one provider's mesh reverse proxy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderActivationResult {
    pub provider_name: String,
    pub mesh_port: u16,
    pub litellm_adapter: String,
    pub models: Vec<String>,
    pub activation_status: ProxyActivationStatus,
    pub activation_error: Option<String>,
}

/// Successful proxy startup state; retains the NetBird session so proxies stay alive.
#[derive(Debug)]
pub struct ProxyStartupState {
    pub planned: PlannedStartupState,
    pub activations: Vec<ProviderActivationResult>,
}

/// Errors when every planned provider fails reverse proxy activation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProxyStartupError {
    AllProvidersFailed { message: String },
}

impl fmt::Display for ProxyStartupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AllProvidersFailed { message } => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for ProxyStartupError {}

/// Start mesh reverse proxies for all assigned providers in declared config order.
pub fn start_proxies(
    planned_state: PlannedStartupState,
) -> Result<ProxyStartupState, ProxyStartupError> {
    let assignments = assignment_map(&planned_state.provider_plan.assignments);
    let providers = &planned_state.config.inner().providers;

    let mut activations = Vec::new();
    let mut attempted = 0usize;
    let mut failures = 0usize;

    for provider in providers {
        let Some(assignment) = assignments.get(provider.name.as_str()) else {
            continue;
        };

        attempted += 1;
        let result = activate_provider(
            provider,
            assignment.mesh_port,
            &planned_state.netbird_session,
        );
        if result.activation_status == ProxyActivationStatus::Failed {
            failures += 1;
        }
        activations.push(result);
    }

    if attempted > 0 && failures == attempted {
        return Err(ProxyStartupError::AllProvidersFailed {
            message: format!(
                "reverse proxy activation failed for all {attempted} assigned provider(s)"
            ),
        });
    }

    Ok(ProxyStartupState {
        planned: planned_state,
        activations,
    })
}

fn assignment_map(assignments: &[ProviderPlanAssignment]) -> HashMap<&str, &ProviderPlanAssignment> {
    assignments
        .iter()
        .map(|a| (a.provider_name.as_str(), a))
        .collect()
}

fn activate_provider(
    provider: &ProviderConfig,
    mesh_port: u16,
    session: &NetbirdSession,
) -> ProviderActivationResult {
    let base_fields = || ProviderActivationResult {
        provider_name: provider.name.clone(),
        mesh_port,
        litellm_adapter: provider.litellm_adapter.clone(),
        models: provider.models.clone(),
        activation_status: ProxyActivationStatus::Failed,
        activation_error: None,
    };

    let target = match parse_proxy_target(&provider.base_url) {
        Ok(target) => target,
        Err(message) => {
            let mut result = base_fields();
            result.activation_error = Some(message);
            return result;
        }
    };

    match session.start_reverse_proxy(mesh_port, &target) {
        Ok(()) => ProviderActivationResult {
            provider_name: provider.name.clone(),
            mesh_port,
            litellm_adapter: provider.litellm_adapter.clone(),
            models: provider.models.clone(),
            activation_status: ProxyActivationStatus::Succeeded,
            activation_error: None,
        },
        Err(err) => {
            let mut result = base_fields();
            result.activation_error = Some(safe_runtime_message(&err));
            result
        }
    }
}

/// Parse `base_url` into a `host:port` target for NetBird reverse proxy binding.
///
/// Path prefixes are ignored (e.g. `http://10.0.0.1:8000/v1` → `10.0.0.1:8000`).
pub(crate) fn parse_proxy_target(base_url: &str) -> Result<String, String> {
    let url = Url::parse(base_url).map_err(|err| {
        let message = err.to_string();
        if message.contains("empty host") {
            "missing host in base_url".to_string()
        } else {
            format!("invalid base_url: {err}")
        }
    })?;

    match url.scheme() {
        "http" | "https" => {}
        scheme => return Err(format!("unsupported URL scheme: {scheme}")),
    }

    let host = url.host().ok_or_else(|| "missing host in base_url".to_string())?;

    let host_str = match host {
        url::Host::Domain(domain) => {
            if domain.is_empty() {
                return Err("missing host in base_url".to_string());
            }
            domain.to_owned()
        }
        url::Host::Ipv4(ip) => ip.to_string(),
        url::Host::Ipv6(ip) => ip.to_string(),
    };

    let default_port = if url.scheme() == "https" { 443 } else { 80 };
    let port = url.port().unwrap_or(default_port);

    let target = if host_str.contains(':') {
        format!("[{host_str}]:{port}")
    } else {
        format!("{host_str}:{port}")
    };

    Ok(target)
}

fn safe_runtime_message(err: &NetbirdRuntimeError) -> String {
    match err {
        NetbirdRuntimeError::StateRejected => "persisted netbird state was rejected".to_owned(),
        NetbirdRuntimeError::Runtime(message) => message.clone(),
        NetbirdRuntimeError::InvalidMeshIp(ip) => format!("invalid mesh IP: {ip}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::IpAddr;
    use std::path::PathBuf;
    use std::sync::Arc;

    use common::{ProviderPlanAssignment, ProviderPlanResponse};

    use crate::config::{
        validate_config, AgentConfig, ControllerConfig, NetbirdConfig, ProviderConfig,
    };
    use crate::netbird::test_support::{netbird_session_for_test, FakeProxyState, FakeSessionHandle};
    use crate::token::agent_token_for_test;

    const MESH_IP: &str = "100.64.0.42";
    const VALID_TOKEN: &str =
        "llmr_agent_deadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef";

    fn mesh_ip() -> IpAddr {
        MESH_IP.parse().expect("ip")
    }

    fn provider(
        name: &str,
        base_url: &str,
        models: &[&str],
    ) -> ProviderConfig {
        ProviderConfig {
            name: name.to_owned(),
            base_url: base_url.to_owned(),
            litellm_adapter: "openai".to_owned(),
            models: models.iter().map(|m| (*m).to_owned()).collect(),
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

    fn planned_state(
        providers: Vec<ProviderConfig>,
        assignments: Vec<ProviderPlanAssignment>,
        proxy_state: Arc<FakeProxyState>,
    ) -> PlannedStartupState {
        PlannedStartupState {
            config: validated_config(providers),
            token: agent_token_for_test(VALID_TOKEN),
            netbird_session: netbird_session_for_test(
                mesh_ip(),
                Box::new(FakeSessionHandle::new(mesh_ip(), proxy_state)),
            ),
            provider_plan: ProviderPlanResponse {
                assignments,
                rejections: vec![],
                ..Default::default()
            },
        }
    }

    #[test]
    fn successful_proxy_start() {
        let proxy_state = Arc::new(FakeProxyState::default());
        let planned = planned_state(
            vec![provider("ollama", "http://10.10.0.29:11434", &["llama3"])],
            vec![ProviderPlanAssignment {
                provider_name: "ollama".into(),
                mesh_port: 18080,
            }],
            Arc::clone(&proxy_state),
        );

        let state = start_proxies(planned).expect("proxies start");

        assert_eq!(state.activations.len(), 1);
        assert_eq!(
            state.activations[0].activation_status,
            ProxyActivationStatus::Succeeded
        );
        assert!(state.activations[0].activation_error.is_none());
        assert_eq!(
            proxy_state.reverse_proxy_calls.lock().expect("lock").clone(),
            vec![(18080, "10.10.0.29:11434".to_owned())]
        );
    }

    #[test]
    fn bind_failure_per_provider() {
        let proxy_state = Arc::new(FakeProxyState::default());
        *proxy_state.fail_mesh_port.lock().expect("lock") = Some(18080);

        let planned = planned_state(
            vec![provider("ollama", "http://10.10.0.29:11434", &["llama3"])],
            vec![ProviderPlanAssignment {
                provider_name: "ollama".into(),
                mesh_port: 18080,
            }],
            Arc::clone(&proxy_state),
        );

        let err = start_proxies(planned).expect_err("all failed");
        assert!(matches!(
            err,
            ProxyStartupError::AllProvidersFailed { .. }
        ));
    }

    #[test]
    fn invalid_target_url() {
        let proxy_state = Arc::new(FakeProxyState::default());
        let planned = planned_state(
            vec![provider("ollama", "ftp://10.10.0.29:11434", &["llama3"])],
            vec![ProviderPlanAssignment {
                provider_name: "ollama".into(),
                mesh_port: 18080,
            }],
            Arc::clone(&proxy_state),
        );

        let err = start_proxies(planned).expect_err("all failed");
        assert!(matches!(
            err,
            ProxyStartupError::AllProvidersFailed { .. }
        ));
        assert!(proxy_state.reverse_proxy_calls.lock().expect("lock").is_empty());
    }

    #[test]
    fn multiple_providers_in_config_order() {
        let proxy_state = Arc::new(FakeProxyState::default());
        let planned = planned_state(
            vec![
                provider("first", "http://10.0.0.1:1", &["a"]),
                provider("second", "http://10.0.0.2:2/v1", &["b"]),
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
            Arc::clone(&proxy_state),
        );

        let state = start_proxies(planned).expect("proxies start");

        assert_eq!(state.activations.len(), 2);
        assert_eq!(state.activations[0].provider_name, "first");
        assert_eq!(state.activations[1].provider_name, "second");
        assert!(
            state
                .activations
                .iter()
                .all(|a| a.activation_status == ProxyActivationStatus::Succeeded)
        );
        assert_eq!(
            *proxy_state.reverse_proxy_calls.lock().expect("lock"),
            vec![
                (18080, "10.0.0.1:1".to_owned()),
                (18081, "10.0.0.2:2".to_owned()),
            ]
        );
    }

    #[test]
    fn partial_success_one_failure_among_successes() {
        let proxy_state = Arc::new(FakeProxyState::default());
        *proxy_state.fail_mesh_port.lock().expect("lock") = Some(18081);

        let planned = planned_state(
            vec![
                provider("first", "http://10.0.0.1:1", &["a"]),
                provider("second", "http://10.0.0.2:2", &["b"]),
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
            Arc::clone(&proxy_state),
        );

        let state = start_proxies(planned).expect("partial success");

        assert_eq!(state.activations.len(), 2);
        assert_eq!(
            state.activations[0].activation_status,
            ProxyActivationStatus::Succeeded
        );
        assert_eq!(
            state.activations[1].activation_status,
            ProxyActivationStatus::Failed
        );
        assert!(state.activations[1]
            .activation_error
            .as_ref()
            .is_some_and(|m| m.contains("18081")));
    }

    #[test]
    fn all_providers_fail_returns_error() {
        let proxy_state = Arc::new(FakeProxyState::default());
        *proxy_state.fail_all.lock().expect("lock") = true;

        let planned = planned_state(
            vec![
                provider("first", "http://10.0.0.1:1", &["a"]),
                provider("second", "http://10.0.0.2:2", &["b"]),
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
            Arc::clone(&proxy_state),
        );

        let err = start_proxies(planned).expect_err("all failed");
        let message = err.to_string();
        assert!(message.contains("all 2 assigned provider"));
    }

    #[test]
    fn default_port_for_http_without_explicit_port() {
        assert_eq!(
            parse_proxy_target("http://inference.local").expect("target"),
            "inference.local:80"
        );
    }

    #[test]
    fn path_prefix_ignored_for_target() {
        assert_eq!(
            parse_proxy_target("http://10.0.0.1:8000/v1").expect("target"),
            "10.0.0.1:8000"
        );
        assert_eq!(
            parse_proxy_target("https://10.0.0.2:9443/api/v1/chat").expect("target"),
            "10.0.0.2:9443"
        );
    }

    #[test]
    fn rejects_missing_host() {
        let err = parse_proxy_target("http://user:pass@/path").expect_err("missing host");
        assert!(err.contains("missing host"));
    }

    #[test]
    fn rejects_unsupported_scheme() {
        let err = parse_proxy_target("ftp://10.0.0.1:1").expect_err("scheme");
        assert!(err.contains("unsupported URL scheme"));
    }
}
