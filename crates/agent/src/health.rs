//! Backend health prober (PRD-004 IM-3).

use std::time::Duration;

use common::registration::BackendHealth;
use reqwest::Client;

pub struct HealthProber {
    client: Client,
}

impl Default for HealthProber {
    fn default() -> Self {
        Self::new()
    }
}

impl HealthProber {
    pub fn new() -> Self {
        Self {
            client: Client::builder()
                .timeout(Duration::from_secs(2))
                .build()
                .expect("reqwest client build"),
        }
    }

    /// names+ports of the configured backends → health per backend
    pub async fn probe_all(
        &self,
        backends: &[(String /*name*/, u16 /*loopback port*/)],
    ) -> Vec<BackendHealth> {
        let mut handles = Vec::with_capacity(backends.len());
        let mut names = Vec::with_capacity(backends.len());
        for (name, port) in backends {
            let name = name.clone();
            let port = *port;
            let client = self.client.clone();
            names.push(name.clone());
            let handle = tokio::spawn(async move {
                let url = format!("http://127.0.0.1:{port}/health");
                let healthy = match client.get(&url).send().await {
                    Ok(resp) => resp.status() == 200,
                    Err(_) => false,
                };
                BackendHealth { name, healthy }
            });
            handles.push(handle);
        }

        let mut results = Vec::with_capacity(handles.len());
        for (i, handle) in handles.into_iter().enumerate() {
            match handle.await {
                Ok(health) => results.push(health),
                Err(_) => results.push(BackendHealth {
                    name: names[i].clone(),
                    healthy: false,
                }),
            }
        }
        results
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{routing::get, Router};

    async fn spawn_server(app: Router, addr: &str) -> u16 {
        let listener = tokio::net::TcpListener::bind(addr).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        port
    }

    #[tokio::test]
    async fn test_200_healthy() {
        let app = Router::new().route(
            "/health",
            get(|| async { axum::http::StatusCode::OK }),
        );
        let port = spawn_server(app, "127.0.0.1:0").await;

        let prober = HealthProber::new();
        let results = prober
            .probe_all(&[("test-backend".to_string(), port)])
            .await;

        assert_eq!(results.len(), 1);
        assert_eq!(results[0].name, "test-backend");
        assert!(results[0].healthy);
    }

    #[tokio::test]
    async fn test_503_unhealthy() {
        let app = Router::new().route(
            "/health",
            get(|| async { axum::http::StatusCode::SERVICE_UNAVAILABLE }),
        );
        let port = spawn_server(app, "127.0.0.1:0").await;

        let prober = HealthProber::new();
        let results = prober
            .probe_all(&[("test-backend".to_string(), port)])
            .await;

        assert_eq!(results.len(), 1);
        assert_eq!(results[0].name, "test-backend");
        assert!(!results[0].healthy);
    }

    #[tokio::test]
    async fn test_connection_refused_unhealthy() {
        let prober = HealthProber::new();
        let results = prober
            .probe_all(&[("refused".to_string(), 19876)])
            .await;

        assert_eq!(results.len(), 1);
        assert_eq!(results[0].name, "refused");
        assert!(!results[0].healthy);
    }

    #[tokio::test]
    async fn test_timeout_unhealthy() {
        let app = Router::new().route(
            "/health",
            get(|| async {
                tokio::time::sleep(Duration::from_secs(5)).await;
                axum::http::StatusCode::OK
            }),
        );
        let port = spawn_server(app, "127.0.0.1:0").await;

        let prober = HealthProber::new();
        let start = tokio::time::Instant::now();
        let results = prober
            .probe_all(&[("slow".to_string(), port)])
            .await;
        let elapsed = start.elapsed();

        assert_eq!(results.len(), 1);
        assert_eq!(results[0].name, "slow");
        assert!(!results[0].healthy);
        assert!(
            elapsed < Duration::from_secs(4),
            "probe took {:?}, expected ~2s",
            elapsed
        );
    }

    #[tokio::test]
    async fn test_preserves_names_and_order() {
        let make_ok = || {
            Router::new().route(
                "/health",
                get(|| async { axum::http::StatusCode::OK }),
            )
        };
        let make_err = || {
            Router::new().route(
                "/health",
                get(|| async { axum::http::StatusCode::SERVICE_UNAVAILABLE }),
            )
        };
        let port1 = spawn_server(make_ok(), "127.0.0.1:0").await;
        let port2 = spawn_server(make_err(), "127.0.0.1:0").await;
        let port3 = spawn_server(make_ok(), "127.0.0.1:0").await;

        let prober = HealthProber::new();
        let results = prober
            .probe_all(&[
                ("alpha".to_string(), port1),
                ("beta".to_string(), port2),
                ("gamma".to_string(), port3),
            ])
            .await;

        assert_eq!(results.len(), 3);
        assert_eq!(results[0].name, "alpha");
        assert!(results[0].healthy);
        assert_eq!(results[1].name, "beta");
        assert!(!results[1].healthy);
        assert_eq!(results[2].name, "gamma");
        assert!(results[2].healthy);
    }
}
