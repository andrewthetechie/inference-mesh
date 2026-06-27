//! SQLite repository for operators and OIDC auth sessions.

use std::fmt;

use rusqlite::{params, Connection, Error as RusqliteError, OptionalExtension};

/// Auth session lifetime from creation (seconds).
pub const AUTH_SESSION_TTL_SECS: i64 = 600;

const STATUS_PENDING: &str = "pending";
const STATUS_COMPLETED: &str = "completed";
const STATUS_FAILED: &str = "failed";

/// Stored auth session status (expired is derived at read time, not persisted).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoredSessionStatus {
    Pending,
    Completed,
    Failed,
}

/// Result of polling an auth session by its client handle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PollStatus {
    Pending,
    Completed {
        operator_id: i64,
        expires_at: String,
    },
    Failed,
    Expired,
    NotFound,
}

/// Operator row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Operator {
    pub id: i64,
    pub oidc_subject: String,
    pub display_name: String,
    pub created_at: String,
    pub updated_at: String,
}

/// Auth session row as stored in SQLite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthSession {
    pub id: i64,
    pub polling_handle: String,
    pub login_hint: String,
    pub oidc_state: String,
    pub oidc_nonce: String,
    pub expires_at: String,
    pub status: StoredSessionStatus,
    pub operator_id: Option<i64>,
    pub created_at: String,
    pub completed_at: Option<String>,
}

/// Repository error for auth session and operator operations.
#[derive(Debug)]
pub enum AuthStoreError {
    Sqlite(RusqliteError),
    SessionNotFound,
    SessionExpired,
    SessionFailed,
    SessionNotPending,
    OperatorNotFound,
    InvalidStatus(String),
}

impl fmt::Display for AuthStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AuthStoreError::Sqlite(err) => write!(f, "database error: {err}"),
            AuthStoreError::SessionNotFound => write!(f, "auth session not found"),
            AuthStoreError::SessionExpired => write!(f, "auth session expired"),
            AuthStoreError::SessionFailed => write!(f, "auth session failed"),
            AuthStoreError::SessionNotPending => {
                write!(f, "auth session is not pending")
            }
            AuthStoreError::OperatorNotFound => write!(f, "operator not found"),
            AuthStoreError::InvalidStatus(status) => {
                write!(f, "invalid auth session status: {status}")
            }
        }
    }
}

impl std::error::Error for AuthStoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            AuthStoreError::Sqlite(err) => Some(err),
            _ => None,
        }
    }
}

impl From<RusqliteError> for AuthStoreError {
    fn from(err: RusqliteError) -> Self {
        AuthStoreError::Sqlite(err)
    }
}

/// Auth session and operator persistence.
pub struct AuthStore<'conn> {
    conn: &'conn Connection,
}

impl<'conn> AuthStore<'conn> {
    pub fn new(conn: &'conn Connection) -> Self {
        Self { conn }
    }

