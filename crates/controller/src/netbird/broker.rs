//! NetBird setup-key broker backed by the management API.

use std::fmt;
use std::sync::Arc;

use serde::Deserialize;
use serde_json::json;
use url::Url;

use crate::config::Config;

const SETUP_KEYS_PATH: &str = "/api/setup-keys";
const SETUP_KEY_EXPIRES_IN_SECS: u64 = 86_400;
const SETUP_KEY_NAME_PREFIX: &str = "llmr-enroll-";

/// Setup key returned exactly once at creation.
#[derive(Clone, PartialEq, Eq)]
pub struct CreatedSetupKey {
    pub setup_key: String,
}

impl fmt::Debug for CreatedSetupKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreatedSetupKey")
            .field("setup_key", &"<redacted>")
            .finish()
    }
}

/// Error from NetBird setup-key creation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetbirdBrokerError {
    InvalidManagementUrl,
    Http(HttpClientError),
    UnexpectedStatus { status: u16 },
    InvalidResponse,
    MissingKey,
}

impl fmt::Display for NetbirdBrokerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NetbirdBrokerError::InvalidManagementUrl => {
                write!(f, "invalid NetBird management URL")
            }
            NetbirdBrokerError::Http(err) => write!(f, "NetBird HTTP request failed: {err}"),
            NetbirdBrokerError::UnexpectedStatus { status } => {
                write!(f, "NetBird setup-key API returned unexpected status {status}")
            }
            NetbirdBrokerError::InvalidResponse => {
                write!(f, "NetBird setup-key API returned an invalid response")
            }
            NetbirdBrokerError::MissingKey => {
                write!(f, "NetBird setup-key API response did not include a key")
            }
        }
    }
}

impl std::error::Error for NetbirdBrokerError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            NetbirdBrokerError::Http(err) => Some(err),
            _ => None,
        }
    }
}

/// HTTP transport error (messages never include secrets or response bodies).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpClientError {
    RequestFailed,
    BodyReadFailed,
}

impl fmt::Display for HttpClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HttpClientError::RequestFailed => write!(f, "request failed"),
            HttpClientError::BodyReadFailed => write!(f, "failed to read response body"),
        }
    }
}

impl std::error::Error for HttpClientError {}

/// Minimal HTTP client boundary for test doubles.
pub trait HttpClient: Send + Sync {
    fn post_json(
        &self,
        url: &str,
        authorization: &str,
        body: &serde_json::Value,
    ) -> Result<HttpResponse, HttpClientError>;
}

/// HTTP response from [`HttpClient`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub body: String,
}

/// Production HTTP client using blocking reqwest.
#[derive(Debug, Default, Clone, Copy)]
pub struct ReqwestHttpClient;

impl HttpClient for ReqwestHttpClient {
    fn post_json(
        &self,
        url: &str,
        authorization: &str,
        body: &serde_json::Value,
    ) -> Result<HttpResponse, HttpClientError> {
        let response = reqwest::blocking::Client::new()
            .post(url)
            .header("Authorization", authorization)
            .header("Accept", "application/json")
            .header("Content-Type", "application/json")
            .json(body)
            .send()
            .map_err(|_| HttpClientError::RequestFailed)?;

        let status = response.status().as_u16();
        let body = response
            .text()
            .map_err(|_| HttpClientError::BodyReadFailed)?;

        Ok(HttpResponse { status, body })
    }
}

/// NetBird management API client for enrollment setup keys.
pub struct NetbirdBroker {
    setup_keys_url: String,
    management_token: String,
    http: Arc<dyn HttpClient>,
}

impl NetbirdBroker {
    /// Build a broker from controller configuration using the default reqwest client.
    pub fn from_config(config: &Config) -> Result<Self, NetbirdBrokerError> {
        Self::with_client(config, Arc::new(ReqwestHttpClient))
    }

    /// Build a broker with a custom HTTP client (used in tests).
    pub fn with_client(
        config: &Config,
        http: Arc<dyn HttpClient>,
    ) -> Result<Self, NetbirdBrokerError> {
        Ok(Self {
            setup_keys_url: build_setup_keys_url(&config.netbird_management_url)?,
            management_token: config.netbird_management_token.clone(),
            http,
        })
    }

