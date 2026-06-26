//! Periodic offline detection for Agents with stale heartbeats.

use std::fmt;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use rusqlite::{params, Connection, Error as RusqliteError};

use crate::auth::Clock;
use crate::config::Config;
use crate::litellm::{
    remove_litellm_models_for_agent, AgentModelRemovalScope, LiteLlmClient, LiteLlmClientError,
    LiteLlmDeleter, ModelRemovalError,
};
use crate::providers::{ProviderRegistrationError, ProviderRegistrationService};

/// Result of one offline monitor scan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfflineScanOutcome {
    pub scanned_at: String,
    pub stale_agents_found: usize,
    pub agents_taken_offline: Vec<String>,
}

/// Error during offline monitor scan.
#[derive(Debug)]
pub enum OfflineMonitorError {
    Sqlite(RusqliteError),
    Registration(ProviderRegistrationError),
    LiteLlmDelete(LiteLlmClientError),
}

impl fmt::Display for OfflineMonitorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OfflineMonitorError::Sqlite(err) => write!(f, "database error: {err}"),
            OfflineMonitorError::Registration(err) => write!(f, "{err}"),
            OfflineMonitorError::LiteLlmDelete(err) => {
                write!(f, "LiteLLM model deletion failed: {err}")
            }
        }
    }
}

impl std::error::Error for OfflineMonitorError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            OfflineMonitorError::Sqlite(err) => Some(err),
            OfflineMonitorError::Registration(err) => Some(err),
            _ => None,
        }
    }
}

impl From<RusqliteError> for OfflineMonitorError {
    fn from(err: RusqliteError) -> Self {
        OfflineMonitorError::Sqlite(err)
    }
}

impl From<ProviderRegistrationError> for OfflineMonitorError {
    fn from(err: ProviderRegistrationError) -> Self {
        OfflineMonitorError::Registration(err)
    }
}

/// Detects Agents whose heartbeats expired and removes their LiteLLM model availability.
pub struct OfflineMonitor<'conn> {
    offline_timeout_secs: u64,
    conn: &'conn Connection,
    deleter: &'conn dyn LiteLlmDeleter,
}

impl<'conn> OfflineMonitor<'conn> {
    pub fn new(
        config: &Config,
        conn: &'conn Connection,
        deleter: &'conn dyn LiteLlmDeleter,
    ) -> Self {
        Self {
            offline_timeout_secs: config.offline_timeout_secs,
            conn,
            deleter,
        }
    }

    /// Scan for stale heartbeats and take matching Agents offline.
    ///
    /// Uses `max(last_heartbeat_at)` across each Agent's providers. Agents that never
    /// heartbeated are ignored. Already-offline Agents (no active providers and no persisted
    /// LiteLLM rows) are skipped so repeated scans are idempotent.
    pub fn run_offline_scan(&self, now: &str) -> Result<OfflineScanOutcome, OfflineMonitorError> {
        let cutoff = compute_cutoff(self.conn, now, self.offline_timeout_secs)?;
        let candidates = find_stale_agents_needing_offline(self.conn, &cutoff)?;
        let mut agents_taken_offline = Vec::new();

        for (agent_id, agent_name) in &candidates {
            take_agent_offline(self.conn, self.deleter, *agent_id, now)?;
            agents_taken_offline.push(agent_name.clone());
        }

        Ok(OfflineScanOutcome {
            scanned_at: now.to_owned(),
            stale_agents_found: candidates.len(),
            agents_taken_offline,
        })
    }
}

/// Spawn a background thread that re-runs offline scans on the monitor interval.
pub fn spawn_periodic_offline_monitor(
    config: Config,
    db: Arc<Mutex<Connection>>,
    litellm: Arc<LiteLlmClient>,
    clock: Arc<dyn Clock>,
) {
    let interval_secs = config.monitor_interval_secs;
    thread::spawn(move || {
        loop {
            thread::sleep(Duration::from_secs(interval_secs));
            let conn = db.lock().expect("db lock");
            if let Ok(now) = clock.now(&conn) {
                let monitor = OfflineMonitor::new(&config, &conn, litellm.as_ref());
                let _ = monitor.run_offline_scan(&now);
            }
        }
    });
}

