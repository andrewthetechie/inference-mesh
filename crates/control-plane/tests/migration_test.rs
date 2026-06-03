use sqlx::postgres::PgPoolOptions;

#[tokio::test]
#[ignore]
async fn test_migrations_apply_and_idempotent() {
    let database_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");

    let pool = PgPoolOptions::new()
        .max_connections(5)
        .connect(&database_url)
        .await
        .expect("failed to connect to postgres");

    // First run — should apply the migration.
    sqlx::migrate!("./migrations")
        .run(&pool)
        .await
        .expect("migration run #1 failed");

    // Verify the `routes` table exists.
    let exists: bool = sqlx::query_scalar("SELECT to_regclass('routes') IS NOT NULL")
        .fetch_one(&pool)
        .await
        .expect("failed to query to_regclass");
    assert!(exists, "routes table was not created by migration");

    // Second run — must be idempotent (no error).
    sqlx::migrate!("./migrations")
        .run(&pool)
        .await
        .expect("migration run #2 failed (not idempotent)");
}
