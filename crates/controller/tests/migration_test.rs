//! Integration tests for SQLite migration application.

use controller::open_and_migrate;
use rusqlite::Error as RusqliteError;

#[test]
fn fresh_empty_db_migrates_successfully() {
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let path = temp_dir.path().join("controller.db");

    let conn = open_and_migrate(&path).expect("migrations should apply on empty db");

    let migration_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM schema_migrations", [], |row| row.get(0))
        .expect("count applied migrations");
    assert_eq!(migration_count, 1);

    let enabled: i64 = conn
        .query_row("PRAGMA foreign_keys", [], |row| row.get(0))
        .expect("read foreign_keys");
    assert_eq!(enabled, 1);

    conn.execute(
        "INSERT INTO operators (oidc_subject, display_name) VALUES (?1, ?2)",
        ["sub-1", "Test Operator"],
    )
    .expect("baseline schema should include operators table");
}

#[test]
fn repeated_open_and_migrate_is_safe() {
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let path = temp_dir.path().join("controller.db");

    let conn1 = open_and_migrate(&path).expect("first open");
    let count1: i64 = conn1
        .query_row("SELECT COUNT(*) FROM schema_migrations", [], |row| row.get(0))
        .expect("count migrations");
    assert_eq!(count1, 1);

    conn1
        .execute(
            "INSERT INTO operators (oidc_subject, display_name) VALUES (?1, ?2)",
            ["sub-persist", "Persisted"],
        )
        .expect("insert operator");

    drop(conn1);

    let conn2 = open_and_migrate(&path).expect("second open");
    let count2: i64 = conn2
        .query_row("SELECT COUNT(*) FROM schema_migrations", [], |row| row.get(0))
        .expect("count migrations");
    assert_eq!(count2, 1, "migrations must not be reapplied");

    let operator_count: i64 = conn2
        .query_row("SELECT COUNT(*) FROM operators", [], |row| row.get(0))
        .expect("count operators");
    assert_eq!(operator_count, 1, "data must survive reopen");

    let err = conn2
        .execute(
            "INSERT INTO agents (agent_name, operator_id) VALUES ('orphan', 9999)",
            [],
        )
        .expect_err("foreign keys must remain enabled after reopen");
    assert!(
        matches!(err, RusqliteError::SqliteFailure(_, Some(ref msg)) if msg.contains("FOREIGN KEY")),
        "unexpected error: {err}"
    );
}