    /// Current UTC timestamp in the same format SQLite migrations use.
    pub fn db_now(conn: &Connection) -> Result<String, AuthStoreError> {
        conn.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now')", [], |row| {
            row.get(0)
        })
        .map_err(AuthStoreError::from)
    }

    fn compute_expires_at(conn: &Connection, now: &str) -> Result<String, AuthStoreError> {
        conn.query_row(
            "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', datetime(?1, printf('+%d seconds', ?2)))",
            params![now, AUTH_SESSION_TTL_SECS],
            |row| row.get(0),
        )
        .map_err(AuthStoreError::from)
    }

    fn is_expired(conn: &Connection, expires_at: &str, now: &str) -> Result<bool, AuthStoreError> {
        conn.query_row(
            "SELECT julianday(?1) <= julianday(?2)",
            params![expires_at, now],
            |row| row.get(0),
        )
        .map_err(AuthStoreError::from)
    }

    fn map_session_row(row: &rusqlite::Row<'_>) -> Result<AuthSession, RusqliteError> {
        let status_raw: String = row.get(6)?;
        let status = match status_raw.as_str() {
            STATUS_PENDING => StoredSessionStatus::Pending,
            STATUS_COMPLETED => StoredSessionStatus::Completed,
            STATUS_FAILED => StoredSessionStatus::Failed,
            _ => StoredSessionStatus::Pending,
        };
        Ok(AuthSession {
            id: row.get(0)?,
            polling_handle: row.get(1)?,
            login_hint: row.get(2)?,
            oidc_state: row.get(3)?,
            oidc_nonce: row.get(4)?,
            expires_at: row.get(5)?,
            status,
            operator_id: row.get(7)?,
            created_at: row.get(8)?,
            completed_at: row.get(9)?,
        })
    }

    fn load_session_by_oidc_state(
        conn: &Connection,
        oidc_state: &str,
    ) -> Result<Option<AuthSession>, AuthStoreError> {
        conn.query_row(
            "SELECT id, polling_handle, login_hint, oidc_state, oidc_nonce, expires_at,
                    status, operator_id, created_at, completed_at
             FROM auth_sessions WHERE oidc_state = ?1",
            [oidc_state],
            Self::map_session_row,
        )
        .optional()
        .map_err(AuthStoreError::from)
    }

    fn load_session_by_polling_handle(
        conn: &Connection,
        polling_handle: &str,
    ) -> Result<Option<AuthSession>, AuthStoreError> {
        conn.query_row(
            "SELECT id, polling_handle, login_hint, oidc_state, oidc_nonce, expires_at,
                    status, operator_id, created_at, completed_at
             FROM auth_sessions WHERE polling_handle = ?1",
            [polling_handle],
            Self::map_session_row,
        )
        .optional()
        .map_err(AuthStoreError::from)
    }

    /// Create a pending auth session with a 600-second TTL from `now`.
    pub fn create_pending_session(
        &self,
        login_hint: &str,
        polling_handle: &str,
        oidc_state: &str,
        oidc_nonce: &str,
        now: &str,
    ) -> Result<AuthSession, AuthStoreError> {
        let expires_at = Self::compute_expires_at(self.conn, now)?;
        self.conn.execute(
            "INSERT INTO auth_sessions (
                polling_handle, login_hint, oidc_state, oidc_nonce, expires_at, status
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                polling_handle,
                login_hint,
                oidc_state,
                oidc_nonce,
                expires_at,
                STATUS_PENDING,
            ],
        )?;
        Self::load_session_by_oidc_state(self.conn, oidc_state)?
            .ok_or(AuthStoreError::SessionNotFound)
    }

    /// Fetch a session by OIDC state (callback path).
    pub fn fetch_by_oidc_state(&self, oidc_state: &str) -> Result<AuthSession, AuthStoreError> {
        Self::load_session_by_oidc_state(self.conn, oidc_state)?
            .ok_or(AuthStoreError::SessionNotFound)
    }

    /// Poll session status by client polling handle.
    pub fn poll(&self, polling_handle: &str, now: &str) -> PollStatus {
        match Self::load_session_by_polling_handle(self.conn, polling_handle) {
            Ok(Some(session)) => match session.status {
                StoredSessionStatus::Pending => {
                    match Self::is_expired(self.conn, &session.expires_at, now) {
                        Ok(true) => PollStatus::Expired,
                        Ok(false) => PollStatus::Pending,
                        Err(_) => PollStatus::NotFound,
                    }
                }
                StoredSessionStatus::Completed => PollStatus::Completed {
                    operator_id: session
                        .operator_id
                        .expect("completed session has operator_id"),
                    expires_at: session.expires_at,
                },
                StoredSessionStatus::Failed => PollStatus::Failed,
            },
            Ok(None) => PollStatus::NotFound,
            Err(_) => PollStatus::NotFound,
        }
    }

    /// Mark a pending session failed by OIDC state.
    pub fn mark_failed(&self, oidc_state: &str, now: &str) -> Result<(), AuthStoreError> {
        let session = Self::load_session_by_oidc_state(self.conn, oidc_state)?
            .ok_or(AuthStoreError::SessionNotFound)?;

        match session.status {
            StoredSessionStatus::Pending => {
                self.conn.execute(
                    "UPDATE auth_sessions
                     SET status = ?1, completed_at = ?2
                     WHERE oidc_state = ?3 AND status = ?4",
                    params![STATUS_FAILED, now, oidc_state, STATUS_PENDING],
                )?;
                Ok(())
            }
            StoredSessionStatus::Failed | StoredSessionStatus::Completed => {
                Err(AuthStoreError::SessionNotPending)
            }
        }
    }

    fn upsert_operator(
        conn: &Connection,
        oidc_subject: &str,
        display_name: &str,
        now: &str,
    ) -> Result<i64, AuthStoreError> {
        conn.execute(
            "INSERT INTO operators (oidc_subject, display_name, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?3)
             ON CONFLICT(oidc_subject) DO UPDATE SET
                display_name = excluded.display_name,
                updated_at = excluded.updated_at",
            params![oidc_subject, display_name, now],
        )?;
        let operator_id: i64 = conn.query_row(
            "SELECT id FROM operators WHERE oidc_subject = ?1",
            [oidc_subject],
            |row| row.get(0),
        )?;
        Ok(operator_id)
    }

    /// Complete a pending session: upsert operator and associate `operator_id`.
    ///
    /// Completing an already-completed session with the same `oidc_subject` is idempotent.
    pub fn complete(
        &self,
        oidc_state: &str,
        oidc_subject: &str,
        display_name: &str,
        now: &str,
    ) -> Result<(AuthSession, Operator), AuthStoreError> {
        let session = Self::load_session_by_oidc_state(self.conn, oidc_state)?
            .ok_or(AuthStoreError::SessionNotFound)?;

        match session.status {
            StoredSessionStatus::Completed => {
                let operator_id = session
                    .operator_id
                    .ok_or(AuthStoreError::OperatorNotFound)?;
                let operator = self.fetch_operator_by_id(operator_id)?;
                if operator.oidc_subject == oidc_subject {
                    return Ok((session, operator));
                }
                return Err(AuthStoreError::SessionNotPending);
            }
            StoredSessionStatus::Failed => return Err(AuthStoreError::SessionFailed),
            StoredSessionStatus::Pending => {
                if Self::is_expired(self.conn, &session.expires_at, now)? {
                    return Err(AuthStoreError::SessionExpired);
                }
            }
        }

        let tx = self.conn.unchecked_transaction()?;
        let operator_id = Self::upsert_operator(&tx, oidc_subject, display_name, now)?;
        let updated = tx.execute(
            "UPDATE auth_sessions
             SET status = ?1, operator_id = ?2, completed_at = ?3
             WHERE oidc_state = ?4 AND status = ?5",
            params![
                STATUS_COMPLETED,
                operator_id,
                now,
                oidc_state,
                STATUS_PENDING,
            ],
        )?;
        if updated == 0 {
            tx.rollback()?;
            let session = Self::load_session_by_oidc_state(self.conn, oidc_state)?
                .ok_or(AuthStoreError::SessionNotFound)?;
            return match session.status {
                StoredSessionStatus::Completed => {
                    let operator_id = session
                        .operator_id
                        .ok_or(AuthStoreError::OperatorNotFound)?;
                    let operator = self.fetch_operator_by_id(operator_id)?;
                    if operator.oidc_subject == oidc_subject {
                        Ok((session, operator))
                    } else {
                        Err(AuthStoreError::SessionNotPending)
                    }
                }
                StoredSessionStatus::Failed => Err(AuthStoreError::SessionFailed),
                StoredSessionStatus::Pending => Err(AuthStoreError::SessionExpired),
            };
        }
        tx.commit()?;

        let session = Self::load_session_by_oidc_state(self.conn, oidc_state)?
            .ok_or(AuthStoreError::SessionNotFound)?;
        let operator = self.fetch_operator_by_id(operator_id)?;
        Ok((session, operator))
    }

    /// Fetch an operator by internal id.
    pub fn fetch_operator_by_id(&self, id: i64) -> Result<Operator, AuthStoreError> {
        self.conn
            .query_row(
                "SELECT id, oidc_subject, display_name, created_at, updated_at
                 FROM operators WHERE id = ?1",
                [id],
                |row| {
                    Ok(Operator {
                        id: row.get(0)?,
                        oidc_subject: row.get(1)?,
                        display_name: row.get(2)?,
                        created_at: row.get(3)?,
                        updated_at: row.get(4)?,
                    })
                },
            )
            .map_err(|err| match err {
                RusqliteError::QueryReturnedNoRows => AuthStoreError::OperatorNotFound,
                other => AuthStoreError::from(other),
            })
    }

    /// Fetch an operator by Authentik OIDC subject.
    pub fn fetch_operator_by_oidc_subject(
        &self,
        oidc_subject: &str,
    ) -> Result<Operator, AuthStoreError> {
        self.conn
            .query_row(
                "SELECT id, oidc_subject, display_name, created_at, updated_at
                 FROM operators WHERE oidc_subject = ?1",
                [oidc_subject],
                |row| {
                    Ok(Operator {
                        id: row.get(0)?,
                        oidc_subject: row.get(1)?,
                        display_name: row.get(2)?,
                        created_at: row.get(3)?,
                        updated_at: row.get(4)?,
                    })
                },
            )
            .map_err(|err| match err {
                RusqliteError::QueryReturnedNoRows => AuthStoreError::OperatorNotFound,
                other => AuthStoreError::from(other),
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{Clock, FixedClock, SystemClock};
    use crate::testutil::TestDb;

    const T0: &str = "2025-06-01T12:00:00.000000Z";
    const T0_PLUS_599: &str = "2025-06-01T12:09:59.000000Z";
    const T0_PLUS_600: &str = "2025-06-01T12:10:00.000000Z";
    const T0_PLUS_601: &str = "2025-06-01T12:10:01.000000Z";

    fn store(db: &TestDb) -> AuthStore<'_> {
        AuthStore::new(db.connection())
    }

    #[test]
    fn create_pending_session_sets_ttl_and_status() {
        let db = TestDb::new();
        let store = store(&db);

        let session = store
            .create_pending_session("alice", "poll-1", "state-1", "nonce-1", T0)
            .expect("create session");

        assert_eq!(session.login_hint, "alice");
        assert_eq!(session.polling_handle, "poll-1");
        assert_eq!(session.oidc_state, "state-1");
        assert_eq!(session.oidc_nonce, "nonce-1");
        assert_eq!(session.status, StoredSessionStatus::Pending);
        assert!(session.operator_id.is_none());
        assert_eq!(session.expires_at, "2025-06-01T12:10:00.000Z");
        assert_eq!(store.poll("poll-1", T0), PollStatus::Pending);
    }

    #[test]
    fn poll_reports_expired_for_pending_past_expires_at() {
        let db = TestDb::new();
        let store = store(&db);
        store
            .create_pending_session("alice", "poll-1", "state-1", "nonce-1", T0)
            .expect("create");

        assert_eq!(store.poll("poll-1", T0_PLUS_599), PollStatus::Pending);
        assert_eq!(store.poll("poll-1", T0_PLUS_600), PollStatus::Expired);
        assert_eq!(store.poll("poll-1", T0_PLUS_601), PollStatus::Expired);
    }

    #[test]
    fn poll_not_found_for_unknown_handle() {
        let db = TestDb::new();
        let store = store(&db);
        assert_eq!(store.poll("missing", T0), PollStatus::NotFound);
    }

    #[test]
    fn complete_upserts_operator_and_marks_session_completed() {
        let db = TestDb::new();
        let store = store(&db);
        store
            .create_pending_session("alice", "poll-1", "state-1", "nonce-1", T0)
            .expect("create");

        let (session, operator) = store
            .complete("state-1", "sub-alice", "Alice Smith", T0_PLUS_599)
            .expect("complete");

        assert_eq!(session.status, StoredSessionStatus::Completed);
        assert_eq!(session.operator_id, Some(operator.id));
        assert_eq!(session.completed_at.as_deref(), Some(T0_PLUS_599));
        assert_eq!(operator.oidc_subject, "sub-alice");
        assert_eq!(operator.display_name, "Alice Smith");

        assert_eq!(
            store.poll("poll-1", T0_PLUS_599),
            PollStatus::Completed {
                operator_id: operator.id,
                expires_at: "2025-06-01T12:10:00.000Z".to_owned(),
            }
        );
    }

    #[test]
    fn complete_same_session_twice_same_subject_is_idempotent() {
        let db = TestDb::new();
        let store = store(&db);
        store
            .create_pending_session("alice", "poll-1", "state-1", "nonce-1", T0)
            .expect("create");

        let (session1, operator1) = store
            .complete("state-1", "sub-alice", "Alice Smith", T0)
            .expect("first complete");
        let (session2, operator2) = store
            .complete("state-1", "sub-alice", "Alice Smith", T0_PLUS_599)
            .expect("second complete");

        assert_eq!(session1.id, session2.id);
        assert_eq!(operator1.id, operator2.id);
    }

    #[test]
    fn complete_expired_pending_returns_session_expired() {
        let db = TestDb::new();
        let store = store(&db);
        store
            .create_pending_session("alice", "poll-1", "state-1", "nonce-1", T0)
            .expect("create");

        let err = store
            .complete("state-1", "sub-alice", "Alice", T0_PLUS_601)
            .expect_err("expired");
        assert!(matches!(err, AuthStoreError::SessionExpired));
    }

    #[test]
    fn complete_failed_session_returns_session_failed() {
        let db = TestDb::new();
        let store = store(&db);
        store
            .create_pending_session("alice", "poll-1", "state-1", "nonce-1", T0)
            .expect("create");
        store.mark_failed("state-1", T0).expect("mark failed");

        let err = store
            .complete("state-1", "sub-alice", "Alice", T0)
            .expect_err("failed");
        assert!(matches!(err, AuthStoreError::SessionFailed));
    }

    #[test]
    fn complete_unknown_session_returns_not_found() {
        let db = TestDb::new();
        let store = store(&db);
        let err = store
            .complete("missing", "sub-alice", "Alice", T0)
            .expect_err("missing");
        assert!(matches!(err, AuthStoreError::SessionNotFound));
    }

    #[test]
    fn mark_failed_only_from_pending() {
        let db = TestDb::new();
        let store = store(&db);
        store
            .create_pending_session("alice", "poll-1", "state-1", "nonce-1", T0)
            .expect("create");

        store.mark_failed("state-1", T0).expect("mark failed");
        assert_eq!(store.poll("poll-1", T0), PollStatus::Failed);

        let err = store
            .mark_failed("state-1", T0)
            .expect_err("already failed");
        assert!(matches!(err, AuthStoreError::SessionNotPending));

        store
            .create_pending_session("bob", "poll-2", "state-2", "nonce-2", T0)
            .expect("create second");
        store
            .complete("state-2", "sub-bob", "Bob", T0)
            .expect("complete");
        let err = store.mark_failed("state-2", T0).expect_err("completed");
        assert!(matches!(err, AuthStoreError::SessionNotPending));
    }

    #[test]
    fn operator_upsert_preserves_id_and_updates_display_name() {
        let db = TestDb::new();
        let store = store(&db);

        store
            .create_pending_session("alice", "poll-1", "state-1", "nonce-1", T0)
            .expect("create");
        let (_, op1) = store
            .complete("state-1", "sub-alice", "Alice v1", T0)
            .expect("complete");

        store
            .create_pending_session("alice", "poll-2", "state-2", "nonce-2", T0_PLUS_599)
            .expect("create second session");
        let (_, op2) = store
            .complete("state-2", "sub-alice", "Alice v2", T0_PLUS_599)
            .expect("complete again");

        assert_eq!(op1.id, op2.id);
        assert_eq!(op2.display_name, "Alice v2");
        assert_eq!(op2.updated_at, T0_PLUS_599);

        let fetched = store
            .fetch_operator_by_oidc_subject("sub-alice")
            .expect("fetch");
        assert_eq!(fetched.id, op1.id);
        assert_eq!(fetched.display_name, "Alice v2");
    }

    #[test]
    fn fetch_operator_not_found() {
        let db = TestDb::new();
        let store = store(&db);
        let err = store
            .fetch_operator_by_oidc_subject("missing")
            .expect_err("missing");
        assert!(matches!(err, AuthStoreError::OperatorNotFound));
    }

    #[test]
    fn session_visible_across_connections() {
        let db = TestDb::new();
        let store1 = store(&db);
        store1
            .create_pending_session("alice", "poll-1", "state-1", "nonce-1", T0)
            .expect("create on primary");

        let conn2 = db.open_second_handle();
        let store2 = AuthStore::new(&conn2);
        let fetched = store2
            .fetch_by_oidc_state("state-1")
            .expect("visible on second handle");
        assert_eq!(fetched.polling_handle, "poll-1");

        let (_, operator) = store2
            .complete("state-1", "sub-alice", "Alice", T0)
            .expect("complete on second handle");

        assert_eq!(
            store1.poll("poll-1", T0),
            PollStatus::Completed {
                operator_id: operator.id,
                expires_at: "2025-06-01T12:10:00.000Z".to_owned(),
            }
        );
    }

    #[test]
    fn system_clock_returns_timestamp() {
        let db = TestDb::new();
        let clock = SystemClock;
        let now = clock.now(db.connection()).expect("clock now");
        assert!(now.ends_with('Z'));
        assert!(now.contains('T'));
    }

    #[test]
    fn fixed_clock_for_tests() {
        let db = TestDb::new();
        let clock = FixedClock::new(T0);
        assert_eq!(clock.now(db.connection()).expect("fixed now"), T0);
    }
}