    /// Create a single-use setup key for `agent_name`.
    pub fn create_setup_key(
        &self,
        agent_name: &str,
    ) -> Result<CreatedSetupKey, NetbirdBrokerError> {
        let body = json!({
            "name": format!("{SETUP_KEY_NAME_PREFIX}{agent_name}"),
            "type": "one-off",
            "expires_in": SETUP_KEY_EXPIRES_IN_SECS,
            "auto_groups": [],
            "usage_limit": 1,
            "ephemeral": false,
        });

        let authorization = format!("Token {}", self.management_token);
        let response = self
            .http
            .post_json(&self.setup_keys_url, &authorization, &body)
            .map_err(NetbirdBrokerError::Http)?;

        if response.status != 200 {
            return Err(NetbirdBrokerError::UnexpectedStatus {
                status: response.status,
            });
        }

        let parsed: SetupKeyResponse = serde_json::from_str(&response.body)
            .map_err(|_| NetbirdBrokerError::InvalidResponse)?;

        let setup_key = parsed
            .key
            .filter(|value| !value.is_empty())
            .ok_or(NetbirdBrokerError::MissingKey)?;

        Ok(CreatedSetupKey { setup_key })
    }
}

#[derive(Debug, Deserialize)]
struct SetupKeyResponse {
    key: Option<String>,
}

