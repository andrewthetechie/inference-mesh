//! Operator and OIDC auth session persistence.

mod oidc;
mod store;

pub use oidc::{
    build_authorization_url, AuthentikCodeExchanger, AuthentikIdTokenVerifier, CodeExchanger,
    IdTokenClaims, IdTokenVerifier, OidcError, SystemTokenGenerator, TokenGenerator, TokenResponse,
};
pub use store::{
    AuthSession, AuthStore, AuthStoreError, Operator, PollStatus, StoredSessionStatus,
    AUTH_SESSION_TTL_SECS,
};

use rusqlite::Connection;

/// Supplies the current time as an RFC 3339 UTC string matching SQLite `strftime` output.
pub trait Clock: Send + Sync {
    fn now(&self, conn: &Connection) -> Result<String, AuthStoreError>;
}

/// Wall-clock time from the database connection.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self, conn: &Connection) -> Result<String, AuthStoreError> {
        AuthStore::db_now(conn)
    }
}

/// Fixed timestamp for deterministic tests.
#[derive(Debug, Clone)]
pub struct FixedClock {
    pub now: String,
}

impl FixedClock {
    pub fn new(now: impl Into<String>) -> Self {
        Self { now: now.into() }
    }
}

impl Clock for FixedClock {
    fn now(&self, _conn: &Connection) -> Result<String, AuthStoreError> {
        Ok(self.now.clone())
    }
}
