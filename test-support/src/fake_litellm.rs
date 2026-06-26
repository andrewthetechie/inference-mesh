use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};

use axum::{
    body::Bytes,
    extract::State,
    http::StatusCode,
    response::IntoResponse,
    routing::post,
    Json, Router,
};
use controller::http::LiteLlmModelRegistrar;
use controller::litellm::{
    CreatedLiteLlmModel, LiteLlmClientError, LiteLlmDeleteTarget, LiteLlmDeleter,
    LiteLlmModelPayload,
};
use controller::providers::ProviderHealthLiteLlm;
use reqwest::Client;
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use url::Url;

use crate::http_log::SharedHttpCallLog;
use crate::mesh_routes::SharedMeshRouteTable;

#[derive(Debug, Clone)]
pub struct RegisteredLiteLlmModel {
    pub published_model_name: String,
    pub litellm_model_id: String,
    pub api_base: String,
    pub upstream_model: String,
}

#[derive(Debug, Default)]
struct LiteLlmState {
    models: Mutex<HashMap<String, RegisteredLiteLlmModel>>,
    next_id: Mutex<u64>,
}

/// In-process LiteLLM admin double plus optional HTTP forwarding surface.
#[derive(Clone)]
pub struct FakeLiteLlm {
    state: Arc<LiteLlmState>,
    routes: SharedMeshRouteTable,
    log: SharedHttpCallLog,
    http_client: Client,
}

impl FakeLiteLlm {
    pub fn new(routes: SharedMeshRouteTable, log: SharedHttpCallLog) -> Self {
        Self {
            state: Arc::new(LiteLlmState::default()),
            routes,
            log,
            http_client: Client::new(),
        }
    }

    pub fn published_models(&self) -> Vec<String> {
        self.state
            .models
            .lock()
            .expect("lock")
            .keys()
            .cloned()
            .collect()
    }

    pub fn contains_model(&self, published_model_name: &str) -> bool {
        self.state
            .models
            .lock()
            .expect("lock")
            .contains_key(published_model_name)
    }

    pub fn model_count(&self) -> usize {
        self.state.models.lock().expect("lock").len()
    }

    pub fn admin_calls(&self) -> Vec<crate::http_log::HttpCall> {
        self.log.calls()
    }

    pub async fn chat_completion(
        &self,
        published_model_name: &str,
        body: Value,
    ) -> Result<LiteLlmChatResponse, LiteLlmChatError> {
        let model = {
            let models = self.state.models.lock().expect("lock");
            models
                .get(published_model_name)
                .cloned()
                .ok_or(LiteLlmChatError::ModelNotFound)?
        };

        let api_base = Url::parse(&model.api_base).map_err(|_| LiteLlmChatError::RouteFailed)?;
        let host = api_base.host_str().ok_or(LiteLlmChatError::RouteFailed)?;
        let port = api_base.port().unwrap_or(if api_base.scheme() == "https" {
            443
        } else {
            80
        });
        let mesh_ip: IpAddr = host.parse().map_err(|_| LiteLlmChatError::RouteFailed)?;

        let route_target = self
            .routes
            .resolve(mesh_ip, port)
            .ok_or(LiteLlmChatError::RouteFailed)?;

        let path = api_base.path();
        let suffix = if path.is_empty() || path == "/" {
            "/v1/chat/completions".to_owned()
        } else {
            format!("{}/chat/completions", path.trim_end_matches('/'))
        };
        let forward_url = format!(
            "{}{}",
            route_target.trim_end_matches('/'),
            suffix
        );

        self.log.record("POST", "/v1/chat/completions", Some(body.clone()));

        let mut payload = body;
        if let Some(obj) = payload.as_object_mut() {
            obj.insert(
                "model".to_owned(),
                Value::String(model.upstream_model.clone()),
            );
        }

        let response = self
            .http_client
            .post(&forward_url)
            .json(&payload)
            .send()
            .await
            .map_err(|_| LiteLlmChatError::ProviderUnreachable)?;

        let status = response.status();
        let response_body: Value = response
            .json()
            .await
            .unwrap_or_else(|_| json!({"error": "invalid provider response"}));

        if !status.is_success() {
            return Err(LiteLlmChatError::ProviderError {
                status: status.as_u16(),
                body: response_body,
            });
        }

        Ok(LiteLlmChatResponse {
            status: status.as_u16(),
            body: response_body,
        })
    }

