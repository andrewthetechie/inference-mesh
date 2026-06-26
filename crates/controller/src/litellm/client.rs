//! LiteLLM admin API client for model lifecycle operations.

use std::fmt;
use std::sync::Arc;

use serde::Deserialize;
use serde_json::{json, Value};
use url::Url;

use crate::config::Config;
use crate::netbird::{HttpClientError, HttpResponse};

use super::model::{LiteLlmModelParams, LiteLlmModelPayload};

const MODEL_NEW_PATH: &str = "/model/new";
const MODEL_DELETE_PATH: &str = "/model/delete";
const MODEL_INFO_PATH: &str = "/model/info";
const HEALTH_READINESS_PATH: &str = "/health/readiness";

/// Model identity returned from a successful `/model/new` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedLiteLlmModel {
    pub published_model_name: String,
    pub litellm_model_id: Option<String>,
}

/// Target for `/model/delete` calls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiteLlmDeleteTarget {
    PublishedModelName(String),
    LiteLlmModelId(String),
}

/// LiteLLM reachability for model lifecycle operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiteLlmHealthStatus {
    pub healthy: bool,
    pub database_connected: bool,
}

/// Error from LiteLLM admin API calls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiteLlmClientError {
    Unauthorized,
    Unavailable,
    ValidationFailed,
    MalformedResponse,
    NetworkError,
    StoreModelInDbDisabled,
    UnexpectedResponse { status: u16 },
}

impl fmt::Display for LiteLlmClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LiteLlmClientError::Unauthorized => write!(f, "LiteLLM admin request unauthorized"),
            LiteLlmClientError::Unavailable => write!(f, "LiteLLM unavailable"),
            LiteLlmClientError::ValidationFailed => {
                write!(f, "LiteLLM rejected request validation")
            }
            LiteLlmClientError::MalformedResponse => {
                write!(f, "LiteLLM returned a malformed response")
            }
            LiteLlmClientError::NetworkError => write!(f, "LiteLLM network request failed"),
            LiteLlmClientError::StoreModelInDbDisabled => write!(
                f,
                "LiteLLM STORE_MODEL_IN_DB is disabled or models are not persisted to Postgres"
            ),
            LiteLlmClientError::UnexpectedResponse { status } => {
                write!(f, "LiteLLM returned unexpected status {status}")
            }
        }
    }
}

impl std::error::Error for LiteLlmClientError {}

/// Minimal HTTP client boundary for test doubles.
pub trait LiteLlmHttpClient: Send + Sync {
    fn post_json(
        &self,
        url: &str,
        authorization: &str,
        body: &Value,
    ) -> Result<HttpResponse, HttpClientError>;

    fn get(
        &self,
        url: &str,
        authorization: Option<&str>,
    ) -> Result<HttpResponse, HttpClientError>;
}

/// Production HTTP client using blocking reqwest.
#[derive(Debug, Default, Clone, Copy)]
pub struct ReqwestLiteLlmHttpClient;

impl LiteLlmHttpClient for ReqwestLiteLlmHttpClient {
    fn post_json(
        &self,
        url: &str,
        authorization: &str,
        body: &Value,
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

    fn get(
        &self,
        url: &str,
        authorization: Option<&str>,
    ) -> Result<HttpResponse, HttpClientError> {
        let mut request = reqwest::blocking::Client::new()
            .get(url)
            .header("Accept", "application/json");

        if let Some(authorization) = authorization {
            request = request.header("Authorization", authorization);
        }

        let response = request.send().map_err(|_| HttpClientError::RequestFailed)?;

        let status = response.status().as_u16();
        let body = response
            .text()
            .map_err(|_| HttpClientError::BodyReadFailed)?;

        Ok(HttpResponse { status, body })
    }
}

/// LiteLLM admin API client.
pub struct LiteLlmClient {
    admin_base_url: String,
    authorization: String,
    http: Arc<dyn LiteLlmHttpClient>,
}

impl fmt::Debug for LiteLlmClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LiteLlmClient")
            .field("admin_base_url", &self.admin_base_url)
            .field("authorization", &"<redacted>")
            .finish_non_exhaustive()
    }
}

