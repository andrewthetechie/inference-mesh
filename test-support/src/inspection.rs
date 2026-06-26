use std::sync::{Arc, Mutex};

use controller::open_and_migrate;
use rusqlite::{params, Connection};

/// Read-only inspection helpers over controller SQLite and fake service state.
pub struct SmokeInspection<'a> {
    conn: &'a Connection,
}

impl<'a> SmokeInspection<'a> {
    pub fn new(conn: &'a Connection) -> Self {
        Self { conn }
    }

    pub fn published_model_names(&self) -> Vec<String> {
        let mut stmt = self
            .conn
            .prepare("SELECT published_model_name FROM litellm_models ORDER BY published_model_name")
            .expect("prepare");
        stmt.query_map([], |row| row.get(0))
            .expect("query")
            .collect::<Result<Vec<_>, _>>()
            .expect("rows")
    }

    pub fn litellm_model_count(&self) -> i64 {
        self.conn
            .query_row("SELECT COUNT(*) FROM litellm_models", [], |row| row.get(0))
            .expect("count")
    }

    pub fn assigned_mesh_port(&self, agent_name: &str, provider_name: &str) -> Option<u16> {
        self.conn
            .query_row(
                "SELECT p.assigned_mesh_port
                 FROM providers p
                 INNER JOIN agents a ON a.id = p.agent_id
                 WHERE a.agent_name = ?1 AND p.name = ?2",
                params![agent_name, provider_name],
                |row| row.get::<_, i64>(0),
            )
            .ok()
            .map(|port| port as u16)
    }

    pub fn runtime_status(&self, agent_name: &str, provider_name: &str) -> Option<String> {
        self.conn
            .query_row(
                "SELECT p.runtime_status
                 FROM providers p
                 INNER JOIN agents a ON a.id = p.agent_id
                 WHERE a.agent_name = ?1 AND p.name = ?2",
                params![agent_name, provider_name],
                |row| row.get(0),
            )
            .ok()
    }

    pub fn desired_active(&self, agent_name: &str, provider_name: &str) -> Option<bool> {
        self.conn
            .query_row(
                "SELECT p.desired_active
                 FROM providers p
                 INNER JOIN agents a ON a.id = p.agent_id
                 WHERE a.agent_name = ?1 AND p.name = ?2",
                params![agent_name, provider_name],
                |row| row.get::<_, i64>(0),
            )
            .ok()
            .map(|value| value != 0)
    }

    pub fn last_heartbeat_at(&self, agent_name: &str) -> Option<String> {
        self.conn
            .query_row(
                "SELECT MAX(p.last_heartbeat_at)
                 FROM providers p
                 INNER JOIN agents a ON a.id = p.agent_id
                 WHERE a.agent_name = ?1",
                [agent_name],
                |row| row.get(0),
            )
            .ok()
            .flatten()
    }
}

/// Isolated migrated SQLite database for smoke scenarios.
pub struct SmokeDb {
    _temp_dir: tempfile::TempDir,
    path: std::path::PathBuf,
    conn: Connection,
}

impl Default for SmokeDb {
    fn default() -> Self {
        Self::new()
    }
}

impl SmokeDb {
    pub fn new() -> Self {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let path = temp_dir.path().join("controller.db");
        let conn = open_and_migrate(&path).expect("migrate");
        Self {
            _temp_dir: temp_dir,
            path,
            conn,
        }
    }

    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    pub fn shared_connection(&self) -> Arc<Mutex<Connection>> {
        Arc::new(Mutex::new(
            open_and_migrate(&self.path).expect("second handle"),
        ))
    }

    pub fn seed_operator(&self, oidc_subject: &str, display_name: &str) -> i64 {
        self.conn
            .execute(
                "INSERT INTO operators (oidc_subject, display_name) VALUES (?1, ?2)",
                params![oidc_subject, display_name],
            )
            .expect("seed operator");
        self.conn.last_insert_rowid()
    }

    pub fn seed_agent(&self, agent_name: &str, operator_id: i64) -> i64 {
        self.conn
            .execute(
                "INSERT INTO agents (agent_name, operator_id) VALUES (?1, ?2)",
                params![agent_name, operator_id],
            )
            .expect("seed agent");
        self.conn.last_insert_rowid()
    }

    pub fn seed_healthy_reconciliation(&self, now: &str) {
        self.conn
            .execute(
                "INSERT INTO reconciliation_state (status, last_success_at, updated_at)
                 VALUES ('healthy', ?1, ?1)",
                [now],
            )
            .expect("seed reconciliation");
    }
}
