use std::io::Write;
use std::sync::Arc;

use sqlx::PgPool;

use crate::auth::TokenStore;
use crate::netbird::SetupKeyBroker;
use crate::state::AppState;

/// Returns the DATABASE_URL from the environment, or None if not set.
pub fn db_url() -> Option<String> {
    std::env::var("DATABASE_URL").ok()
}

/// Creates a connection pool to the test database.
/// Panics if DATABASE_URL is not set or connection fails.
pub async fn pool() -> PgPool {
    PgPool::connect(db_url().as_ref().expect("DATABASE_URL not set").as_str())
        .await
        .expect("connect")
}

/// Generates a unique contributor handle by appending a nanosecond timestamp.
pub fn unique_contributor(prefix: &str) -> String {
    format!("{}-{}", prefix, chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0))
}

/// Builder for constructing `AppState` in tests.
///
/// Supports per-test customization via builder methods.
/// If no token is set, creates an empty token store.
pub struct TestStateBuilder {
    pool: PgPool,
    token: Option<String>,
    handle: Option<String>,
    servable_ttl_secs: u64,
    broker: Option<Option<Arc<dyn SetupKeyBroker>>>,
}

impl TestStateBuilder {
    pub fn new(pool: PgPool) -> Self {
        Self {
            pool,
            token: None,
            handle: None,
            servable_ttl_secs: 30,
            broker: None,
        }
    }

    pub fn token(mut self, token: &str, handle: &str) -> Self {
        self.token = Some(token.to_string());
        self.handle = Some(handle.to_string());
        self
    }

    #[allow(dead_code)]
    pub fn servable_ttl_secs(mut self, secs: u64) -> Self {
        self.servable_ttl_secs = secs;
        self
    }

    pub fn broker(mut self, broker: Arc<dyn SetupKeyBroker>) -> Self {
        self.broker = Some(Some(broker));
        self
    }

    pub fn no_broker(mut self) -> Self {
        self.broker = Some(None);
        self
    }

    #[allow(dead_code)]
    pub fn pool(mut self, pool: PgPool) -> Self {
        self.pool = pool;
        self
    }

    pub fn build(self) -> AppState {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("tokens.toml");

        if let (Some(token), Some(handle)) = (&self.token, &self.handle) {
            let mut file = std::fs::File::create(&path).unwrap();
            writeln!(file, r#"[tokens]
"{}" = "{}"
"#, token, handle).unwrap();
        } else {
            std::fs::write(&path, "[tokens]\n").unwrap();
        }

        AppState {
            pool: self.pool,
            token_store: Arc::new(TokenStore::from_file(&path).unwrap()),
            servable_ttl_secs: self.servable_ttl_secs,
            broker: self.broker.unwrap_or_else(|| {
                Some(Arc::new(crate::netbird::FakeBroker::new("sk-fake".to_string())))
            }),
        }
    }
}

/// Convenience function to create an `AppState` with a single token mapping.
pub fn make_state(token: &str, handle: &str, pool: PgPool) -> AppState {
    TestStateBuilder::new(pool).token(token, handle).build()
}
