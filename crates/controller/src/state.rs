//! SQLite persistence: open database, enable foreign keys, apply migrations.

use std::fmt;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, Error as RusqliteError};

const MIGRATIONS_DIR: &str = "migrations";

/// Error opening or migrating the controller database.
#[derive(Debug)]
pub enum StateError {
    Io(std::io::Error),
    Sqlite(RusqliteError),
    Migration { version: String, source: RusqliteError },
}

impl fmt::Display for StateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StateError::Io(err) => write!(f, "database I/O error: {err}"),
            StateError::Sqlite(err) => write!(f, "database error: {err}"),
            StateError::Migration { version, source } => {
                write!(f, "migration {version} failed: {source}")
            }
        }
    }
}

impl std::error::Error for StateError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            StateError::Io(err) => Some(err),
            StateError::Sqlite(err) => Some(err),
            StateError::Migration { source, .. } => Some(source),
        }
    }
}

impl From<std::io::Error> for StateError {
    fn from(err: std::io::Error) -> Self {
        StateError::Io(err)
    }
}

impl From<RusqliteError> for StateError {
    fn from(err: RusqliteError) -> Self {
        StateError::Sqlite(err)
    }
}

/// Open a SQLite database at `path`, enable foreign keys, and apply pending migrations.
///
/// Repeated calls are idempotent: already-applied migration files are skipped.
pub fn open_and_migrate(path: impl AsRef<Path>) -> Result<Connection, StateError> {
    let conn = Connection::open(path)?;
    enable_foreign_keys(&conn)?;
    apply_migrations(&conn)?;
    Ok(conn)
}

fn migrations_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(MIGRATIONS_DIR)
}

fn enable_foreign_keys(conn: &Connection) -> Result<(), StateError> {
    let enabled: i64 = conn.query_row("PRAGMA foreign_keys", [], |row| row.get(0))?;
    if enabled != 1 {
        conn.execute_batch("PRAGMA foreign_keys = ON;")?;
    }
    Ok(())
}

fn ensure_schema_migrations_table(conn: &Connection) -> Result<(), StateError> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
            version TEXT PRIMARY KEY NOT NULL,
            applied_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
        );",
    )?;
    Ok(())
}

fn migration_already_applied(conn: &Connection, version: &str) -> Result<bool, StateError> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM schema_migrations WHERE version = ?1",
        [version],
        |row| row.get(0),
    )?;
    Ok(count > 0)
}

fn apply_migrations(conn: &Connection) -> Result<(), StateError> {
    ensure_schema_migrations_table(conn)?;

    let mut entries: Vec<PathBuf> = std::fs::read_dir(migrations_dir())?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "sql"))
        .collect();
    entries.sort();

    for path in entries {
        let version = path
            .file_name()
            .expect("migration path has a file name")
            .to_string_lossy()
            .into_owned();

        if migration_already_applied(conn, &version)? {
            continue;
        }

        let sql = std::fs::read_to_string(&path)?;
        conn.execute_batch(&sql).map_err(|source| StateError::Migration {
            version: version.clone(),
            source,
        })?;
        conn.execute(
            "INSERT INTO schema_migrations (version) VALUES (?1)",
            [&version],
        )?;
    }

    Ok(())
}

#[cfg(test)]
mod migration_tests {
    use super::*;
    use rusqlite::params;

    fn test_db() -> Connection {
        open_and_migrate(":memory:").expect("migrations should apply")
    }

    fn insert_operator(conn: &Connection) -> i64 {
        conn.execute(
            "INSERT INTO operators (oidc_subject, display_name) VALUES (?1, ?2)",
            params!["sub-1", "Alice"],
        )
        .expect("insert operator");
        conn.last_insert_rowid()
    }

    fn insert_agent(conn: &Connection, operator_id: i64, agent_name: &str) -> i64 {
        conn.execute(
            "INSERT INTO agents (agent_name, operator_id) VALUES (?1, ?2)",
            params![agent_name, operator_id],
        )
        .expect("insert agent");
        conn.last_insert_rowid()
    }

