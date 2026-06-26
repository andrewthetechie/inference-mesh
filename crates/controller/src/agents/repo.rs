//! SQLite repository for agent name reservations.

use std::fmt;

use common::validate_slug;
use common::NamingError;
use rusqlite::{params, Connection, Error as RusqliteError, OptionalExtension};

/// Reserved agent name row returned from [`AgentRepo::reserve`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentReservation {
    pub id: i64,
    pub agent_name: String,
    pub operator_id: i64,
    pub created_at: String,
}

/// LiteLLM model row linked to an agent (via provider → provider_model).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentLitellmModel {
    pub published_model_name: String,
    pub litellm_model_id: String,
}

/// Agent ownership with operator OIDC subject (fetch path).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentOwnership {
    pub agent_id: i64,
    pub agent_name: String,
    pub operator_id: i64,
    pub oidc_subject: String,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AgentRow {
    id: i64,
    agent_name: String,
    operator_id: i64,
    created_at: String,
}

/// Repository error for agent name reservation operations.
#[derive(Debug)]
pub enum AgentRepoError {
    Sqlite(RusqliteError),
    OperatorNotFound,
    InvalidAgentName(NamingError),
    AgentNameConflict,
}

impl fmt::Display for AgentRepoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AgentRepoError::Sqlite(err) => write!(f, "database error: {err}"),
            AgentRepoError::OperatorNotFound => write!(f, "operator not found"),
            AgentRepoError::InvalidAgentName(err) => write!(f, "{err}"),
            AgentRepoError::AgentNameConflict => {
                write!(f, "agent name is reserved by another operator")
            }
        }
    }
}

impl std::error::Error for AgentRepoError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            AgentRepoError::Sqlite(err) => Some(err),
            AgentRepoError::InvalidAgentName(err) => Some(err),
            _ => None,
        }
    }
}

impl From<RusqliteError> for AgentRepoError {
    fn from(err: RusqliteError) -> Self {
        AgentRepoError::Sqlite(err)
    }
}

/// Agent name ownership persistence.
pub struct AgentRepo<'conn> {
    conn: &'conn Connection,
}

impl<'conn> AgentRepo<'conn> {
    pub fn new(conn: &'conn Connection) -> Self {
        Self { conn }
    }

