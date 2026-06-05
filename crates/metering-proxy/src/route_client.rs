use std::sync::Mutex;

use async_trait::async_trait;
use common::route::RouteKey;
use reqwest::Client;
use thiserror::Error;

use crate::types::ServableRoute;

/// Errors from route client operations.
#[derive(Error, Debug)]
pub enum RouteClientError {
    #[error("request failed: {0}")]
    Request(#[from] reqwest::Error),

    #[error("failed to parse response: {0}")]
    Parse(#[from] serde_json::Error),

    #[error("server error: {status}")]
    ServerError { status: u16 },
}

/// Trait abstracting control-plane route fetching.
#[async_trait]
pub trait RouteClient: Send + Sync {
    /// Fetch all currently servable routes (`GET /routes`).
    async fn list_servable(&self) -> Result<Vec<ServableRoute>, RouteClientError>;

    /// Fetch a single servable route by key (`GET /routes/{c}/{h}/{b}`).
    /// Returns `Ok(None)` when the route is not found (404).
    async fn get_servable_one(&self, key: &RouteKey) -> Result<Option<ServableRoute>, RouteClientError>;
}

/// reqwest-backed implementation of [`RouteClient`].
pub struct ReqwestRouteClient {
    base_url: String,
    client: Client,
}

impl ReqwestRouteClient {
    pub fn new(base_url: impl Into<String>, client: Client) -> Self {
        Self {
            base_url: base_url.into(),
            client,
        }
    }

    fn list_url(&self) -> String {
        format!("{}/routes", self.base_url)
    }

    fn single_url(&self, key: &RouteKey) -> String {
        format!(
            "{}/routes/{}/{}/{}",
            self.base_url, key.contributor, key.host, key.backend
        )
    }
}

#[async_trait]
impl RouteClient for ReqwestRouteClient {
    async fn list_servable(&self) -> Result<Vec<ServableRoute>, RouteClientError> {
        let resp = self.client.get(self.list_url()).send().await?;
        let status = resp.status();
        let body = resp.bytes().await?;

        if !status.is_success() {
            return Err(RouteClientError::ServerError {
                status: status.as_u16(),
            });
        }

        let routes: Vec<ServableRoute> = serde_json::from_slice(&body)?;
        Ok(routes)
    }

    async fn get_servable_one(&self, key: &RouteKey) -> Result<Option<ServableRoute>, RouteClientError> {
        let resp = self.client.get(self.single_url(key)).send().await?;
        let status = resp.status();

        if status.is_client_error() && status.as_u16() == 404 {
            return Ok(None);
        }

        if !status.is_success() {
            return Err(RouteClientError::ServerError {
                status: status.as_u16(),
            });
        }

        let body = resp.bytes().await?;
        let route: ServableRoute = serde_json::from_slice(&body)?;
        Ok(Some(route))
    }
}

/// In-memory test double for [`RouteClient`].
pub struct FakeRouteClient {
    routes: Mutex<Vec<ServableRoute>>,
    failure: Mutex<Option<RouteClientError>>,
}

impl FakeRouteClient {
    pub fn new(routes: Vec<ServableRoute>) -> Self {
        Self {
            routes: Mutex::new(routes),
            failure: Mutex::new(None),
        }
    }

    pub fn set_routes(&self, routes: Vec<ServableRoute>) {
        *self.routes.lock().unwrap() = routes;
    }

    pub fn set_failure(&self, err: Option<RouteClientError>) {
        *self.failure.lock().unwrap() = err;
    }
}

#[async_trait]
impl RouteClient for FakeRouteClient {
    async fn list_servable(&self) -> Result<Vec<ServableRoute>, RouteClientError> {
        if let Some(err) = self.failure.lock().unwrap().take() {
            return Err(err);
        }
        Ok(self.routes.lock().unwrap().clone())
    }

    async fn get_servable_one(&self, key: &RouteKey) -> Result<Option<ServableRoute>, RouteClientError> {
        if let Some(err) = self.failure.lock().unwrap().take() {
            return Err(err);
        }
        let routes = self.routes.lock().unwrap();
        Ok(routes
            .iter()
            .find(|r| {
                r.contributor == key.contributor
                    && r.host == key.host
                    && r.name == key.backend
            })
            .cloned())
    }
}

#[cfg(test)]
mod tests {
    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    use axum::routing::get;
    use axum::Router;

    use super::*;

    fn make_test_router() -> Router {
        let route_json = serde_json::json!([{
            "contributor": "alice",
            "host": "gpu-01",
            "backend": "llamacpp-7b",
            "mesh_ip": "100.64.0.5",
            "mesh_port": 8081,
            "type": "llamacpp",
            "model": "qwen2.5-7b"
        }]);

        let routes_array = route_json.clone();

        Router::new()
            .route(
                "/routes",
                get(move || {
                    let json = routes_array.clone();
                    async move { axum::Json(json).into_response() }
                }),
            )
            .route(
                "/routes/{contributor}/{host}/{backend}",
                get(|axum::extract::Path((contributor, host, backend)): axum::extract::Path<(String, String, String)>| async move {
                    if contributor == "alice" && host == "gpu-01" && backend == "llamacpp-7b" {
                        axum::Json(route_json[0].clone()).into_response()
                    } else {
                        StatusCode::NOT_FOUND.into_response()
                    }
                }),
            )
    }

    async fn spawn_test_server(app: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        format!("http://{}", addr)
    }

    fn make_client(base_url: &str) -> ReqwestRouteClient {
        ReqwestRouteClient::new(base_url, Client::new())
    }

    #[tokio::test]
    async fn list_servable_returns_routes() {
        let app = make_test_router();
        let base = spawn_test_server(app).await;
        let client = make_client(&base);

        let routes = client.list_servable().await.unwrap();
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].contributor, "alice");
        assert_eq!(routes[0].host, "gpu-01");
        assert_eq!(routes[0].name, "llamacpp-7b");
    }