    fn insert_provider(conn: &Connection, agent_id: i64, name: &str, mesh_port: Option<i64>) -> i64 {
        conn.execute(
            "INSERT INTO providers (
                agent_id, name, base_url, litellm_adapter, assigned_mesh_port,
                desired_active, runtime_status, health_status
            ) VALUES (?1, ?2, ?3, ?4, ?5, 1, 'inactive', 'unknown')",
            params![agent_id, name, "http://10.0.0.1:11434", "openai", mesh_port],
        )
        .expect("insert provider");
        conn.last_insert_rowid()
    }

    fn insert_provider_model(conn: &Connection, provider_id: i64, model: &str) -> i64 {
        conn.execute(
            "INSERT INTO provider_models (provider_id, model) VALUES (?1, ?2)",
            params![provider_id, model],
        )
        .expect("insert provider model");
        conn.last_insert_rowid()
    }

    #[test]
    fn migration_applies_idempotently() {
        let path = tempfile::NamedTempFile::new().expect("temp file");
        let path = path.path();

        let conn1 = open_and_migrate(path).expect("first open");
        let count1: i64 = conn1
            .query_row("SELECT COUNT(*) FROM schema_migrations", [], |row| row.get(0))
            .expect("count migrations");
        assert_eq!(count1, 1);

        drop(conn1);

        let conn2 = open_and_migrate(path).expect("second open");
        let count2: i64 = conn2
            .query_row("SELECT COUNT(*) FROM schema_migrations", [], |row| row.get(0))
            .expect("count migrations");
        assert_eq!(count2, 1);
    }

    #[test]
    fn migration_foreign_keys_enabled() {
        let conn = test_db();
        let enabled: i64 = conn
            .query_row("PRAGMA foreign_keys", [], |row| row.get(0))
            .expect("read pragma");
        assert_eq!(enabled, 1);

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

    #[test]
    fn migration_duplicate_agent_name_rejected() {
        let conn = test_db();
        let operator_id = insert_operator(&conn);
        insert_agent(&conn, operator_id, "alice-workstation");

        let err = conn
            .execute(
                "INSERT INTO agents (agent_name, operator_id) VALUES (?1, ?2)",
                params!["alice-workstation", operator_id],
            )
            .expect_err("duplicate agent_name should fail");
        assert!(
            matches!(err, RusqliteError::SqliteFailure(_, Some(ref msg)) if msg.contains("UNIQUE")),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn migration_second_active_token_rejected() {
        let conn = test_db();
        let operator_id = insert_operator(&conn);
        let agent_id = insert_agent(&conn, operator_id, "alice-workstation");

        conn.execute(
            "INSERT INTO agent_tokens (agent_id, token_hash) VALUES (?1, ?2)",
            params![agent_id, "hash-1"],
        )
        .expect("first token");

        let err = conn
            .execute(
                "INSERT INTO agent_tokens (agent_id, token_hash) VALUES (?1, ?2)",
                params![agent_id, "hash-2"],
            )
            .expect_err("second active token should fail");
        assert!(
            matches!(err, RusqliteError::SqliteFailure(_, Some(ref msg)) if msg.contains("UNIQUE")),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn migration_revoked_historical_token_allowed() {
        let conn = test_db();
        let operator_id = insert_operator(&conn);
        let agent_id = insert_agent(&conn, operator_id, "alice-workstation");

        conn.execute(
            "INSERT INTO agent_tokens (agent_id, token_hash, revoked_at)
             VALUES (?1, ?2, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))",
            params![agent_id, "hash-revoked"],
        )
        .expect("revoked token");

        conn.execute(
            "INSERT INTO agent_tokens (agent_id, token_hash) VALUES (?1, ?2)",
            params![agent_id, "hash-active"],
        )
        .expect("new active token after revocation");
    }

    #[test]
    fn migration_duplicate_provider_name_within_agent_rejected() {
        let conn = test_db();
        let operator_id = insert_operator(&conn);
        let agent_id = insert_agent(&conn, operator_id, "alice-workstation");
        insert_provider(&conn, agent_id, "ollama", None);

        let err = conn
            .execute(
                "INSERT INTO providers (
                    agent_id, name, base_url, litellm_adapter,
                    desired_active, runtime_status, health_status
                ) VALUES (?1, ?2, ?3, ?4, 1, 'inactive', 'unknown')",
                params![agent_id, "ollama", "http://10.0.0.2:11434", "openai"],
            )
            .expect_err("duplicate provider name should fail");
        assert!(
            matches!(err, RusqliteError::SqliteFailure(_, Some(ref msg)) if msg.contains("UNIQUE")),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn migration_duplicate_mesh_port_within_agent_rejected() {
        let conn = test_db();
        let operator_id = insert_operator(&conn);
        let agent_id = insert_agent(&conn, operator_id, "alice-workstation");
        insert_provider(&conn, agent_id, "ollama", Some(20_001));

        let err = conn
            .execute(
                "INSERT INTO providers (
                    agent_id, name, base_url, litellm_adapter, assigned_mesh_port,
                    desired_active, runtime_status, health_status
                ) VALUES (?1, ?2, ?3, ?4, ?5, 1, 'inactive', 'unknown')",
                params![agent_id, "vllm", "http://10.0.0.2:8000", "openai", 20_001],
            )
            .expect_err("duplicate mesh port within agent should fail");
        assert!(
            matches!(err, RusqliteError::SqliteFailure(_, Some(ref msg)) if msg.contains("UNIQUE")),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn migration_same_mesh_port_different_agents_allowed() {
        let conn = test_db();
        let operator_id = insert_operator(&conn);
        let agent_a = insert_agent(&conn, operator_id, "alice-workstation");
        let agent_b = insert_agent(&conn, operator_id, "bob-laptop");

        insert_provider(&conn, agent_a, "ollama", Some(20_001));
        insert_provider(&conn, agent_b, "ollama", Some(20_001));
    }

    #[test]
    fn migration_duplicate_model_within_provider_rejected() {
        let conn = test_db();
        let operator_id = insert_operator(&conn);
        let agent_id = insert_agent(&conn, operator_id, "alice-workstation");
        let provider_id = insert_provider(&conn, agent_id, "ollama", None);
        insert_provider_model(&conn, provider_id, "llama3");

        let err = conn
            .execute(
                "INSERT INTO provider_models (provider_id, model) VALUES (?1, ?2)",
                params![provider_id, "llama3"],
            )
            .expect_err("duplicate model should fail");
        assert!(
            matches!(err, RusqliteError::SqliteFailure(_, Some(ref msg)) if msg.contains("UNIQUE")),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn migration_duplicate_published_model_name_rejected() {
        let conn = test_db();
        let operator_id = insert_operator(&conn);
        let agent_id = insert_agent(&conn, operator_id, "alice-workstation");
        let provider_id = insert_provider(&conn, agent_id, "ollama", None);
        let provider_model_id = insert_provider_model(&conn, provider_id, "llama3");

        conn.execute(
            "INSERT INTO litellm_models (provider_model_id, published_model_name, litellm_model_id)
             VALUES (?1, ?2, ?3)",
            params![
                provider_model_id,
                "alice-workstation/ollama/llama3",
                "litellm-id-1"
            ],
        )
        .expect("first published model");

        let agent_b = insert_agent(&conn, operator_id, "bob-laptop");
        let provider_b = insert_provider(&conn, agent_b, "ollama", None);
        let provider_model_b = insert_provider_model(&conn, provider_b, "llama3");

        let err = conn
            .execute(
                "INSERT INTO litellm_models (provider_model_id, published_model_name, litellm_model_id)
                 VALUES (?1, ?2, ?3)",
                params![
                    provider_model_b,
                    "alice-workstation/ollama/llama3",
                    "litellm-id-2"
                ],
            )
            .expect_err("duplicate published model name should fail");
        assert!(
            matches!(err, RusqliteError::SqliteFailure(_, Some(ref msg)) if msg.contains("UNIQUE")),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn migration_agent_delete_cascades_dependents() {
        let conn = test_db();
        let operator_id = insert_operator(&conn);
        let agent_id = insert_agent(&conn, operator_id, "alice-workstation");

        conn.execute(
            "INSERT INTO agent_tokens (agent_id, token_hash) VALUES (?1, ?2)",
            params![agent_id, "hash-1"],
        )
        .expect("token");

        let provider_id = insert_provider(&conn, agent_id, "ollama", Some(20_001));
        let provider_model_id = insert_provider_model(&conn, provider_id, "llama3");

        conn.execute(
            "INSERT INTO litellm_models (provider_model_id, published_model_name, litellm_model_id)
             VALUES (?1, ?2, ?3)",
            params![
                provider_model_id,
                "alice-workstation/ollama/llama3",
                "litellm-id-1"
            ],
        )
        .expect("litellm model");

        conn.execute(
            "INSERT INTO auth_sessions (
                polling_handle, login_hint, oidc_state, oidc_nonce, expires_at, status, operator_id
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                "poll-1",
                "alice",
                "state-1",
                "nonce-1",
                "2099-01-01T00:00:00Z",
                "completed",
                operator_id
            ],
        )
        .expect("auth session");

        conn.execute("DELETE FROM agents WHERE id = ?1", params![agent_id])
            .expect("delete agent");

        assert_eq!(
            count_rows(&conn, "agent_tokens"),
            0,
            "agent_tokens should cascade"
        );
        assert_eq!(count_rows(&conn, "providers"), 0, "providers should cascade");
        assert_eq!(
            count_rows(&conn, "provider_models"),
            0,
            "provider_models should cascade"
        );
        assert_eq!(
            count_rows(&conn, "litellm_models"),
            0,
            "litellm_models should cascade"
        );
        assert_eq!(count_rows(&conn, "operators"), 1, "operators must remain");
        assert_eq!(
            count_rows(&conn, "auth_sessions"),
            1,
            "auth_sessions must remain"
        );
    }

    fn count_rows(conn: &Connection, table: &str) -> i64 {
        conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| row.get(0))
            .unwrap_or_else(|_| panic!("count {table}"))
    }
}