impl LiteLlmClient {
    /// Build a client from controller configuration using the default reqwest client.
    pub fn from_config(config: &Config) -> Result<Self, LiteLlmClientError> {
        Self::with_client(config, Arc::new(ReqwestLiteLlmHttpClient))
    }

    /// Build a client with a custom HTTP client (used in tests).
    pub fn with_client(
        config: &Config,
        http: Arc<dyn LiteLlmHttpClient>,
    ) -> Result<Self, LiteLlmClientError> {
        Ok(Self {
            admin_base_url: config.litellm_admin_url.trim_end_matches('/').to_owned(),
            authorization: format!("Bearer {}", config.litellm_admin_key),
            http,
        })
    }

    /// Register one model via `POST /model/new`.
    pub fn create_model(
        &self,
        payload: &LiteLlmModelPayload,
    ) -> Result<CreatedLiteLlmModel, LiteLlmClientError> {
        let url = join_admin_path(&self.admin_base_url, MODEL_NEW_PATH)?;
        let body = serde_json::to_value(payload).map_err(|_| LiteLlmClientError::MalformedResponse)?;

        let response = self
            .http
            .post_json(&url, &self.authorization, &body)
            .map_err(|_| LiteLlmClientError::NetworkError)?;

        map_create_response(&response, &payload.model_name)
    }

    /// Delete one model via `POST /model/delete`.
    ///
    /// Deleting an already-absent model is a successful no-op.
    pub fn delete_model(&self, target: LiteLlmDeleteTarget) -> Result<(), LiteLlmClientError> {
        let model_id = match self.resolve_delete_id(&target)? {
            Some(model_id) => model_id,
            None => return Ok(()),
        };

        let url = join_admin_path(&self.admin_base_url, MODEL_DELETE_PATH)?;
        let body = json!({ "id": model_id });

        let response = self
            .http
            .post_json(&url, &self.authorization, &body)
            .map_err(|_| LiteLlmClientError::NetworkError)?;

        if response.status == 200 {
            return Ok(());
        }

        if is_delete_not_found(&response) {
            return Ok(());
        }

        Err(map_error_response(&response))
    }

    /// Check whether LiteLLM is reachable for model lifecycle calls.
    pub fn check_health(&self) -> Result<LiteLlmHealthStatus, LiteLlmClientError> {
        let url = join_admin_path(&self.admin_base_url, HEALTH_READINESS_PATH)?;
        let response = self
            .http
            .get(&url, None)
            .map_err(|_| LiteLlmClientError::NetworkError)?;

        if response.status == 503 {
            return Ok(LiteLlmHealthStatus {
                healthy: false,
                database_connected: false,
            });
        }

        if response.status != 200 {
            return Err(map_error_response(&response));
        }

        let parsed: ReadinessResponse = serde_json::from_str(&response.body)
            .map_err(|_| LiteLlmClientError::MalformedResponse)?;

        let database_connected = parsed.db.as_deref() == Some("connected");
        let healthy = parsed.status.as_deref() == Some("healthy") && database_connected;

        Ok(LiteLlmHealthStatus {
            healthy,
            database_connected,
        })
    }

    /// Verifies LiteLLM persists models to Postgres (`STORE_MODEL_IN_DB=true`).
    ///
    /// Creates a short-lived probe model, confirms it appears in `/model/info`, then deletes it.
    pub fn verify_store_model_in_db(&self) -> Result<(), LiteLlmClientError> {
        let health = self.check_health()?;
        if !health.database_connected {
            return Err(LiteLlmClientError::StoreModelInDbDisabled);
        }

        let probe_name = format!("_llm_router_store_probe_{}", uuid::Uuid::new_v4());
        let payload = LiteLlmModelPayload {
            model_name: probe_name.clone(),
            litellm_params: LiteLlmModelParams {
                model: "openai/probe".to_owned(),
                api_base: "http://127.0.0.1:1".to_owned(),
                api_key: None,
            },
        };

        let created = self.create_model(&payload)?;
        let listed = self
            .list_models()?
            .into_iter()
            .any(|entry| entry.model_name == probe_name);
        if !listed {
            return Err(LiteLlmClientError::StoreModelInDbDisabled);
        }

        let delete_target = match created.litellm_model_id {
            Some(model_id) => LiteLlmDeleteTarget::LiteLlmModelId(model_id),
            None => LiteLlmDeleteTarget::PublishedModelName(probe_name),
        };
        self.delete_model(delete_target)?;
        Ok(())
    }

