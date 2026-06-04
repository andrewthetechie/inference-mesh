use serde_json::json;
use std::sync::Arc;

use super::{BrokerError, SetupKey, SetupKeyBroker};

pub fn build_setup_key_request(contributor: &str, group: Option<&str>) -> serde_json::Value {
    let mut request = json!({
        "name": format!("im-enroll-{contributor}"),
        "type": "one-off",
        "expires_in": 3600,
        "usage_limit": 1,
        "ephemeral": false,
    });

    if let Some(g) = group {
        request["auto_groups"] = json!([g]);
    }

    request
}

pub struct NetbirdBroker {
    base_url: String,
    mgmt_token: String,
    group: Option<String>,
}

impl NetbirdBroker {
    pub fn new(base_url: String, mgmt_token: String, group: Option<String>) -> Self {
        Self {
            base_url,
            mgmt_token,
            group,
        }
    }
}

// Redact the management token in Debug output.
impl std::fmt::Debug for NetbirdBroker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NetbirdBroker")
            .field("base_url", &self.base_url)
            .field("mgmt_token", &"[REDACTED]")
            .field("group", &self.group)
            .finish()
    }
}

#[async_trait::async_trait]
impl SetupKeyBroker for NetbirdBroker {
    async fn mint_setup_key(&self, contributor: &str) -> Result<SetupKey, BrokerError> {
        let body = build_setup_key_request(contributor, self.group.as_deref());

        let url = format!("{}/api/setup-keys", self.base_url);

        let resp = reqwest::Client::new()
            .post(&url)
            .header("Authorization", format!("Token {}", self.mgmt_token))
            .json(&body)
            .send()
            .await?;

        let status = resp.status();
        let envelope: serde_json::Value = resp.json().await?;

        if !status.is_success() {
            return Err(BrokerError::Unexpected(format!(
                "NetBird API returned {}: {}",
                status, envelope
            )));
        }

        let setup_key: SetupKey = serde_json::from_value(envelope)
            .map_err(|e| BrokerError::Unexpected(format!("failed to parse SetupKey: {e}")))?;

        Ok(setup_key)
    }
}

pub struct FakeBroker {
    response: Arc<std::sync::Mutex<Result<SetupKey, BrokerError>>>,
}

impl FakeBroker {
    #[allow(dead_code)] // used by tests
    pub fn new(key: String) -> Self {
        Self {
            response: Arc::new(std::sync::Mutex::new(Ok(SetupKey { key }))),
        }
    }

    #[allow(dead_code)] // used by tests
    pub fn failing(error: BrokerError) -> Self {
        Self {
            response: Arc::new(std::sync::Mutex::new(Err(error))),
        }
    }
}

#[async_trait::async_trait]
impl SetupKeyBroker for FakeBroker {
    async fn mint_setup_key(&self, _contributor: &str) -> Result<SetupKey, BrokerError> {
        let guard = self.response.lock().unwrap();
        match guard.as_ref() {
            Ok(key) => Ok(SetupKey { key: key.key.clone() }),
            Err(BrokerError::Unexpected(msg)) => {
                Err(BrokerError::Unexpected(msg.clone()))
            }
            Err(BrokerError::Http(e)) => Err(BrokerError::Unexpected(e.to_string())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_setup_key_request_without_group() {
        let body = build_setup_key_request("alice", None);

        assert_eq!(body["name"], "im-enroll-alice");
        assert_eq!(body["type"], "one-off");
        assert_eq!(body["ephemeral"], false);
        assert_eq!(body["usage_limit"], 1);
        assert_eq!(body["expires_in"], 3600);
        assert!(body.get("auto_groups").is_none() || body["auto_groups"].is_null());
    }

    #[test]
    fn build_setup_key_request_with_group() {
        let body = build_setup_key_request("bob", Some("team-bob"));

        assert_eq!(body["name"], "im-enroll-bob");
        assert_eq!(body["type"], "one-off");
        assert_eq!(body["ephemeral"], false);
        assert_eq!(body["usage_limit"], 1);
        assert_eq!(body["expires_in"], 3600);
        assert_eq!(body["auto_groups"], json!(["team-bob"]));
    }

    #[tokio::test]
    async fn fake_broker_returns_canned_key() {
        let broker = FakeBroker::new("sk-test-abc123".to_string());
        let key = broker.mint_setup_key("alice").await.unwrap();
        assert_eq!(key.key, "sk-test-abc123");
    }

    #[tokio::test]
    async fn fake_broker_returns_error() {
        let broker = FakeBroker::failing(BrokerError::Unexpected("simulated failure".into()));
        let err = broker.mint_setup_key("alice").await.unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("simulated failure"));
    }
}
