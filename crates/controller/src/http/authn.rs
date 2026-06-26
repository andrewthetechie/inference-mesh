//! Shared HTTP bearer-token and operator-session authentication helpers.

use axum::http::{header::AUTHORIZATION, HeaderMap};
use rusqlite::Connection;

use crate::auth::{AuthStore, Clock, PollStatus};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BearerTokenError {
    MissingOrInvalid,
}

pub fn extract_bearer_token(headers: &HeaderMap) -> Result<String, BearerTokenError> {
    let value = headers
        .get(AUTHORIZATION)
        .ok_or(BearerTokenError::MissingOrInvalid)?;
    let auth = value
        .to_str()
        .map_err(|_| BearerTokenError::MissingOrInvalid)?;
    auth.strip_prefix("Bearer ")
        .filter(|token| !token.is_empty())
        .map(str::to_owned)
        .ok_or(BearerTokenError::MissingOrInvalid)
}

#[derive(Debug, PartialEq, Eq)]
pub enum OperatorSessionError {
    InvalidSession,
    Internal(String),
}

fn session_expired(
    conn: &Connection,
    polling_handle: &str,
    now: &str,
) -> Result<bool, OperatorSessionError> {
    conn.query_row(
        "SELECT julianday(expires_at) <= julianday(?1)
         FROM auth_sessions WHERE polling_handle = ?2",
        rusqlite::params![now, polling_handle],
        |row| row.get(0),
    )
    .map_err(|err| OperatorSessionError::Internal(err.to_string()))
}

pub fn resolve_operator_oidc_subject(
    conn: &Connection,
    clock: &dyn Clock,
    polling_handle: &str,
) -> Result<String, OperatorSessionError> {
    let now = clock
        .now(conn)
        .map_err(|err| OperatorSessionError::Internal(err.to_string()))?;
    let store = AuthStore::new(conn);

    match store.poll(polling_handle, &now) {
        PollStatus::Completed { operator_id } => {
            if session_expired(conn, polling_handle, &now)? {
                return Err(OperatorSessionError::InvalidSession);
            }
            let operator = store
                .fetch_operator_by_id(operator_id)
                .map_err(|_| OperatorSessionError::InvalidSession)?;
            Ok(operator.oidc_subject)
        }
        PollStatus::Pending | PollStatus::Failed | PollStatus::Expired | PollStatus::NotFound => {
            Err(OperatorSessionError::InvalidSession)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::AuthStore;
    use crate::testutil::TestDb;
    use crate::FixedClock;
    use axum::http::HeaderValue;

    const T0: &str = "2025-06-01T12:00:00.000000Z";
    const EXPIRED_NOW: &str = "2025-06-01T12:10:01.000000Z";

    fn header_map(authorization: Option<&str>) -> HeaderMap {
        let mut headers = HeaderMap::new();
        if let Some(value) = authorization {
            headers.insert(
                AUTHORIZATION,
                HeaderValue::from_str(value).expect("valid header value"),
            );
        }
        headers
    }

    #[test]
    fn extract_bearer_token_valid() {
        let headers = header_map(Some("Bearer abc123"));
        assert_eq!(
            extract_bearer_token(&headers),
            Ok("abc123".to_owned())
        );
    }

    #[test]
    fn extract_bearer_token_missing_authorization() {
        let headers = header_map(None);
        assert_eq!(
            extract_bearer_token(&headers),
            Err(BearerTokenError::MissingOrInvalid)
        );
    }

    #[test]
    fn extract_bearer_token_basic_scheme() {
        let headers = header_map(Some("Basic abc123"));
        assert_eq!(
            extract_bearer_token(&headers),
            Err(BearerTokenError::MissingOrInvalid)
        );
    }

    #[test]
    fn extract_bearer_token_empty_token() {
        let headers = header_map(Some("Bearer "));
        assert_eq!(
            extract_bearer_token(&headers),
            Err(BearerTokenError::MissingOrInvalid)
        );
    }

    fn complete_session(db: &TestDb, polling_handle: &str, oidc_subject: &str) {
        let store = AuthStore::new(db.connection());
        store
            .create_pending_session("alice", polling_handle, "state-1", "nonce-1", T0)
            .expect("create session");
        store
            .complete("state-1", oidc_subject, "Alice", T0)
            .expect("complete session");
    }

    #[test]
    fn resolve_operator_oidc_subject_completed() {
        let db = TestDb::new();
        complete_session(&db, "poll-alice", "sub-alice");
        let clock = FixedClock::new(T0);

        assert_eq!(
            resolve_operator_oidc_subject(db.connection(), &clock, "poll-alice"),
            Ok("sub-alice".to_owned())
        );
    }

    #[test]
    fn resolve_operator_oidc_subject_pending() {
        let db = TestDb::new();
        AuthStore::new(db.connection())
            .create_pending_session("alice", "poll-pending", "state-1", "nonce-1", T0)
            .expect("pending");
        let clock = FixedClock::new(T0);

        assert_eq!(
            resolve_operator_oidc_subject(db.connection(), &clock, "poll-pending"),
            Err(OperatorSessionError::InvalidSession)
        );
    }

    #[test]
    fn resolve_operator_oidc_subject_failed() {
        let db = TestDb::new();
        let store = AuthStore::new(db.connection());
        store
            .create_pending_session("alice", "poll-failed", "state-1", "nonce-1", T0)
            .expect("pending");
        store.mark_failed("state-1", T0).expect("mark failed");
        let clock = FixedClock::new(T0);

        assert_eq!(
            resolve_operator_oidc_subject(db.connection(), &clock, "poll-failed"),
            Err(OperatorSessionError::InvalidSession)
        );
    }

    #[test]
    fn resolve_operator_oidc_subject_expired_pending() {
        let db = TestDb::new();
        AuthStore::new(db.connection())
            .create_pending_session("alice", "poll-expired", "state-1", "nonce-1", T0)
            .expect("pending");
        let clock = FixedClock::new(EXPIRED_NOW);

        assert_eq!(
            resolve_operator_oidc_subject(db.connection(), &clock, "poll-expired"),
            Err(OperatorSessionError::InvalidSession)
        );
    }

    #[test]
    fn resolve_operator_oidc_subject_not_found() {
        let db = TestDb::new();
        let clock = FixedClock::new(T0);

        assert_eq!(
            resolve_operator_oidc_subject(db.connection(), &clock, "missing-handle"),
            Err(OperatorSessionError::InvalidSession)
        );
    }

    #[test]
    fn resolve_operator_oidc_subject_expired_completed() {
        let db = TestDb::new();
        complete_session(&db, "poll-alice", "sub-alice");
        let clock = FixedClock::new(EXPIRED_NOW);

        assert_eq!(
            resolve_operator_oidc_subject(db.connection(), &clock, "poll-alice"),
            Err(OperatorSessionError::InvalidSession)
        );
    }
}