    fn resolve_delete_id(
        &self,
        target: &LiteLlmDeleteTarget,
    ) -> Result<Option<String>, LiteLlmClientError> {
        match target {
            LiteLlmDeleteTarget::LiteLlmModelId(model_id) => Ok(Some(model_id.clone())),
            LiteLlmDeleteTarget::PublishedModelName(model_name) => {
                let models = self.list_models()?;
                Ok(models
                    .into_iter()
                    .find(|entry| entry.model_name == *model_name)
                    .map(|entry| entry.model_id))
            }
        }
    }

    fn list_models(&self) -> Result<Vec<ModelInfoEntry>, LiteLlmClientError> {
        let url = join_admin_path(&self.admin_base_url, MODEL_INFO_PATH)?;
        let response = self
            .http
            .get(&url, Some(&self.authorization))
            .map_err(|_| LiteLlmClientError::NetworkError)?;

        if response.status == 401 || response.status == 403 {
            return Err(LiteLlmClientError::Unauthorized);
        }

        if response.status == 500 || response.status == 502 || response.status == 503 {
            return Err(LiteLlmClientError::Unavailable);
        }

        if response.status != 200 {
            return Err(LiteLlmClientError::UnexpectedResponse {
                status: response.status,
            });
        }

        let parsed: ModelInfoListResponse = serde_json::from_str(&response.body)
            .map_err(|_| LiteLlmClientError::MalformedResponse)?;

        Ok(parsed
            .data
            .into_iter()
            .filter_map(|entry| {
                let model_id = entry.model_info.and_then(|info| info.id)?;
                Some(ModelInfoEntry {
                    model_name: entry.model_name,
                    model_id,
                })
            })
            .collect())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ModelInfoEntry {
    model_name: String,
    model_id: String,
}

#[derive(Debug, Deserialize)]
struct ModelInfoListResponse {
    data: Vec<ModelInfoListItem>,
}

#[derive(Debug, Deserialize)]
struct ModelInfoListItem {
    model_name: String,
    model_info: Option<ModelInfoId>,
}

#[derive(Debug, Deserialize)]
struct ModelInfoId {
    id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CreateModelResponse {
    model_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ReadinessResponse {
    status: Option<String>,
    db: Option<String>,
}

fn join_admin_path(base_url: &str, path: &str) -> Result<String, LiteLlmClientError> {
    let mut base = Url::parse(base_url).map_err(|_| LiteLlmClientError::Unavailable)?;

    {
        let mut segments = base
            .path_segments_mut()
            .map_err(|_| LiteLlmClientError::Unavailable)?;
        segments.pop_if_empty();
        for segment in path.trim_start_matches('/').split('/') {
            segments.push(segment);
        }
    }

    Ok(base.to_string())
}

fn map_create_response(
    response: &HttpResponse,
    published_model_name: &str,
) -> Result<CreatedLiteLlmModel, LiteLlmClientError> {
    if response.status == 200 {
        let parsed: CreateModelResponse = serde_json::from_str(&response.body)
            .map_err(|_| LiteLlmClientError::MalformedResponse)?;

        return Ok(CreatedLiteLlmModel {
            published_model_name: published_model_name.to_owned(),
            litellm_model_id: parsed.model_id,
        });
    }

    Err(map_error_response(response))
}

fn map_error_response(response: &HttpResponse) -> LiteLlmClientError {
    match response.status {
        401 | 403 => LiteLlmClientError::Unauthorized,
        400 | 422 => LiteLlmClientError::ValidationFailed,
        500 | 502 | 503 | 504 => LiteLlmClientError::Unavailable,
        _ => LiteLlmClientError::UnexpectedResponse {
            status: response.status,
        },
    }
}

fn is_delete_not_found(response: &HttpResponse) -> bool {
    if response.status != 400 {
        return false;
    }

    let Ok(parsed) = serde_json::from_str::<Value>(&response.body) else {
        return response.body.contains("not found");
    };

    let detail = parsed
        .get("detail")
        .or_else(|| parsed.get("error"))
        .and_then(Value::as_str)
        .or_else(|| parsed.get("detail").and_then(|value| value.get("error")).and_then(Value::as_str));

    match detail {
        Some(message) => message.contains("not found"),
        None => response.body.contains("not found"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    use wiremock::matchers::{body_json, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use crate::litellm::model::{LiteLlmModelParams, LiteLlmModelPayload};
    use crate::testutil::test_config;

    struct RecordingClient {
        requests: Mutex<Vec<RecordedRequest>>,
        responses: Mutex<Vec<HttpResponse>>,
    }

    #[derive(Debug, Clone)]
    enum RecordedRequest {
        Post {
            url: String,
            authorization: String,
            body: Value,
        },
        Get {
            url: String,
            authorization: Option<String>,
        },
    }

    impl RecordingClient {
        fn new(responses: Vec<HttpResponse>) -> Self {
            Self {
                requests: Mutex::new(Vec::new()),
                responses: Mutex::new(responses),
            }
        }

        fn take_requests(&self) -> Vec<RecordedRequest> {
            std::mem::take(&mut *self.requests.lock().expect("lock requests"))
        }
    }

    impl LiteLlmHttpClient for RecordingClient {
        fn post_json(
            &self,
            url: &str,
            authorization: &str,
            body: &Value,
        ) -> Result<HttpResponse, HttpClientError> {
            self.requests
                .lock()
                .expect("lock requests")
                .push(RecordedRequest::Post {
                    url: url.to_owned(),
                    authorization: authorization.to_owned(),
                    body: body.clone(),
                });

            let mut responses = self.responses.lock().expect("lock responses");
            if responses.is_empty() {
                return Err(HttpClientError::RequestFailed);
            }
            Ok(responses.remove(0))
        }

        fn get(
            &self,
            url: &str,
            authorization: Option<&str>,
        ) -> Result<HttpResponse, HttpClientError> {
            self.requests
                .lock()
                .expect("lock requests")
                .push(RecordedRequest::Get {
                    url: url.to_owned(),
                    authorization: authorization.map(str::to_owned),
                });

            let mut responses = self.responses.lock().expect("lock responses");
            if responses.is_empty() {
                return Err(HttpClientError::RequestFailed);
            }
            Ok(responses.remove(0))
        }
    }

    fn litellm_config(admin_url: &str) -> Config {
        let mut config = test_config("/tmp/controller.db");
        config.litellm_admin_url = admin_url.to_owned();
        config.litellm_admin_key = "test-litellm-admin-key".to_owned();
        config
    }

    fn sample_payload() -> LiteLlmModelPayload {
        LiteLlmModelPayload {
            model_name: "alice-workstation/ollama/llama3".to_owned(),
            litellm_params: LiteLlmModelParams {
                model: "openai/llama3".to_owned(),
                api_base: "http://100.64.0.1:18080".to_owned(),
                api_key: Some("provider-secret".to_owned()),
            },
        }
    }

    #[test]
    fn join_admin_path_appends_endpoint() {
        assert_eq!(
            join_admin_path("https://litellm.test.example", MODEL_NEW_PATH).expect("url"),
            "https://litellm.test.example/model/new"
        );
        assert_eq!(
            join_admin_path("https://litellm.test.example/", MODEL_DELETE_PATH).expect("url"),
            "https://litellm.test.example/model/delete"
        );
    }

    #[test]
    fn create_model_posts_payload_and_returns_identity() {
        let client = Arc::new(RecordingClient::new(vec![HttpResponse {
            status: 200,
            body: json!({
                "model_id": "model-abc123",
                "model_name": "alice-workstation/ollama/llama3"
            })
            .to_string(),
        }]));
        let config = litellm_config("https://litellm.test.example");
        let litellm = LiteLlmClient::with_client(&config, client.clone()).expect("client");
        let payload = sample_payload();

        let created = litellm.create_model(&payload).expect("create model");

        assert_eq!(
            created,
            CreatedLiteLlmModel {
                published_model_name: "alice-workstation/ollama/llama3".to_owned(),
                litellm_model_id: Some("model-abc123".to_owned()),
            }
        );

        let requests = client.take_requests();
        assert_eq!(requests.len(), 1);
        match &requests[0] {
            RecordedRequest::Post {
                url,
                authorization,
                body,
            } => {
                assert_eq!(url, "https://litellm.test.example/model/new");
                assert_eq!(authorization, "Bearer test-litellm-admin-key");
                assert_eq!(body["model_name"], "alice-workstation/ollama/llama3");
                assert_eq!(body["litellm_params"]["model"], "openai/llama3");
                assert_eq!(body["litellm_params"]["api_base"], "http://100.64.0.1:18080");
                assert_eq!(body["litellm_params"]["api_key"], "provider-secret");
            }
            other => panic!("unexpected request: {other:?}"),
        }
    }

    #[test]
    fn create_model_without_model_id_still_returns_published_name() {
        let client = Arc::new(RecordingClient::new(vec![HttpResponse {
            status: 200,
            body: json!({
                "model_name": "alice-workstation/ollama/llama3"
            })
            .to_string(),
        }]));
        let config = litellm_config("https://litellm.test.example");
        let litellm = LiteLlmClient::with_client(&config, client).expect("client");

        let created = litellm
            .create_model(&sample_payload())
            .expect("create without model id");

        assert_eq!(
            created.published_model_name,
            "alice-workstation/ollama/llama3"
        );
        assert!(created.litellm_model_id.is_none());
    }

    #[test]
    fn delete_model_by_litellm_model_id_uses_canonical_shape() {
        let client = Arc::new(RecordingClient::new(vec![HttpResponse {
            status: 200,
            body: r#"{"message":"Model: model-abc123 deleted successfully"}"#.to_owned(),
        }]));
        let config = litellm_config("https://litellm.test.example");
        let litellm = LiteLlmClient::with_client(&config, client.clone()).expect("client");

        litellm
            .delete_model(LiteLlmDeleteTarget::LiteLlmModelId(
                "model-abc123".to_owned(),
            ))
            .expect("delete by model id");

        let requests = client.take_requests();
        assert_eq!(requests.len(), 1);
        match &requests[0] {
            RecordedRequest::Post { body, .. } => {
                assert_eq!(body, &json!({ "id": "model-abc123" }));
            }
            other => panic!("unexpected request: {other:?}"),
        }
    }

    #[test]
    fn delete_model_by_published_name_resolves_id_then_deletes() {
        let client = Arc::new(RecordingClient::new(vec![
            HttpResponse {
                status: 200,
                body: json!({
                    "data": [{
                        "model_name": "alice-workstation/ollama/llama3",
                        "model_info": { "id": "model-abc123" }
                    }]
                })
                .to_string(),
            },
            HttpResponse {
                status: 200,
                body: r#"{"message":"Model: model-abc123 deleted successfully"}"#.to_owned(),
            },
        ]));
        let config = litellm_config("https://litellm.test.example");
        let litellm = LiteLlmClient::with_client(&config, client.clone()).expect("client");

        litellm
            .delete_model(LiteLlmDeleteTarget::PublishedModelName(
                "alice-workstation/ollama/llama3".to_owned(),
            ))
            .expect("delete by published name");

        let requests = client.take_requests();
        assert_eq!(requests.len(), 2);
        match &requests[0] {
            RecordedRequest::Get { url, authorization } => {
                assert_eq!(url, "https://litellm.test.example/model/info");
                assert_eq!(authorization.as_deref(), Some("Bearer test-litellm-admin-key"));
            }
            other => panic!("unexpected first request: {other:?}"),
        }
        match &requests[1] {
            RecordedRequest::Post { body, .. } => {
                assert_eq!(body, &json!({ "id": "model-abc123" }));
            }
            other => panic!("unexpected second request: {other:?}"),
        }
    }

    #[test]
    fn delete_model_treats_missing_model_as_noop() {
        let client = Arc::new(RecordingClient::new(vec![HttpResponse {
            status: 400,
            body: json!({
                "detail": { "error": "Model with id=model-abc123 not found in db" }
            })
            .to_string(),
        }]));
        let config = litellm_config("https://litellm.test.example");
        let litellm = LiteLlmClient::with_client(&config, client).expect("client");

        litellm
            .delete_model(LiteLlmDeleteTarget::LiteLlmModelId(
                "model-abc123".to_owned(),
            ))
            .expect("missing model should no-op");
    }

    #[test]
    fn delete_model_by_missing_published_name_is_noop_without_delete_call() {
        let client = Arc::new(RecordingClient::new(vec![HttpResponse {
            status: 200,
            body: json!({ "data": [] }).to_string(),
        }]));
        let config = litellm_config("https://litellm.test.example");
        let litellm = LiteLlmClient::with_client(&config, client.clone()).expect("client");

        litellm
            .delete_model(LiteLlmDeleteTarget::PublishedModelName(
                "alice-workstation/ollama/missing".to_owned(),
            ))
            .expect("missing published name should no-op");

        let requests = client.take_requests();
        assert_eq!(requests.len(), 1);
        assert!(matches!(requests[0], RecordedRequest::Get { .. }));
    }

    #[test]
    fn create_model_maps_unauthorized() {
        let client = Arc::new(RecordingClient::new(vec![HttpResponse {
            status: 401,
            body: r#"{"error":"unauthorized"}"#.to_owned(),
        }]));
        let config = litellm_config("https://litellm.test.example");
        let litellm = LiteLlmClient::with_client(&config, client).expect("client");

        let err = litellm
            .create_model(&sample_payload())
            .expect_err("401 should fail");

        assert_eq!(err, LiteLlmClientError::Unauthorized);
    }

    #[test]
    fn create_model_maps_validation_failure() {
        let client = Arc::new(RecordingClient::new(vec![HttpResponse {
            status: 400,
            body: r#"{"detail":{"error":"invalid model params"}}"#.to_owned(),
        }]));
        let config = litellm_config("https://litellm.test.example");
        let litellm = LiteLlmClient::with_client(&config, client).expect("client");

        let err = litellm
            .create_model(&sample_payload())
            .expect_err("400 should fail");

        assert_eq!(err, LiteLlmClientError::ValidationFailed);
    }

    #[test]
    fn create_model_maps_unavailable() {
        let client = Arc::new(RecordingClient::new(vec![HttpResponse {
            status: 500,
            body: r#"{"error":"No DB Connected"}"#.to_owned(),
        }]));
        let config = litellm_config("https://litellm.test.example");
        let litellm = LiteLlmClient::with_client(&config, client).expect("client");

        let err = litellm
            .create_model(&sample_payload())
            .expect_err("500 should fail");

        assert_eq!(err, LiteLlmClientError::Unavailable);
    }

    #[test]
    fn create_model_maps_malformed_response() {
        let client = Arc::new(RecordingClient::new(vec![HttpResponse {
            status: 200,
            body: "not-json".to_owned(),
        }]));
        let config = litellm_config("https://litellm.test.example");
        let litellm = LiteLlmClient::with_client(&config, client).expect("client");

        let err = litellm
            .create_model(&sample_payload())
            .expect_err("malformed json should fail");

        assert_eq!(err, LiteLlmClientError::MalformedResponse);
    }

    #[test]
    fn create_model_maps_network_error() {
        struct FailingClient;

        impl LiteLlmHttpClient for FailingClient {
            fn post_json(
                &self,
                _url: &str,
                _authorization: &str,
                _body: &Value,
            ) -> Result<HttpResponse, HttpClientError> {
                Err(HttpClientError::RequestFailed)
            }

            fn get(
                &self,
                _url: &str,
                _authorization: Option<&str>,
            ) -> Result<HttpResponse, HttpClientError> {
                Err(HttpClientError::RequestFailed)
            }
        }

        let config = litellm_config("https://litellm.test.example");
        let litellm =
            LiteLlmClient::with_client(&config, Arc::new(FailingClient)).expect("client");

        let err = litellm
            .create_model(&sample_payload())
            .expect_err("network failure");

        assert_eq!(err, LiteLlmClientError::NetworkError);
    }

    #[test]
    fn check_health_success_when_db_connected() {
        let client = Arc::new(RecordingClient::new(vec![HttpResponse {
            status: 200,
            body: json!({ "status": "healthy", "db": "connected" }).to_string(),
        }]));
        let config = litellm_config("https://litellm.test.example");
        let litellm = LiteLlmClient::with_client(&config, client.clone()).expect("client");

        let status = litellm.check_health().expect("health check");

        assert_eq!(
            status,
            LiteLlmHealthStatus {
                healthy: true,
                database_connected: true,
            }
        );

        let requests = client.take_requests();
        assert_eq!(requests.len(), 1);
        match &requests[0] {
            RecordedRequest::Get { url, authorization } => {
                assert_eq!(url, "https://litellm.test.example/health/readiness");
                assert!(authorization.is_none());
            }
            other => panic!("unexpected request: {other:?}"),
        }
    }

    #[test]
    fn check_health_failure_when_db_disconnected() {
        let client = Arc::new(RecordingClient::new(vec![HttpResponse {
            status: 503,
            body: json!({ "status": "healthy", "db": "disconnected" }).to_string(),
        }]));
        let config = litellm_config("https://litellm.test.example");
        let litellm = LiteLlmClient::with_client(&config, client).expect("client");

        let status = litellm.check_health().expect("health check");

        assert_eq!(
            status,
            LiteLlmHealthStatus {
                healthy: false,
                database_connected: false,
            }
        );
    }

    #[test]
    fn error_messages_do_not_echo_secrets() {
        let admin_key = "super-secret-litellm-admin-key";
        let provider_secret = "provider-secret";
        let client = Arc::new(RecordingClient::new(vec![HttpResponse {
            status: 500,
            body: format!(r#"{{"api_key":"{provider_secret}","error":"failed"}}"#),
        }]));
        let mut config = litellm_config("https://litellm.test.example");
        config.litellm_admin_key = admin_key.to_owned();
        let litellm = LiteLlmClient::with_client(&config, client).expect("client");

        let err = litellm
            .create_model(&sample_payload())
            .expect_err("500 should fail");
        let message = err.to_string();

        assert!(!message.contains(admin_key));
        assert!(!message.contains(provider_secret));
        assert!(!message.contains("failed"));
    }

    #[test]
    fn verify_store_model_in_db_requires_database_connected() {
        let client = Arc::new(RecordingClient::new(vec![HttpResponse {
            status: 503,
            body: json!({ "status": "healthy", "db": "disconnected" }).to_string(),
        }]));
        let config = litellm_config("https://litellm.test.example");
        let litellm = LiteLlmClient::with_client(&config, client).expect("client");

        let err = litellm
            .verify_store_model_in_db()
            .expect_err("disconnected db should fail");

        assert_eq!(err, LiteLlmClientError::StoreModelInDbDisabled);
    }

    #[test]
    fn client_debug_redacts_authorization() {
        let config = litellm_config("https://litellm.test.example");
        let litellm = LiteLlmClient::with_client(&config, Arc::new(RecordingClient::new(vec![])))
            .expect("client");

        let debug = format!("{litellm:?}");
        assert!(debug.contains("<redacted>"));
        assert!(!debug.contains("test-litellm-admin-key"));
    }

    #[test]
    fn create_and_delete_against_mock_server() {
        let rt = tokio::runtime::Runtime::new().expect("runtime");
        let mock_server = rt.block_on(MockServer::start());

        rt.block_on(async {
            Mock::given(method("POST"))
                .and(path("/model/new"))
                .and(header("Authorization", "Bearer test-litellm-admin-key"))
                .and(header("Content-Type", "application/json"))
                .and(body_json(json!({
                    "model_name": "alice-workstation/ollama/llama3",
                    "litellm_params": {
                        "model": "openai/llama3",
                        "api_base": "http://100.64.0.1:18080",
                        "api_key": "provider-secret"
                    }
                })))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "model_id": "model-abc123",
                    "model_name": "alice-workstation/ollama/llama3"
                })))
                .mount(&mock_server)
                .await;

            Mock::given(method("POST"))
                .and(path("/model/delete"))
                .and(header("Authorization", "Bearer test-litellm-admin-key"))
                .and(body_json(json!({ "id": "model-abc123" })))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "message": "Model: model-abc123 deleted successfully"
                })))
                .mount(&mock_server)
                .await;
        });
        drop(rt);

        let config = litellm_config(&mock_server.uri());
        let litellm = LiteLlmClient::from_config(&config).expect("client");

        let created = litellm
            .create_model(&sample_payload())
            .expect("create via mock server");
        assert_eq!(created.litellm_model_id.as_deref(), Some("model-abc123"));

        litellm
            .delete_model(LiteLlmDeleteTarget::LiteLlmModelId(
                "model-abc123".to_owned(),
            ))
            .expect("delete via mock server");
    }
}
