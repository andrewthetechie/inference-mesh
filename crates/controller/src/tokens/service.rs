//! Agent token lifecycle: create, revoke, and verify.

use std::fmt;

use common::NamingError;
use rusqlite::{params, Connection, Error as RusqliteError, OptionalExtension};

use crate::agents::{AgentRepo, AgentRepoError, AgentService, AgentServiceError};

use super::hash::{generate_plaintext_token, hash_token, has_token_prefix, verify_token_hash};

/// User-visible message when an active token already exists for the agent.
pub const ACTIVE_TOKEN_EXISTS_MESSAGE: &str =
    "an active agent token already exists for this agent; revoke it before creating a new one";

/// Plaintext token returned exactly once at creation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedAgentToken {
    pub token_id: i64,
    pub agent_id: i64,
    pub agent_name: String,
    pub plaintext_token: String,
    pub created_at: String,
}

/// Metadata for a revoked active token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevokedAgentToken {
    pub token_id: i64,
    pub agent_id: i64,
    pub agent_name: String,
    pub revoked_at: String,
}

/// Authenticated agent identity from a valid active token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedAgentToken {
    pub token_id: i64,
    pub agent_id: i64,
    pub agent_name: String,
}

/// Domain error for token create and revoke operations.
#[derive(Debug)]
pub enum TokenServiceError {
    Sqlite(RusqliteError),
    OperatorNotFound,
    InvalidAgentName(NamingError),
    AgentNameConflict,
    ActiveTokenExists,
    AgentNotFound,
    NoActiveToken,
}

impl fmt::Display for TokenServiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TokenServiceError::Sqlite(err) => write!(f, "database error: {err}"),
            TokenServiceError::OperatorNotFound => write!(f, "operator not found"),
            TokenServiceError::InvalidAgentName(err) => write!(f, "{err}"),
            TokenServiceError::AgentNameConflict => {
                write!(
                    f,
                    "agent name is already reserved; agent names are globally unique"
                )
            }
            TokenServiceError::ActiveTokenExists => write!(f, "{ACTIVE_TOKEN_EXISTS_MESSAGE}"),
            TokenServiceError::AgentNotFound => write!(f, "agent not found"),
            TokenServiceError::NoActiveToken => write!(f, "no active agent token for this agent"),
        }
    }
}

impl std::error::Error for TokenServiceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            TokenServiceError::Sqlite(err) => Some(err),
            TokenServiceError::InvalidAgentName(err) => Some(err),
            _ => None,
        }
    }
}

impl From<AgentServiceError> for TokenServiceError {
    fn from(err: AgentServiceError) -> Self {
        match err {
            AgentServiceError::Sqlite(err) => TokenServiceError::Sqlite(err),
            AgentServiceError::OperatorNotFound => TokenServiceError::OperatorNotFound,
            AgentServiceError::InvalidAgentName(err) => TokenServiceError::InvalidAgentName(err),
            AgentServiceError::AgentNameConflict => TokenServiceError::AgentNameConflict,
            AgentServiceError::AgentNameNotFound => TokenServiceError::AgentNotFound,
            AgentServiceError::AgentNameNotOwned => TokenServiceError::AgentNameConflict,
            AgentServiceError::LiteLlmDeleteFailed(_) => {
                TokenServiceError::Sqlite(RusqliteError::QueryReturnedNoRows)
            }
        }
    }
}

impl From<AgentRepoError> for TokenServiceError {
    fn from(err: AgentRepoError) -> Self {
        match err {
            AgentRepoError::Sqlite(err) => TokenServiceError::Sqlite(err),
            AgentRepoError::OperatorNotFound => TokenServiceError::OperatorNotFound,
            AgentRepoError::InvalidAgentName(err) => TokenServiceError::InvalidAgentName(err),
            AgentRepoError::AgentNameConflict => TokenServiceError::AgentNameConflict,
        }
    }
}

/// Error when verifying a plaintext agent token.
#[derive(Debug)]
pub enum TokenVerifyError {
    InvalidFormat,
    NotFound,
    Revoked,
    Sqlite(RusqliteError),
}

impl fmt::Display for TokenVerifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TokenVerifyError::InvalidFormat => write!(f, "invalid agent token format"),
            TokenVerifyError::NotFound => write!(f, "agent token not found"),
            TokenVerifyError::Revoked => write!(f, "agent token has been revoked"),
            TokenVerifyError::Sqlite(err) => write!(f, "database error: {err}"),
        }
    }
}