fn build_setup_keys_url(management_url: &str) -> Result<String, NetbirdBrokerError> {
    let trimmed = management_url.trim_end_matches('/');
    let mut base =
        Url::parse(trimmed).map_err(|_| NetbirdBrokerError::InvalidManagementUrl)?;

    {
        let mut segments = base
            .path_segments_mut()
            .map_err(|_| NetbirdBrokerError::InvalidManagementUrl)?;
        segments.pop_if_empty();
        for segment in SETUP_KEYS_PATH.trim_start_matches('/').split('/') {
            segments.push(segment);
        }
    }

    Ok(base.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    use serde_json::Value;
    use wiremock::matchers::{body_json, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use crate::testutil::test_config;

    struct RecordingClient {
        last_url: Mutex<Option<String>>,
        last_auth: Mutex<Option<String>>,
        last_body: Mutex<Option<Value>>,
        response: HttpResponse,
    }

    impl RecordingClient {
        fn new(response: HttpResponse) -> Self {
            Self {
                last_url: Mutex::new(None),
                last_auth: Mutex::new(None),
                last_body: Mutex::new(None),
                response,
            }
        }

        fn take_request(&self) -> (String, String, Value) {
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

    impl HttpClient for RecordingClient {
        fn post_json(
            &self,
            url: &str,
            authorization: &str,
            body: &Value,
        ) -> Result<HttpResponse, HttpClientError> {
            *self.last_url.lock().expect("lock url") = Some(url.to_owned());
            *self.last_auth.lock().expect("lock auth") = Some(authorization.to_owned());
            *self.last_body.lock().expect("lock body") = Some(body.clone());
            Ok(self.response.clone())
        }
    }

    fn broker_config(management_url: &str) -> Config {
        let mut config = test_config("/tmp/controller.db");
        config.netbird_management_url = management_url.to_owned();
        config.netbird_management_token = "test-netbird-token".to_owned();
        config
    }

    #[test]
    fn build_setup_keys_url_joins_management_base() {
        assert_eq!(
            build_setup_keys_url("https://netbird.example.com").expect("url"),
            "https://netbird.example.com/api/setup-keys"
        );
        assert_eq!(
            build_setup_keys_url("https://netbird.example.com/").expect("url"),
            "https://netbird.example.com/api/setup-keys"
        );
    }

    #[test]
    fn create_setup_key_posts_expected_payload() {
        let secret_key = "A616097E-FCF0-48FA-9354-CA4A61142761";
        let client = Arc::new(RecordingClient::new(HttpResponse {
            status: 200,
            body: format!(r#"{{"key":"{secret_key}"}}"#),
        }));
        let config = broker_config("https://netbird.test.example");
        let broker = NetbirdBroker::with_client(&config, client.clone()).expect("broker");

        let created = broker
            .create_setup_key("alice-workstation")
            .expect("create setup key");

        assert_eq!(created.setup_key, secret_key);

        let (url, auth, body) = client.take_request();
        assert_eq!(url, "https://netbird.test.example/api/setup-keys");
        assert_eq!(auth, "Token test-netbird-token");
        assert_eq!(body["name"], "llmr-enroll-alice-workstation");
        assert_eq!(body["type"], "one-off");
        assert_eq!(body["expires_in"], 86_400);
        assert_eq!(body["auto_groups"], json!([]));
        assert_eq!(body["usage_limit"], 1);
        assert_eq!(body["ephemeral"], false);
    }

    #[test]
    fn create_setup_key_rejects_unexpected_status() {
        let client = Arc::new(RecordingClient::new(HttpResponse {
            status: 401,
            body: r#"{"message":"unauthorized"}"#.to_owned(),
        }));
        let config = broker_config("https://netbird.test.example");
        let broker = NetbirdBroker::with_client(&config, client).expect("broker");

        let err = broker
            .create_setup_key("alice-workstation")
            .expect_err("401 should fail");

        assert_eq!(
            err,
            NetbirdBrokerError::UnexpectedStatus { status: 401 }
        );
    }

    #[test]
    fn create_setup_key_rejects_missing_key_field() {
        let client = Arc::new(RecordingClient::new(HttpResponse {
            status: 200,
            body: r#"{"id":"123","name":"llmr-enroll-alice"}"#.to_owned(),
        }));
        let config = broker_config("https://netbird.test.example");
        let broker = NetbirdBroker::with_client(&config, client).expect("broker");

        let err = broker
            .create_setup_key("alice-workstation")
            .expect_err("missing key should fail");

        assert_eq!(err, NetbirdBrokerError::MissingKey);
    }

    #[test]
    fn error_messages_do_not_echo_secrets() {
        let secret_key = "A616097E-FCF0-48FA-9354-CA4A61142761";
        let management_token = "super-secret-management-token";
        let client = Arc::new(RecordingClient::new(HttpResponse {
            status: 500,
            body: format!(r#"{{"key":"{secret_key}","error":"failed"}}"#),
        }));
        let mut config = broker_config("https://netbird.test.example");
        config.netbird_management_token = management_token.to_owned();
        let broker = NetbirdBroker::with_client(&config, client).expect("broker");

        let err = broker
            .create_setup_key("alice-workstation")
            .expect_err("500 should fail");
        let message = err.to_string();

        assert!(!message.contains(management_token));
        assert!(!message.contains(secret_key));
        assert!(!message.contains("failed"));
    }

    #[test]
    fn created_setup_key_debug_redacts_value() {
        let created = CreatedSetupKey {
            setup_key: "A616097E-FCF0-48FA-9354-CA4A61142761".to_owned(),
        };
        let debug = format!("{created:?}");
        assert!(debug.contains("<redacted>"));
        assert!(!debug.contains("A616097E"));
    }

    #[test]
    fn create_setup_key_against_mock_server() {
        let rt = tokio::runtime::Runtime::new().expect("runtime");
        let mock_server = rt.block_on(MockServer::start());
        let secret_key = "A616097E-FCF0-48FA-9354-CA4A61142761";

        rt.block_on(async {
            Mock::given(method("POST"))
                .and(path("/api/setup-keys"))
                .and(header("Authorization", "Token test-netbird-token"))
                .and(header("Content-Type", "application/json"))
                .and(body_json(json!({
                    "name": "llmr-enroll-mock-agent",
                    "type": "one-off",
                    "expires_in": 86_400,
                    "auto_groups": [],
                    "usage_limit": 1,
                    "ephemeral": false,
                })))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "id": "123",
                    "key": secret_key,
                })))
                .mount(&mock_server)
                .await;
        });
        drop(rt);

        let config = broker_config(&mock_server.uri());
        let broker = NetbirdBroker::from_config(&config).expect("broker");

        let created = broker
            .create_setup_key("mock-agent")
            .expect("create setup key via mock server");

        assert_eq!(created.setup_key, secret_key);
    }
}