    #[tokio::test]
    async fn get_servable_one_existing_returns_some() {
        let app = make_test_router();
        let base = spawn_test_server(app).await;
        let client = make_client(&base);

        let key = RouteKey::new("alice", "gpu-01", "llamacpp-7b");
        let route = client.get_servable_one(&key).await.unwrap();
        assert!(route.is_some());
        let route = route.unwrap();
        assert_eq!(route.contributor, "alice");
        assert_eq!(route.name, "llamacpp-7b");
    }

    #[tokio::test]
    async fn get_servable_one_missing_returns_none() {
        let app = make_test_router();
        let base = spawn_test_server(app).await;
        let client = make_client(&base);

        let key = RouteKey::new("nobody", "nowhere", "nonexistent");
        let route = client.get_servable_one(&key).await.unwrap();
        assert!(route.is_none());
    }

    #[tokio::test]
    async fn server_error_returns_err() {
        let app = Router::new()
            .route(
                "/routes",
                get(|| async { StatusCode::INTERNAL_SERVER_ERROR.into_response() }),
            )
            .route(
                "/routes/{contributor}/{host}/{backend}",
                get(|_: axum::extract::Path<(String, String, String)>| async {
                    StatusCode::INTERNAL_SERVER_ERROR.into_response()
                }),
            );
        let base = spawn_test_server(app).await;
        let client = make_client(&base);

        let err = client.list_servable().await.unwrap_err();
        assert!(matches!(err, RouteClientError::ServerError { status: 500 }));

        let key = RouteKey::new("a", "b", "c");
        let err = client.get_servable_one(&key).await.unwrap_err();
        assert!(matches!(err, RouteClientError::ServerError { status: 500 }));
    }

    #[tokio::test]
    async fn fake_client_returns_configured_data() {
        let routes = vec![ServableRoute {
            contributor: "bob".to_string(),
            host: "gpu-02".to_string(),
            name: "vllm-70b".to_string(),
            mesh_ip: "100.64.0.10".to_string(),
            mesh_port: 9090,
            backend_type: "vllm".to_string(),
            model: "llama3-70b".to_string(),
        }];
        let client = FakeRouteClient::new(routes);

        let list = client.list_servable().await.unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].contributor, "bob");

        let key = RouteKey::new("bob", "gpu-02", "vllm-70b");
        let route = client.get_servable_one(&key).await.unwrap();
        assert!(route.is_some());
        assert_eq!(route.unwrap().model, "llama3-70b");

        let missing_key = RouteKey::new("nobody", "nowhere", "none");
        let route = client.get_servable_one(&missing_key).await.unwrap();
        assert!(route.is_none());
    }
}