    pub fn connection(&self) -> &'conn Connection {
        self.conn
    }

    fn load_agent_by_name(&self, agent_name: &str) -> Result<Option<AgentRow>, AgentRepoError> {
        self.conn
            .query_row(
                "SELECT id, agent_name, operator_id, created_at
                 FROM agents WHERE agent_name = ?1",
                [agent_name],
                |row| {
                    Ok(AgentRow {
                        id: row.get(0)?,
                        agent_name: row.get(1)?,
                        operator_id: row.get(2)?,
                        created_at: row.get(3)?,
                    })
                },
            )
            .optional()
            .map_err(AgentRepoError::from)
    }

    fn resolve_operator_id(&self, oidc_subject: &str) -> Result<i64, AgentRepoError> {
        self.conn
            .query_row(
                "SELECT id FROM operators WHERE oidc_subject = ?1",
                [oidc_subject],
                |row| row.get(0),
            )
            .map_err(|err| match err {
                RusqliteError::QueryReturnedNoRows => AgentRepoError::OperatorNotFound,
                other => AgentRepoError::from(other),
            })
    }

    fn row_to_reservation(row: AgentRow) -> AgentReservation {
        AgentReservation {
            id: row.id,
            agent_name: row.agent_name,
            operator_id: row.operator_id,
            created_at: row.created_at,
        }
    }

    /// Reserve an agent name for the operator identified by `oidc_subject`.
    ///
    /// Returns the existing reservation when the same operator reserves the same name again.
    pub fn reserve(
        &self,
        oidc_subject: &str,
        agent_name: &str,
    ) -> Result<AgentReservation, AgentRepoError> {
        validate_slug("agent_name", agent_name)
            .map_err(AgentRepoError::InvalidAgentName)?;

        let operator_id = self.resolve_operator_id(oidc_subject)?;

        if let Some(existing) = self.load_agent_by_name(agent_name)? {
            if existing.operator_id == operator_id {
                return Ok(Self::row_to_reservation(existing));
            }
            return Err(AgentRepoError::AgentNameConflict);
        }

        self.conn.execute(
            "INSERT INTO agents (agent_name, operator_id) VALUES (?1, ?2)",
            params![agent_name, operator_id],
        )?;

        self.load_agent_by_name(agent_name)?
            .map(Self::row_to_reservation)
            .ok_or_else(|| {
                AgentRepoError::Sqlite(RusqliteError::QueryReturnedNoRows)
            })
    }

    /// List LiteLLM model identifiers for active or unavailable providers on `agent_id`.
    ///
    /// Used by graceful deregister to remove currently published models.
    pub fn list_deregister_litellm_models_for_agent(
        &self,
        agent_id: i64,
    ) -> Result<Vec<AgentLitellmModel>, AgentRepoError> {
        let mut stmt = self.conn.prepare(
            "SELECT lm.published_model_name, lm.litellm_model_id
             FROM litellm_models lm
             INNER JOIN provider_models pm ON pm.id = lm.provider_model_id
             INNER JOIN providers p ON p.id = pm.provider_id
             WHERE p.agent_id = ?1
               AND p.runtime_status IN ('active', 'unavailable')
             ORDER BY lm.id",
        )?;

        let rows = stmt
            .query_map([agent_id], |row| {
                Ok(AgentLitellmModel {
                    published_model_name: row.get(0)?,
                    litellm_model_id: row.get(1)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        Ok(rows)
    }

    /// List LiteLLM model identifiers registered for `agent_id`.
    pub fn list_litellm_models_for_agent(
        &self,
        agent_id: i64,
    ) -> Result<Vec<AgentLitellmModel>, AgentRepoError> {
        let mut stmt = self.conn.prepare(
            "SELECT lm.published_model_name, lm.litellm_model_id
             FROM litellm_models lm
             INNER JOIN provider_models pm ON pm.id = lm.provider_model_id
             INNER JOIN providers p ON p.id = pm.provider_id
             WHERE p.agent_id = ?1
             ORDER BY lm.id",
        )?;

        let rows = stmt
            .query_map([agent_id], |row| {
                Ok(AgentLitellmModel {
                    published_model_name: row.get(0)?,
                    litellm_model_id: row.get(1)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        Ok(rows)
    }

    /// Delete an agent row. Dependent rows cascade via foreign keys.
    pub fn delete_agent(&self, agent_id: i64) -> Result<(), AgentRepoError> {
        let changed = self
            .conn
            .execute("DELETE FROM agents WHERE id = ?1", [agent_id])?;
        if changed == 0 {
            return Err(AgentRepoError::Sqlite(RusqliteError::QueryReturnedNoRows));
        }
        Ok(())
    }

    /// Fetch ownership for an agent name, including the operator OIDC subject.
    pub fn fetch_by_agent_name(
        &self,
        agent_name: &str,
    ) -> Result<Option<AgentOwnership>, AgentRepoError> {
        self.conn
            .query_row(
                "SELECT a.id, a.agent_name, a.operator_id, o.oidc_subject, a.created_at
                 FROM agents a
                 INNER JOIN operators o ON o.id = a.operator_id
                 WHERE a.agent_name = ?1",
                [agent_name],
                |row| {
                    Ok(AgentOwnership {
                        agent_id: row.get(0)?,
                        agent_name: row.get(1)?,
                        operator_id: row.get(2)?,
                        oidc_subject: row.get(3)?,
                        created_at: row.get(4)?,
                    })
                },
            )
            .optional()
            .map_err(AgentRepoError::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TestDb;

    fn repo(db: &TestDb) -> AgentRepo<'_> {
        AgentRepo::new(db.connection())
    }

    #[test]
    fn reserve_inserts_new_agent_name() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");

        let reservation = repo(&db)
            .reserve("sub-alice", "alice-workstation")
            .expect("reserve");

        assert_eq!(reservation.agent_name, "alice-workstation");
        assert_eq!(reservation.operator_id, operator_id);
        assert!(!reservation.created_at.is_empty());

        let ownership = repo(&db)
            .fetch_by_agent_name("alice-workstation")
            .expect("fetch")
            .expect("exists");
        assert_eq!(ownership.agent_id, reservation.id);
        assert_eq!(ownership.oidc_subject, "sub-alice");
    }

    #[test]
    fn reserve_same_owner_is_idempotent() {
        let db = TestDb::new();
        db.seed_operator("sub-alice", "Alice");
        let agents = repo(&db);

        let first = agents
            .reserve("sub-alice", "alice-workstation")
            .expect("first reserve");
        let second = agents
            .reserve("sub-alice", "alice-workstation")
            .expect("second reserve");

        assert_eq!(first.id, second.id);
        assert_eq!(first.created_at, second.created_at);
        assert_eq!(first.operator_id, second.operator_id);

        let count: i64 = db
            .connection()
            .query_row("SELECT COUNT(*) FROM agents", [], |row| row.get(0))
            .expect("count");
        assert_eq!(count, 1);
    }

    #[test]
    fn reserve_different_owner_returns_conflict_without_mutation() {
        let db = TestDb::new();
        let alice_id = db.seed_operator("sub-alice", "Alice");
        db.seed_operator("sub-bob", "Bob");
        db.seed_agent("alice-workstation", alice_id);

        let ownership_before = repo(&db)
            .fetch_by_agent_name("alice-workstation")
            .expect("fetch")
            .expect("exists");
        assert_eq!(ownership_before.operator_id, alice_id);

        let err = repo(&db)
            .reserve("sub-bob", "alice-workstation")
            .expect_err("conflict");
        assert!(matches!(err, AgentRepoError::AgentNameConflict));

        let ownership_after = repo(&db)
            .fetch_by_agent_name("alice-workstation")
            .expect("fetch")
            .expect("exists");
        assert_eq!(ownership_after, ownership_before);

        let count: i64 = db
            .connection()
            .query_row("SELECT COUNT(*) FROM agents", [], |row| row.get(0))
            .expect("count");
        assert_eq!(count, 1);
    }

    #[test]
    fn reserve_unknown_operator_returns_not_found() {
        let db = TestDb::new();
        let err = repo(&db)
            .reserve("missing-subject", "alice-workstation")
            .expect_err("missing operator");
        assert!(matches!(err, AgentRepoError::OperatorNotFound));
    }

    #[test]
    fn reserve_invalid_agent_name_returns_validation_error() {
        let db = TestDb::new();
        db.seed_operator("sub-alice", "Alice");

        let err = repo(&db)
            .reserve("sub-alice", "Alice_Workstation")
            .expect_err("invalid slug");
        assert!(matches!(err, AgentRepoError::InvalidAgentName(_)));
        assert!(err.to_string().contains("agent_name"));
    }

    #[test]
    fn fetch_by_agent_name_returns_none_when_missing() {
        let db = TestDb::new();
        assert_eq!(
            repo(&db)
                .fetch_by_agent_name("missing")
                .expect("fetch"),
            None
        );
    }

    #[test]
    fn reservation_visible_across_connections() {
        let db = TestDb::new();
        db.seed_operator("sub-alice", "Alice");

        let reservation = repo(&db)
            .reserve("sub-alice", "alice-workstation")
            .expect("reserve on primary");

        let conn2 = db.open_second_handle();
        let repo2 = AgentRepo::new(&conn2);
        let ownership = repo2
            .fetch_by_agent_name("alice-workstation")
            .expect("fetch on second handle")
            .expect("visible");
        assert_eq!(ownership.agent_id, reservation.id);
        assert_eq!(ownership.oidc_subject, "sub-alice");

        let idempotent = repo2
            .reserve("sub-alice", "alice-workstation")
            .expect("idempotent on second handle");
        assert_eq!(idempotent.id, reservation.id);
    }
}