impl std::error::Error for TokenVerifyError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            TokenVerifyError::Sqlite(err) => Some(err),
            _ => None,
        }
    }
}

/// Agent token create, revoke, and verify operations.
pub struct TokenService<'conn> {
    conn: &'conn Connection,
    pepper: String,
}

impl<'conn> TokenService<'conn> {
    pub fn new(conn: &'conn Connection, pepper: impl Into<String>) -> Self {
        Self {
            conn,
            pepper: pepper.into(),
        }
    }

    /// Reserve the agent name and mint a new active token for the operator.
    pub fn create_token(
        &self,
        oidc_subject: &str,
        agent_name: &str,
    ) -> Result<CreatedAgentToken, TokenServiceError> {
        let reservation = AgentService::new(self.conn)
            .reserve(oidc_subject, agent_name)
            .map_err(TokenServiceError::from)?;

        if self.active_token_id(reservation.id)?.is_some() {
            return Err(TokenServiceError::ActiveTokenExists);
        }

        let plaintext_token = generate_plaintext_token();
        let token_hash = hash_token(&self.pepper, &plaintext_token);

        self.conn.execute(
            "INSERT INTO agent_tokens (agent_id, token_hash) VALUES (?1, ?2)",
            params![reservation.id, token_hash],
        )?;

        let token_id = self.conn.last_insert_rowid();
        let created_at: String = self
            .conn
            .query_row(
                "SELECT created_at FROM agent_tokens WHERE id = ?1",
                params![token_id],
                |row| row.get(0),
            )
            .map_err(TokenServiceError::Sqlite)?;

        Ok(CreatedAgentToken {
            token_id,
            agent_id: reservation.id,
            agent_name: reservation.agent_name,
            plaintext_token,
            created_at,
        })
    }

    /// Revoke the active token for an agent owned by `oidc_subject`.
    pub fn revoke_token(
        &self,
        oidc_subject: &str,
        agent_name: &str,
    ) -> Result<RevokedAgentToken, TokenServiceError> {
        let ownership = AgentRepo::new(self.conn)
            .fetch_by_agent_name(agent_name)?
            .ok_or(TokenServiceError::AgentNotFound)?;

        if ownership.oidc_subject != oidc_subject {
            return Err(TokenServiceError::AgentNotFound);
        }

        let token_id = self
            .active_token_id(ownership.agent_id)?
            .ok_or(TokenServiceError::NoActiveToken)?;

        let rows = self.conn.execute(
            "UPDATE agent_tokens
             SET revoked_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
             WHERE id = ?1 AND revoked_at IS NULL",
            params![token_id],
        )?;

        if rows == 0 {
            return Err(TokenServiceError::NoActiveToken);
        }

        let revoked_at: String = self
            .conn
            .query_row(
                "SELECT revoked_at FROM agent_tokens WHERE id = ?1",
                params![token_id],
                |row| row.get(0),
            )
            .map_err(TokenServiceError::Sqlite)?;

        Ok(RevokedAgentToken {
            token_id,
            agent_id: ownership.agent_id,
            agent_name: ownership.agent_name,
            revoked_at,
        })
    }

