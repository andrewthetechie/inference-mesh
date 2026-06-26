//! Test harness: isolated SQLite databases and deterministic config fixtures.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use rusqlite::{params, Connection};

#[cfg(test)]
use rusqlite::Error as RusqliteError;

use crate::config::Config;
use crate::state::open_and_migrate;

/// Isolated migrated database for one test. Keeps its temp directory alive.
pub struct TestDb {
    _temp_dir: tempfile::TempDir,
    path: PathBuf,
    conn: Connection,
}

impl Default for TestDb {
    fn default() -> Self {
        Self::new()
    }
}

impl TestDb {
    /// Open a fresh SQLite file via production `open_and_migrate`.
    pub fn new() -> Self {
        let temp_dir = tempfile::tempdir().expect("create temp dir");
        let path = temp_dir.path().join("controller.db");
        let conn = open_and_migrate(&path).expect("open and migrate");
        assert_foreign_keys_on(&conn);
        Self {
            _temp_dir: temp_dir,
            path,
            conn,
        }
    }

    /// Filesystem path to the database file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Canonical filesystem path to the database file.
    pub fn canonical_path(&self) -> PathBuf {
        self.path
            .canonicalize()
            .unwrap_or_else(|_| self.path.clone())
    }

    /// Primary connection opened by `open_and_migrate`.
    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    pub fn connection_mut(&mut self) -> &mut Connection {
        &mut self.conn
    }

    /// Second connection to the same database (foreign keys enabled).
    pub fn open_second_handle(&self) -> Connection {
        let conn = open_and_migrate(&self.path).expect("open second handle");
        assert_foreign_keys_on(&conn);
        conn
    }

    pub fn seed_operator(&self, oidc_subject: &str, display_name: &str) -> i64 {
        seed_operator(self.connection(), oidc_subject, display_name)
    }

    pub fn seed_agent(&self, agent_name: &str, operator_id: i64) -> i64 {
        seed_agent(self.connection(), agent_name, operator_id)
    }
}

/// Insert an operator row and return its id.
pub fn seed_operator(conn: &Connection, oidc_subject: &str, display_name: &str) -> i64 {
    conn.execute(
        "INSERT INTO operators (oidc_subject, display_name) VALUES (?1, ?2)",
        params![oidc_subject, display_name],
    )
    .expect("seed operator");
    conn.last_insert_rowid()
}

/// Insert an agent row and return its id.
pub fn seed_agent(conn: &Connection, agent_name: &str, operator_id: i64) -> i64 {
    conn.execute(
        "INSERT INTO agents (agent_name, operator_id) VALUES (?1, ?2)",
        params![agent_name, operator_id],
    )
    .expect("seed agent");
    conn.last_insert_rowid()
}

/// Deterministic env map for tests (never reads or writes process environment).
pub fn test_env_map(sqlite_path: impl Into<String>) -> HashMap<String, String> {
    HashMap::from([
        (
            "CONTROLLER_SQLITE_PATH".to_owned(),
            sqlite_path.into(),
        ),
        (
            "CONTROLLER_PUBLIC_BIND_ADDR".to_owned(),
            "127.0.0.1:8443".to_owned(),
        ),
        (
            "CONTROLLER_MESH_BIND_ADDR".to_owned(),
            "127.0.0.1:9443".to_owned(),
        ),
        (
            "CONTROLLER_PUBLIC_BASE_URL".to_owned(),
            "https://controller.test.example".to_owned(),
        ),
        (
            "CONTROLLER_LITELLM_ADMIN_URL".to_owned(),
            "https://litellm.test.example".to_owned(),
        ),
        (
            "CONTROLLER_LITELLM_ADMIN_KEY".to_owned(),
            "test-litellm-key".to_owned(),
        ),
        (
            "CONTROLLER_NETBIRD_MANAGEMENT_URL".to_owned(),
            "https://netbird.test.example".to_owned(),
        ),
        (
            "CONTROLLER_NETBIRD_MANAGEMENT_TOKEN".to_owned(),
            "test-netbird-token".to_owned(),
        ),
        (
            "CONTROLLER_OIDC_ISSUER_URL".to_owned(),
            "https://auth.test.example/application/o/controller/".to_owned(),
        ),
        (
            "CONTROLLER_OIDC_CLIENT_ID".to_owned(),
            "test-client-id".to_owned(),
        ),
        (
            "CONTROLLER_OIDC_CLIENT_SECRET".to_owned(),
            "test-oidc-secret".to_owned(),
        ),
        (
            "CONTROLLER_OIDC_CALLBACK_URL".to_owned(),
            "https://controller.test.example/auth/callback".to_owned(),
        ),
        (
            "CONTROLLER_AGENT_TOKEN_PEPPER".to_owned(),
            "test-pepper".to_owned(),
        ),
        ("CONTROLLER_MESH_PORT_START".to_owned(), "21000".to_owned()),
        ("CONTROLLER_MESH_PORT_END".to_owned(), "21999".to_owned()),
        (
            "CONTROLLER_HEARTBEAT_INTERVAL_SECS".to_owned(),
            "30".to_owned(),
        ),
        (
            "CONTROLLER_OFFLINE_TIMEOUT_SECS".to_owned(),
            "120".to_owned(),
        ),
        (
            "CONTROLLER_MONITOR_INTERVAL_SECS".to_owned(),
            "15".to_owned(),
        ),
        (
            "CONTROLLER_GRACEFUL_DEREGISTRATION_TIMEOUT_SECS".to_owned(),
            "10".to_owned(),
        ),
    ])
}