/// Update `last_heartbeat_at` for every provider on `agent_name` (test helper).
pub fn record_agent_heartbeat(
    conn: &Connection,
    agent_name: &str,
    now: &str,
) -> Result<(), RusqliteError> {
    conn.execute(
        "UPDATE providers
         SET last_heartbeat_at = ?1, updated_at = ?1
         WHERE agent_id = (SELECT id FROM agents WHERE agent_name = ?2)",
        params![now, agent_name],
    )?;
    Ok(())
}

fn compute_cutoff(
    conn: &Connection,
    now: &str,
    timeout_secs: u64,
) -> Result<String, RusqliteError> {
    conn.query_row(
        "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', datetime(?1, printf('-%d seconds', ?2)))",
        params![now, timeout_secs],
        |row| row.get(0),
    )
}

fn find_stale_agents_needing_offline(
    conn: &Connection,
    cutoff: &str,
) -> Result<Vec<(i64, String)>, RusqliteError> {
    let mut stmt = conn.prepare(
        "SELECT a.id, a.agent_name
         FROM agents a
         INNER JOIN providers p ON p.agent_id = a.id
         WHERE p.last_heartbeat_at IS NOT NULL
         GROUP BY a.id, a.agent_name
         HAVING MAX(p.last_heartbeat_at) < ?1
            AND (
                EXISTS (
                    SELECT 1 FROM providers p2
                    WHERE p2.agent_id = a.id AND p2.runtime_status = 'active'
                )
                OR EXISTS (
                    SELECT 1
                    FROM litellm_models lm
                    INNER JOIN provider_models pm ON pm.id = lm.provider_model_id
                    INNER JOIN providers p3 ON p3.id = pm.provider_id
                    WHERE p3.agent_id = a.id
                )
            )
         ORDER BY a.agent_name ASC",
    )?;

    let rows = stmt
        .query_map([cutoff], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;

    Ok(rows)
}

fn take_agent_offline(
    conn: &Connection,
    deleter: &dyn LiteLlmDeleter,
    agent_id: i64,
    now: &str,
) -> Result<(), OfflineMonitorError> {
    remove_litellm_models_for_agent(
        conn,
        agent_id,
        AgentModelRemovalScope::ActiveOnly,
        deleter,
    )
    .map_err(|err| match err {
        ModelRemovalError::Sqlite(err) => OfflineMonitorError::Sqlite(err),
        ModelRemovalError::LiteLlm(err) => OfflineMonitorError::LiteLlmDelete(err),
    })?;

    ProviderRegistrationService::new(conn).persist_agent_offline(agent_id, now)?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::time::Duration;

    use super::*;
    use crate::auth::FixedClock;
    use crate::litellm::{LiteLlmClient, LiteLlmClientError, LiteLlmDeleteTarget};
    use crate::testutil::{test_config, TestDb};
    use rusqlite::params;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const T0: &str = "2026-06-24T12:00:00.000000Z";
    const OFFLINE_TIMEOUT_SECS: u64 = 120;

    struct MockDeleter {
        deleted: Mutex<Vec<LiteLlmDeleteTarget>>,
        fail: bool,
    }

    impl LiteLlmDeleter for MockDeleter {
        fn delete_model(&self, target: LiteLlmDeleteTarget) -> Result<(), LiteLlmClientError> {
            if self.fail {
                return Err(LiteLlmClientError::Unavailable);
            }
            self.deleted.lock().expect("lock").push(target);
            Ok(())
        }
    }

    fn monitor<'a>(
        config: &'a Config,
        db: &'a TestDb,
        deleter: &'a MockDeleter,
    ) -> OfflineMonitor<'a> {
        OfflineMonitor::new(config, db.connection(), deleter)
    }

    fn stale_heartbeat(conn: &Connection, now: &str, timeout_secs: u64) -> String {
        conn.query_row(
            "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', datetime(?1, printf('-%d seconds', ?2)))",
            params![now, timeout_secs + 1],
            |row| row.get(0),
        )
        .expect("stale heartbeat")
    }

    fn seed_active_provider_with_litellm(
        db: &TestDb,
        agent_id: i64,
        provider_name: &str,
        heartbeat_at: &str,
    ) -> i64 {
        let conn = db.connection();
        conn.execute(
            "INSERT INTO providers (
                agent_id, name, base_url, litellm_adapter, assigned_mesh_port,
                desired_active, runtime_status, health_status, mesh_ip,
                last_heartbeat_at, created_at, updated_at
            ) VALUES (?1, ?2, 'http://10.0.0.5:11434', 'openai', 21010, 1,
                      'active', 'healthy', '10.0.0.5', ?3, ?4, ?4)",
            params![agent_id, provider_name, heartbeat_at, T0],
        )
        .expect("provider");
        let provider_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO provider_models (provider_id, model) VALUES (?1, 'llama3')",
            [provider_id],
        )
        .expect("provider model");
        let provider_model_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO litellm_models (provider_model_id, published_model_name, litellm_model_id)
             VALUES (?1, ?2, ?3)",
            params![
                provider_model_id,
                format!("alice-workstation/{provider_name}/llama3"),
                "model-abc123"
            ],
        )
        .expect("litellm model");
        provider_id
    }

    fn provider_runtime_status(db: &TestDb, provider_id: i64) -> String {
        db.connection()
            .query_row(
                "SELECT runtime_status FROM providers WHERE id = ?1",
                [provider_id],
                |row| row.get(0),
            )
            .expect("runtime status")
    }

    fn litellm_model_count(db: &TestDb) -> i64 {
        db.connection()
            .query_row("SELECT COUNT(*) FROM litellm_models", [], |row| row.get(0))
            .expect("count litellm models")
    }

    #[test]
    fn stale_heartbeat_takes_agent_offline_and_deletes_litellm_models() {
        let db = TestDb::new();
        let config = test_config(db.canonical_path());
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        let provider_id = seed_active_provider_with_litellm(
            &db,
            agent_id,
            "ollama",
            &stale_heartbeat(db.connection(), T0, OFFLINE_TIMEOUT_SECS),
        );

        let deleter = MockDeleter {
            deleted: Mutex::new(Vec::new()),
            fail: false,
        };
        let outcome = monitor(&config, &db, &deleter)
            .run_offline_scan(T0)
            .expect("scan");

        assert_eq!(outcome.scanned_at, T0);
        assert_eq!(outcome.stale_agents_found, 1);
        assert_eq!(outcome.agents_taken_offline, vec!["alice-workstation".to_owned()]);
        assert_eq!(
            deleter.deleted.lock().expect("lock")[0],
            LiteLlmDeleteTarget::LiteLlmModelId("model-abc123".to_owned())
        );
        assert_eq!(provider_runtime_status(&db, provider_id), "unavailable");
        assert_eq!(litellm_model_count(&db), 0);

        let agent_count: i64 = db
            .connection()
            .query_row("SELECT COUNT(*) FROM agents", [], |row| row.get(0))
            .expect("agents");
        assert_eq!(agent_count, 1);
    }

    #[test]
    fn fresh_heartbeat_skips_agent() {
        let db = TestDb::new();
        let config = test_config(db.canonical_path());
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        let provider_id = seed_active_provider_with_litellm(&db, agent_id, "ollama", T0);

        let deleter = MockDeleter {
            deleted: Mutex::new(Vec::new()),
            fail: false,
        };
        let outcome = monitor(&config, &db, &deleter)
            .run_offline_scan(T0)
            .expect("scan");

        assert_eq!(outcome.stale_agents_found, 0);
        assert!(outcome.agents_taken_offline.is_empty());
        assert!(deleter.deleted.lock().expect("lock").is_empty());
        assert_eq!(provider_runtime_status(&db, provider_id), "active");
        assert_eq!(litellm_model_count(&db), 1);
    }

    #[test]
    fn repeated_scan_is_idempotent() {
        let db = TestDb::new();
        let config = test_config(db.canonical_path());
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        seed_active_provider_with_litellm(
            &db,
            agent_id,
            "ollama",
            &stale_heartbeat(db.connection(), T0, OFFLINE_TIMEOUT_SECS),
        );

        let deleter = MockDeleter {
            deleted: Mutex::new(Vec::new()),
            fail: false,
        };
        let monitor = monitor(&config, &db, &deleter);
        let first = monitor.run_offline_scan(T0).expect("first scan");
        let second = monitor.run_offline_scan(T0).expect("second scan");

        assert_eq!(first.agents_taken_offline, vec!["alice-workstation".to_owned()]);
        assert_eq!(second.stale_agents_found, 0);
        assert!(second.agents_taken_offline.is_empty());
        assert_eq!(deleter.deleted.lock().expect("lock").len(), 1);
    }

    #[test]
    fn litellm_delete_failure_leaves_agent_active() {
        let db = TestDb::new();
        let config = test_config(db.canonical_path());
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        let provider_id = seed_active_provider_with_litellm(
            &db,
            agent_id,
            "ollama",
            &stale_heartbeat(db.connection(), T0, OFFLINE_TIMEOUT_SECS),
        );

        let deleter = MockDeleter {
            deleted: Mutex::new(Vec::new()),
            fail: true,
        };
        let err = monitor(&config, &db, &deleter)
            .run_offline_scan(T0)
            .expect_err("litellm failure");

        assert!(matches!(err, OfflineMonitorError::LiteLlmDelete(_)));
        assert_eq!(provider_runtime_status(&db, provider_id), "active");
        assert_eq!(litellm_model_count(&db), 1);
    }

    #[test]
    fn agent_without_heartbeat_is_ignored() {
        let db = TestDb::new();
        let config = test_config(db.canonical_path());
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        let conn = db.connection();
        conn.execute(
            "INSERT INTO providers (
                agent_id, name, base_url, litellm_adapter, assigned_mesh_port,
                desired_active, runtime_status, health_status, created_at, updated_at
            ) VALUES (?1, 'ollama', 'http://10.0.0.5:11434', 'openai', 21010, 1,
                      'active', 'healthy', ?2, ?2)",
            params![agent_id, T0],
        )
        .expect("provider without heartbeat");

        let deleter = MockDeleter {
            deleted: Mutex::new(Vec::new()),
            fail: false,
        };
        let outcome = monitor(&config, &db, &deleter)
            .run_offline_scan(T0)
            .expect("scan");

        assert_eq!(outcome.stale_agents_found, 0);
    }

    #[test]
    fn record_agent_heartbeat_updates_all_providers() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        let conn = db.connection();
        for (idx, name) in ["ollama", "vllm"].into_iter().enumerate() {
            conn.execute(
                "INSERT INTO providers (
                    agent_id, name, base_url, litellm_adapter, assigned_mesh_port,
                    desired_active, runtime_status, health_status, created_at, updated_at
                ) VALUES (?1, ?2, 'http://10.0.0.5:11434', 'openai', ?3, 1,
                          'active', 'healthy', ?4, ?4)",
                params![agent_id, name, 21_010 + idx as i64, T0],
            )
            .expect("provider");
        }

        record_agent_heartbeat(conn, "alice-workstation", T0).expect("heartbeat");

        let heartbeats: Vec<Option<String>> = conn
            .prepare("SELECT last_heartbeat_at FROM providers WHERE agent_id = ?1 ORDER BY name")
            .expect("stmt")
            .query_map([agent_id], |row| row.get(0))
            .expect("query")
            .collect::<Result<Vec<_>, _>>()
            .expect("rows");
        assert_eq!(heartbeats, vec![Some(T0.to_owned()), Some(T0.to_owned())]);
    }

    #[test]
    fn spawn_periodic_offline_monitor_runs_scan() {
        let rt = tokio::runtime::Runtime::new().expect("runtime");
        let mock_server = rt.block_on(MockServer::start());
        rt.block_on(async {
            Mock::given(method("POST"))
                .and(path("/model/delete"))
                .respond_with(ResponseTemplate::new(200))
                .mount(&mock_server)
                .await;
        });

        let db = TestDb::new();
        let mut config = test_config(db.canonical_path());
        config.monitor_interval_secs = 1;
        config.litellm_admin_url = mock_server.uri();

        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        seed_active_provider_with_litellm(
            &db,
            agent_id,
            "ollama",
            &stale_heartbeat(db.connection(), T0, OFFLINE_TIMEOUT_SECS),
        );

        let litellm = Arc::new(LiteLlmClient::from_config(&config).expect("litellm client"));
        let db_arc = Arc::new(Mutex::new(db.open_second_handle()));
        let clock: Arc<dyn crate::auth::Clock> = Arc::new(FixedClock::new(T0));

        spawn_periodic_offline_monitor(config, Arc::clone(&db_arc), litellm, clock);

        std::thread::sleep(Duration::from_secs(2));

        let conn = db_arc.lock().expect("db lock");
        let runtime_status: String = conn
            .query_row(
                "SELECT runtime_status FROM providers WHERE agent_id = ?1",
                [agent_id],
                |row| row.get(0),
            )
            .expect("runtime status");
        assert_eq!(runtime_status, "unavailable");
    }
}
