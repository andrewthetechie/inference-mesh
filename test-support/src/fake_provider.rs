use std::sync::{Arc, Mutex};

use axum::{
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::http_log::SharedHttpCallLog;

#[derive(Debug, Clone)]
pub struct ProviderReceipt {
    pub method: String,
    pub path: String,
    pub body: Value,
    pub model: Option<String>,
}

#[derive(Debug, Default)]
struct ProviderState {
    receipts: Mutex<Vec<ProviderReceipt>>,
    healthy: Mutex<bool>,
}

/// Minimal fake inference Provider HTTP endpoint.
#[derive(Clone)]
pub struct FakeProvider {
    state: Arc<ProviderState>,
    log: SharedHttpCallLog,
}

impl FakeProvider {
    pub fn new(log: SharedHttpCallLog) -> Self {
        Self {
            state: Arc::new(ProviderState::default()),
            log,
        }
    }

    pub fn set_healthy(&self, healthy: bool) {
        *self.state.healthy.lock().expect("lock") = healthy;
    }

    pub fn is_healthy(&self) -> bool {
        *self.state.healthy.lock().expect("lock")
    }

    pub fn receipts(&self) -> Vec<ProviderReceipt> {
        self.state.receipts.lock().expect("lock").clone()
    }

    pub fn receipt_count(&self) -> usize {
        self.state.receipts.lock().expect("lock").len()
    }

    pub async fn spawn(self) -> (String, JoinHandle<()>, oneshot::Sender<()>) {
        let app = Router::new()
            .route("/health", get(health_handler))
            .route("/v1/chat/completions", post(chat_handler))
            .route("/v1/completions", post(chat_handler))
            .with_state(self);

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind fake provider");
        let addr = listener.local_addr().expect("local addr");
        let base_url = format!("http://{addr}");

        let (shutdown_tx, shutdown_rx) = oneshot::channel();
        let handle = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = shutdown_rx.await;
                })
                .await
                .expect("serve fake provider");
        });

        (base_url, handle, shutdown_tx)
    }
}

async fn health_handler(State(provider): State<FakeProvider>) -> impl IntoResponse {
    let healthy = *provider.state.healthy.lock().expect("lock");
    if healthy {
        (StatusCode::OK, Json(json!({"status":"ok"})))
    } else {
        (StatusCode::SERVICE_UNAVAILABLE, Json(json!({"status":"down"})))
    }
}

async fn chat_handler(
    State(provider): State<FakeProvider>,
    headers: HeaderMap,
    body: Bytes,
) -> impl IntoResponse {
    let payload: Value =
        serde_json::from_slice(&body).unwrap_or_else(|_| json!({"raw": "invalid"}));
    provider.log.record(
        "POST",
        "/v1/chat/completions",
        Some(payload.clone()),
    );
    let model = payload
        .get("model")
        .and_then(Value::as_str)
        .map(str::to_owned);
    provider.state.receipts.lock().expect("lock").push(ProviderReceipt {
        method: "POST".to_owned(),
        path: "/v1/chat/completions".to_owned(),
        body: payload.clone(),
        model: model.clone(),
    });

    let _authorization = headers.get("authorization");

    (
        StatusCode::OK,
        Json(json!({
            "id": "chatcmpl-smoke",
            "object": "chat.completion",
            "model": model,
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "smoke-ok"},
                "finish_reason": "stop"
            }]
        })),
    )
}

pub type SharedFakeProvider = Arc<FakeProvider>;