/// Load a deterministic `Config` from an in-memory env map pointing at `db_path`.
pub fn test_config(db_path: impl AsRef<Path>) -> Config {
    let path = db_path.as_ref().to_string_lossy();
    Config::from_env_map(test_env_map(path.into_owned())).expect("test config should load")
}

fn assert_foreign_keys_on(conn: &Connection) {
    let enabled: i64 = conn
        .query_row("PRAGMA foreign_keys", [], |row| row.get(0))
        .expect("read foreign_keys pragma");
    assert_eq!(enabled, 1, "foreign keys must be ON");
}

#[cfg(test)]
fn count_rows(conn: &Connection, table: &str) -> i64 {
    conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| row.get(0))
        .unwrap_or_else(|_| panic!("count {table}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;

    #[test]
    fn independent_dbs_do_not_share_rows() {
        let db1 = TestDb::new();
        let db2 = TestDb::new();

        db1.seed_operator("sub-1", "Alice");

        assert_eq!(count_rows(db1.connection(), "operators"), 1);
        assert_eq!(count_rows(db2.connection(), "operators"), 0);
    }

    #[test]
    fn seeded_operator_and_agent_queryable_from_second_handle() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);

        let conn2 = db.open_second_handle();

        let (oidc_subject, display_name): (String, String) = conn2
            .query_row(
                "SELECT oidc_subject, display_name FROM operators WHERE id = ?1",
                [operator_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("operator visible on second handle");
        assert_eq!(oidc_subject, "sub-alice");
        assert_eq!(display_name, "Alice");

        let (agent_name, linked_operator): (String, i64) = conn2
            .query_row(
                "SELECT agent_name, operator_id FROM agents WHERE id = ?1",
                [agent_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("agent visible on second handle");
        assert_eq!(agent_name, "alice-workstation");
        assert_eq!(linked_operator, operator_id);
    }

    #[test]
    fn foreign_keys_enforced_on_primary_and_second_handles() {
        let db = TestDb::new();

        for conn in [db.connection(), &db.open_second_handle()] {
            let err = conn
                .execute(
                    "INSERT INTO agents (agent_name, operator_id) VALUES ('orphan', 9999)",
                    [],
                )
                .expect_err("invalid operator FK should fail");
            assert!(
                matches!(err, RusqliteError::SqliteFailure(_, Some(ref msg)) if msg.contains("FOREIGN KEY")),
                "unexpected error: {err}"
            );
        }
    }

    #[test]
    fn test_config_uses_in_memory_env_map_without_mutating_process_env() {
        let marker = "CONTROLLER_SQLITE_PATH";
        let before = env::var(marker).ok();

        let db = TestDb::new();
        let config = test_config(db.canonical_path());

        assert_eq!(before, env::var(marker).ok());
        assert_eq!(config.sqlite_path, db.canonical_path());
        assert_eq!(config.mesh_port_start, 21_000);
        assert_eq!(config.mesh_port_end, 21_999);
        assert_eq!(config.heartbeat_interval_secs, 30);
        assert_eq!(config.offline_timeout_secs, 120);
        assert_eq!(config.monitor_interval_secs, 15);
        assert_eq!(config.graceful_deregistration_timeout_secs, 10);
        assert_eq!(config.agent_token_pepper, "test-pepper");
    }
}