    pub async fn spawn_http(self) -> (String, JoinHandle<()>, oneshot::Sender<()>) {
        let app = Router::new()
            .route("/v1/chat/completions", post(chat_http_handler))
            .with_state(self.clone());

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind fake litellm");
        let addr = listener.local_addr().expect("local addr");
        let base_url = format!("http://{addr}");

        let (shutdown_tx, shutdown_rx) = oneshot::channel();
        let handle = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = shutdown_rx.await;
                })
                .await
                .expect("serve fake litellm");
        });

        (base_url, handle, shutdown_tx)
    }
}

async fn chat_http_handler(
    State(litellm): State<FakeLiteLlm>,
    body: Bytes,
) -> impl IntoResponse {
    let payload: Value =
        serde_json::from_slice(&body).unwrap_or_else(|_| json!({"error": "invalid json"}));
    let model_name = payload
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();

    match litellm.chat_completion(&model_name, payload).await {
        Ok(response) => (
            StatusCode::from_u16(response.status).unwrap_or(StatusCode::OK),
            Json(response.body),
        )
            .into_response(),
        Err(LiteLlmChatError::ModelNotFound) => (
            StatusCode::NOT_FOUND,
            Json(json!({"error": {"message": "model not found"}})),
        )
            .into_response(),
        Err(LiteLlmChatError::RouteFailed) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({"error": {"message": "mesh route unavailable"}})),
        )
            .into_response(),
        Err(LiteLlmChatError::ProviderUnreachable) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({"error": {"message": "provider unreachable"}})),
        )
            .into_response(),
        Err(LiteLlmChatError::ProviderError { status, body }) => (
            StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
            Json(body),
        )
            .into_response(),
    }
}

impl LiteLlmModelRegistrar for FakeLiteLlm {
    fn create_model(
        &self,
        payload: &LiteLlmModelPayload,
    ) -> Result<CreatedLiteLlmModel, LiteLlmClientError> {
        self.log.record(
            "POST",
            "/model/new",
            Some(serde_json::to_value(payload).expect("payload json")),
        );
        let mut next = self.state.next_id.lock().expect("lock");
        *next += 1;
        let litellm_model_id = format!("litellm-id-{next}");
        self.state
            .models
            .lock()
            .expect("lock")
            .insert(
                payload.model_name.clone(),
                RegisteredLiteLlmModel {
                    published_model_name: payload.model_name.clone(),
                    litellm_model_id: litellm_model_id.clone(),
                    api_base: payload.litellm_params.api_base.clone(),
                    upstream_model: payload.litellm_params.model.clone(),
                },
            );
        Ok(CreatedLiteLlmModel {
            published_model_name: payload.model_name.clone(),
            litellm_model_id: Some(litellm_model_id),
        })
    }
}

impl LiteLlmDeleter for FakeLiteLlm {
    fn delete_model(&self, target: LiteLlmDeleteTarget) -> Result<(), LiteLlmClientError> {
        self.log.record(
            "POST",
            "/model/delete",
            Some(json!({"target": format!("{target:?}")})),
        );
        let key = match target {
            LiteLlmDeleteTarget::PublishedModelName(name) => name,
            LiteLlmDeleteTarget::LiteLlmModelId(id) => {
                let models = self.state.models.lock().expect("lock");
                models
                    .values()
                    .find(|model| model.litellm_model_id == id)
                    .map(|model| model.published_model_name.clone())
                    .unwrap_or(id)
            }
        };
        self.state.models.lock().expect("lock").remove(&key);
        Ok(())
    }
}

impl ProviderHealthLiteLlm for FakeLiteLlm {
    fn create_model(
        &self,
        payload: &LiteLlmModelPayload,
    ) -> Result<CreatedLiteLlmModel, LiteLlmClientError> {
        LiteLlmModelRegistrar::create_model(self, payload)
    }
}

pub type SharedFakeLiteLlm = Arc<FakeLiteLlm>;

#[derive(Debug, Clone)]
pub struct LiteLlmChatResponse {
    pub status: u16,
    pub body: Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiteLlmChatError {
    ModelNotFound,
    RouteFailed,
    ProviderUnreachable,
    ProviderError { status: u16, body: Value },
}
