use std::sync::Arc;

use sqlx::PgPool;

use crate::auth::TokenStore;

#[derive(Clone)]
#[allow(dead_code)] // fields consumed by handlers in IM-12..IM-19
pub struct AppState {
    pub pool: PgPool,
    pub token_store: Arc<TokenStore>,
}