    /// Authenticate a plaintext token against active stored hashes.
    pub fn verify_token(
        &self,
        plaintext_token: &str,
    ) -> Result<VerifiedAgentToken, TokenVerifyError> {
        if !has_token_prefix(plaintext_token) {
            return Err(TokenVerifyError::InvalidFormat);
        }

        let digest = hash_token(&self.pepper, plaintext_token);

        let row = self
            .conn
            .query_row(
                "SELECT t.id, t.agent_id, a.agent_name, t.token_hash, t.revoked_at
                 FROM agent_tokens t
                 INNER JOIN agents a ON a.id = t.agent_id
                 WHERE t.token_hash = ?1",
                params![digest],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, Option<String>>(4)?,
                    ))
                },
            )
            .optional()
            .map_err(TokenVerifyError::Sqlite)?;

        let Some((token_id, agent_id, agent_name, stored_hash, revoked_at)) = row else {
            return Err(TokenVerifyError::NotFound);
        };

        if revoked_at.is_some() {
            return Err(TokenVerifyError::Revoked);
        }

        if !verify_token_hash(&self.pepper, plaintext_token, &stored_hash) {
            return Err(TokenVerifyError::NotFound);
        }

        Ok(VerifiedAgentToken {
            token_id,
            agent_id,
            agent_name,
        })
    }

    fn active_token_id(&self, agent_id: i64) -> Result<Option<i64>, TokenServiceError> {
        self.conn
            .query_row(
                "SELECT id FROM agent_tokens WHERE agent_id = ?1 AND revoked_at IS NULL",
                params![agent_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(TokenServiceError::Sqlite)
    }
}

impl From<RusqliteError> for TokenServiceError {
    fn from(err: RusqliteError) -> Self {
        TokenServiceError::Sqlite(err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TestDb;
    use rusqlite::params;

    fn service(db: &TestDb) -> TokenService<'_> {
        TokenService::new(db.connection(), "test-pepper")
    }

    fn count_rows(db: &TestDb, table: &str) -> i64 {
        db.connection()
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap_or_else(|_| panic!("count {table}"))
    }

    fn seed_provider(db: &TestDb, agent_id: i64, name: &str, mesh_port: i64) {
        db.connection()
            .execute(
                "INSERT INTO providers (
                    agent_id, name, base_url, litellm_adapter, assigned_mesh_port,
                    desired_active, runtime_status, health_status
                ) VALUES (?1, ?2, ?3, ?4, ?5, 1, 'inactive', 'unknown')",
                params![
                    agent_id,
                    name,
                    "http://10.0.0.2:11434",
                    "openai",
                    mesh_port
                ],
            )
            .expect("seed provider");
    }

    #[test]
    fn create_token_returns_prefixed_plaintext_once() {
        let db = TestDb::new();
        db.seed_operator("sub-alice", "Alice");

        let created = service(&db)
            .create_token("sub-alice", "alice-workstation")
            .expect("create");

        assert!(created.plaintext_token.starts_with(super::super::hash::TOKEN_PREFIX));
        assert!(created.token_id > 0);
        assert_eq!(created.agent_name, "alice-workstation");
        assert!(!created.created_at.is_empty());
    }

    #[test]
    fn create_token_does_not_persist_plaintext() {
        let db = TestDb::new();
        db.seed_operator("sub-alice", "Alice");

        let created = service(&db)
            .create_token("sub-alice", "alice-workstation")
            .expect("create");

        let stored_hash: String = db
            .connection()
            .query_row(
                "SELECT token_hash FROM agent_tokens WHERE id = ?1",
                params![created.token_id],
                |row| row.get(0),
            )
            .expect("stored hash");

        assert_ne!(stored_hash, created.plaintext_token);
        assert!(!stored_hash.contains(&created.plaintext_token));
        assert_eq!(
            stored_hash,
            hash_token("test-pepper", &created.plaintext_token)
        );
    }

    #[test]
    fn create_token_same_owner_active_token_exists() {
        let db = TestDb::new();
        db.seed_operator("sub-alice", "Alice");
        let tokens = service(&db);

        tokens
            .create_token("sub-alice", "alice-workstation")
            .expect("first create");

        let err = tokens
            .create_token("sub-alice", "alice-workstation")
            .expect_err("second create");

        assert!(matches!(err, TokenServiceError::ActiveTokenExists));
        let message = err.to_string();
        assert!(message.contains("revoke"));
        assert!(!message.contains("sub-alice"));
        assert_eq!(count_rows(&db, "agent_tokens"), 1);
    }

    #[test]
    fn create_token_propagates_cross_owner_conflict() {
        let db = TestDb::new();
        let alice_id = db.seed_operator("sub-alice", "Alice");
        db.seed_operator("sub-bob", "Bob");
        db.seed_agent("alice-workstation", alice_id);

        let err = service(&db)
            .create_token("sub-bob", "alice-workstation")
            .expect_err("cross-owner");

        assert!(matches!(err, TokenServiceError::AgentNameConflict));
        assert!(err.to_string().contains("globally unique"));
        assert!(!err.to_string().contains("sub-alice"));
        assert_eq!(count_rows(&db, "agent_tokens"), 0);
    }

    #[test]
    fn create_token_propagates_operator_not_found() {
        let db = TestDb::new();

        let err = service(&db)
            .create_token("missing-subject", "alice-workstation")
            .expect_err("missing operator");

        assert!(matches!(err, TokenServiceError::OperatorNotFound));
        assert_eq!(count_rows(&db, "agent_tokens"), 0);
    }

    #[test]
    fn verify_token_success_returns_bound_agent_name() {
        let db = TestDb::new();
        db.seed_operator("sub-alice", "Alice");
        let tokens = service(&db);

        let created = tokens
            .create_token("sub-alice", "alice-workstation")
            .expect("create");

        let verified = tokens
            .verify_token(&created.plaintext_token)
            .expect("verify");

        assert_eq!(verified.token_id, created.token_id);
        assert_eq!(verified.agent_id, created.agent_id);
        assert_eq!(verified.agent_name, "alice-workstation");
    }

    #[test]
    fn verify_token_unknown_fails() {
        let db = TestDb::new();
        let tokens = service(&db);

        let err = tokens
            .verify_token("llmr_agent_deadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef")
            .expect_err("unknown");

        assert!(matches!(err, TokenVerifyError::NotFound));
    }

    #[test]
    fn verify_token_revoked_fails() {
        let db = TestDb::new();
        db.seed_operator("sub-alice", "Alice");
        let tokens = service(&db);

        let created = tokens
            .create_token("sub-alice", "alice-workstation")
            .expect("create");

        tokens
            .revoke_token("sub-alice", "alice-workstation")
            .expect("revoke");

        let err = tokens
            .verify_token(&created.plaintext_token)
            .expect_err("revoked");

        assert!(matches!(err, TokenVerifyError::Revoked));
    }

    #[test]
    fn revoke_token_sets_revoked_at_and_preserves_agent_and_provider_rows() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let tokens = service(&db);

        let created = tokens
            .create_token("sub-alice", "alice-workstation")
            .expect("create");
        seed_provider(&db, created.agent_id, "ollama", 20_001);

        let revoked = tokens
            .revoke_token("sub-alice", "alice-workstation")
            .expect("revoke");

        assert_eq!(revoked.token_id, created.token_id);
        assert_eq!(revoked.agent_name, "alice-workstation");
        assert!(!revoked.revoked_at.is_empty());

        let revoked_at: Option<String> = db
            .connection()
            .query_row(
                "SELECT revoked_at FROM agent_tokens WHERE id = ?1",
                params![created.token_id],
                |row| row.get(0),
            )
            .expect("read revoked_at");
        assert!(revoked_at.is_some());

        assert_eq!(count_rows(&db, "agents"), 1);
        assert_eq!(count_rows(&db, "providers"), 1);
        assert_eq!(count_rows(&db, "agent_tokens"), 1);

        let (agent_operator, mesh_port): (i64, i64) = db
            .connection()
            .query_row(
                "SELECT operator_id, assigned_mesh_port FROM agents a
                 INNER JOIN providers p ON p.agent_id = a.id
                 WHERE a.id = ?1",
                params![created.agent_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("agent and provider intact");
        assert_eq!(agent_operator, operator_id);
        assert_eq!(mesh_port, 20_001);
    }

    #[test]
    fn revoke_token_wrong_owner_returns_agent_not_found() {
        let db = TestDb::new();
        let alice_id = db.seed_operator("sub-alice", "Alice");
        db.seed_operator("sub-bob", "Bob");
        db.seed_agent("alice-workstation", alice_id);
        let tokens = service(&db);

        tokens
            .create_token("sub-alice", "alice-workstation")
            .expect("alice token");

        let err = tokens
            .revoke_token("sub-bob", "alice-workstation")
            .expect_err("wrong owner");

        assert!(matches!(err, TokenServiceError::AgentNotFound));
        assert_eq!(count_rows(&db, "agent_tokens"), 1);

        let revoked_at: Option<String> = db
            .connection()
            .query_row(
                "SELECT revoked_at FROM agent_tokens WHERE agent_id = ?1",
                params![alice_id],
                |row| row.get(0),
            )
            .expect("still active");
        assert!(revoked_at.is_none());
    }

    #[test]
    fn create_after_revoke_allows_replacement_token() {
        let db = TestDb::new();
        db.seed_operator("sub-alice", "Alice");
        let tokens = service(&db);

        let first = tokens
            .create_token("sub-alice", "alice-workstation")
            .expect("first");
        tokens
            .revoke_token("sub-alice", "alice-workstation")
            .expect("revoke");

        let second = tokens
            .create_token("sub-alice", "alice-workstation")
            .expect("second");

        assert_ne!(first.plaintext_token, second.plaintext_token);
        assert_eq!(count_rows(&db, "agent_tokens"), 2);
        tokens
            .verify_token(&second.plaintext_token)
            .expect("new token active");
        assert!(matches!(
            tokens.verify_token(&first.plaintext_token),
            Err(TokenVerifyError::Revoked)
        ));
    }
}
