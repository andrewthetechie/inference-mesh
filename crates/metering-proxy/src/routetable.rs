use std::collections::HashMap;
use std::sync::Arc;

use common::route::RouteKey;
use tokio::sync::RwLock;
use tracing;

use crate::route_client::RouteClient;
use crate::types::ServableRoute;

/// In-memory route table backed by `Arc<RwLock<HashMap<RouteKey, ServableRoute>>>`.
///
/// Serves routes from the cached table. On cache miss, performs an on-demand
/// single-key lookup via the configured [`RouteClient`].
#[derive(Clone)]
pub struct RouteTable {
    table: Arc<RwLock<HashMap<RouteKey, ServableRoute>>>,
    client: Arc<dyn RouteClient>,
}

impl RouteTable {
    pub fn new(client: Arc<dyn RouteClient>) -> Self {
        Self {
            table: Arc::new(RwLock::new(HashMap::new())),
            client,
        }
    }

    /// Look up a route by key. On cache miss, performs an on-demand lookup
    /// via the control-plane client before returning.
    pub async fn get(&self, key: &RouteKey) -> Option<ServableRoute> {
        let table = self.table.read().await;
        if let Some(route) = table.get(key) {
            return Some(route.clone());
        }
        drop(table);

        match self.client.get_servable_one(key).await {
            Ok(Some(route)) => {
                self.table.write().await.insert(key.clone(), route.clone());
                Some(route)
            }
            Ok(None) => None,
            Err(e) => {
                tracing::warn!(error = %e, key = %key, "on-demand route lookup failed");
                None
            }
        }
    }

    /// Replace the entire table with the given routes. Called by the poll task.
    pub async fn replace(&self, routes: Vec<ServableRoute>) {
        let mut table = self.table.write().await;
        *table = routes
            .into_iter()
            .map(|r| {
                (
                    RouteKey::new(&r.contributor, &r.host, &r.name),
                    r,
                )
            })
            .collect();
    }

    /// Internal: set the table directly (for tests).
    #[cfg(test)]
    pub async fn set_for_test(&self, routes: Vec<ServableRoute>) {
        self.replace(routes).await;
    }
}

/// Spawn a background task that polls `GET /routes` at the given interval
/// and replaces the entire [`RouteTable`] on success.
///
/// On poll failure, logs a warning and serves stale data (never evicts).
pub fn spawn_route_poller(
    table: RouteTable,
    interval_secs: u64,
) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(tokio::time::Duration::from_secs(interval_secs));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        loop {
            interval.tick().await;
            match table.client.list_servable().await {
                Ok(routes) => {
                    table.replace(routes).await;
                }
                Err(e) => {
                    tracing::warn!(error = %e, "route poll failed; serving stale data");
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::route_client::FakeRouteClient;
    use crate::route_client::RouteClientError;

    fn sample_route() -> ServableRoute {
        ServableRoute {
            contributor: "alice".to_string(),
            host: "gpu-01".to_string(),
            name: "llamacpp-7b".to_string(),
            mesh_ip: "100.64.0.5".to_string(),
            mesh_port: 8081,
            backend_type: "llamacpp".to_string(),
            model: "qwen2.5-7b".to_string(),
        }
    }

    fn sample_key() -> RouteKey {
        RouteKey::new("alice", "gpu-01", "llamacpp-7b")
    }

    fn make_table(routes: Vec<ServableRoute>) -> RouteTable {
        let client = Arc::new(FakeRouteClient::new(routes));
        RouteTable::new(client)
    }

    #[tokio::test]
    async fn get_returns_route_after_poll() {
        let routes = vec![sample_route()];
        let table = make_table(routes.clone());
        table.set_for_test(routes).await;

        let route = table.get(&sample_key()).await;
        assert!(route.is_some());
        assert_eq!(route.unwrap().model, "qwen2.5-7b");
    }

    #[tokio::test]
    async fn get_missing_key_triggers_on_demand_lookup() {
        let route = sample_route();
        let client = Arc::new(FakeRouteClient::new(vec![route.clone()]));
        let table = RouteTable::new(client);

        let found = table.get(&sample_key()).await;
        assert!(found.is_some());
        assert_eq!(found.unwrap().model, "qwen2.5-7b");
    }

    #[tokio::test]
    async fn get_truly_absent_key_returns_none() {
        let table = make_table(vec![]);
        let missing = RouteKey::new("nobody", "nowhere", "nonexistent");
        let result = table.get(&missing).await;
        assert!(result.is_none());
    }

    #[tokio::test]
    async fn poll_failure_retains_stale_data() {
        let route = sample_route();
        let fake_client = Arc::new(FakeRouteClient::new(vec![route.clone()]));
        let client_trait: Arc<dyn RouteClient> = fake_client.clone();
        let table = RouteTable::new(client_trait);
        table.set_for_test(vec![route.clone()]).await;

        // Inject failure into the client
        fake_client.set_failure(Some(RouteClientError::ServerError { status: 500 }));

        // Simulate one poll tick (matching spawn_route_poller behavior)
        match fake_client.list_servable().await {
            Ok(routes) => {
                table.replace(routes).await;
            }
            Err(e) => {
                tracing::warn!(error = %e, "route poll failed; serving stale data");
            }
        }

        // Stale data should still be served
        let stale = table.get(&sample_key()).await;
        assert!(stale.is_some());
        assert_eq!(stale.unwrap().model, "qwen2.5-7b");
    }

    #[tokio::test]
    async fn successful_poll_replaces_all_entries() {
        let route = sample_route();
        let client = Arc::new(FakeRouteClient::new(vec![route.clone()]));
        let client_trait: Arc<dyn RouteClient> = client.clone();
        let table = RouteTable::new(client_trait);
        table.set_for_test(vec![route.clone()]).await;

        assert!(table.get(&sample_key()).await.is_some());

        let new_route = ServableRoute {
            contributor: "bob".to_string(),
            host: "gpu-02".to_string(),
            name: "vllm-70b".to_string(),
            mesh_ip: "100.64.0.10".to_string(),
            mesh_port: 9090,
            backend_type: "vllm".to_string(),
            model: "llama3-70b".to_string(),
        };
        client.set_routes(vec![new_route]);
        table.replace(client.list_servable().await.unwrap()).await;

        assert!(table.get(&sample_key()).await.is_none());
        let new_key = RouteKey::new("bob", "gpu-02", "vllm-70b");
        assert!(table.get(&new_key).await.is_some());
    }
}
