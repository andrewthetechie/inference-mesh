use std::sync::Arc;

use axum::extract::FromRef;
use sqlx::PgPool;

use crate::auth::TokenStore;
use crate::netbird::SetupKeyBroker;

#[derive(Clone)]
#[allow(dead_code)] // fields consumed by handlers in IM-12..IM-19
pub struct AppState {
    pub pool: PgPool,
    pub token_store: Arc<TokenStore>,
    pub servable_ttl_secs: u64,
    pub broker: Option<Arc<dyn SetupKeyBroker>>,
}

impl FromRef<AppState> for Arc<TokenStore> {
    fn from_ref(state: &AppState) -> Self {
        state.token_store.clone()
    }
}
