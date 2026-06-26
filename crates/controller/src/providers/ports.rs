//! Mesh port allocation for desired active providers.

use std::collections::HashSet;
use std::fmt;

use rusqlite::{params, Connection, Error as RusqliteError};

use crate::config::Config;

use super::repo::{ProviderRepo, ProviderRepoError, StoredProvider};

/// Successful mesh port assignment for one active desired provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderPlanProviderAllocation {
    pub provider_name: String,
    pub mesh_port: u16,
}

/// Mesh port assignments for all active desired providers on an agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderPlanAllocation {
    pub providers: Vec<ProviderPlanProviderAllocation>,
}

/// Per-provider mesh port plan with optional rejections for allocation failures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderPortPlan {
    pub assignments: Vec<ProviderPlanProviderAllocation>,
    pub rejections: Vec<ProviderPortPlanRejection>,
}

/// Allocation rejection for one active desired provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderPortPlanRejection {
    pub provider_name: String,
    pub error: String,
}

/// Allocator error for mesh port planning.
#[derive(Debug)]
pub enum PortAllocatorError {
    Sqlite(RusqliteError),
    AgentNameNotFound,
    RangeExhausted,
    PinnedPortConflict {
        provider_name: String,
        mesh_port: u16,
    },
}

impl fmt::Display for PortAllocatorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PortAllocatorError::Sqlite(err) => write!(f, "database error: {err}"),
            PortAllocatorError::AgentNameNotFound => write!(f, "agent name not found"),
            PortAllocatorError::RangeExhausted => write!(f, "mesh port range exhausted"),
            PortAllocatorError::PinnedPortConflict {
                provider_name,
                mesh_port,
            } => write!(
                f,
                "pinned mesh port {mesh_port} conflicts for provider {provider_name}"
            ),
        }
    }
}

impl std::error::Error for PortAllocatorError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            PortAllocatorError::Sqlite(err) => Some(err),
            _ => None,
        }
    }
}

impl From<ProviderRepoError> for PortAllocatorError {
    fn from(err: ProviderRepoError) -> Self {
        match err {
            ProviderRepoError::Sqlite(err) => PortAllocatorError::Sqlite(err),
            ProviderRepoError::AgentNameNotFound => PortAllocatorError::AgentNameNotFound,
            ProviderRepoError::ProviderNotFound => PortAllocatorError::AgentNameNotFound,
            ProviderRepoError::DuplicateModels { .. } => {
                PortAllocatorError::Sqlite(RusqliteError::InvalidQuery)
            }
        }
    }
}

impl From<RusqliteError> for PortAllocatorError {
    fn from(err: RusqliteError) -> Self {
        PortAllocatorError::Sqlite(err)
    }
}

/// Assigns and persists stable mesh ports for an agent's active desired providers.
pub struct PortAllocator<'a> {
    config: &'a Config,
    conn: &'a Connection,
}

impl<'a> PortAllocator<'a> {
    pub fn new(config: &'a Config, conn: &'a Connection) -> Self {
        Self { config, conn }
    }

    /// Allocate mesh ports for every `desired_active` provider on `agent_name`.
    ///
    /// New assignments are persisted to `assigned_mesh_port` before returning.
    /// Returns an error on the first provider that cannot be allocated.
    pub fn allocate_ports(
        &self,
        agent_name: &str,
        now: &str,
    ) -> Result<ProviderPlanAllocation, PortAllocatorError> {
        let plan = self.plan_ports(agent_name, now)?;
        if let Some(rejection) = plan.rejections.first() {
            return Err(allocation_rejection_to_error(rejection));
        }
        Ok(ProviderPlanAllocation {
            providers: plan.assignments,
        })
    }

    /// Plan mesh ports for every `desired_active` provider on `agent_name`.
    ///
    /// Successful assignments are persisted to `assigned_mesh_port` before returning.
    /// Allocation failures are returned as per-provider rejections instead of aborting
    /// the whole plan.
    pub fn plan_ports(
        &self,
        agent_name: &str,
        now: &str,
    ) -> Result<ProviderPortPlan, PortAllocatorError> {
        let repo = ProviderRepo::new(self.conn);
        let providers = repo.list_desired_providers(agent_name)?;

        let mut reserved_ports = reserved_ports_by_agent(&providers);

        let active_providers: Vec<&StoredProvider> = providers
            .iter()
            .filter(|provider| provider.desired_active)
            .collect();

        let mut assignments = Vec::with_capacity(active_providers.len());
        let mut rejections = Vec::new();
        let mut updates = Vec::new();

        for provider in &active_providers {
            let mesh_port = match if let Some(pinned) = provider.pinned_mesh_port {
                self.resolve_pinned_port(provider, pinned, &reserved_ports)
            } else {
                self.resolve_unpinned_port(provider, &mut reserved_ports)
            } {
                Ok(port) => port,
                Err(
                    err @ (PortAllocatorError::PinnedPortConflict { .. }
                    | PortAllocatorError::RangeExhausted),
                ) => {
                    rejections.push(ProviderPortPlanRejection {
                        provider_name: provider.provider_name.clone(),
                        error: err.to_string(),
                    });
                    continue;
                }
                Err(other) => return Err(other),
            };

            if provider.assigned_mesh_port != Some(mesh_port) {
                updates.push((provider.id, mesh_port));
            }

            reserved_ports.insert(mesh_port);
            assignments.push(ProviderPlanProviderAllocation {
                provider_name: provider.provider_name.clone(),
                mesh_port,
            });
        }

        for (provider_id, mesh_port) in &updates {
            self.conn.execute(
                "UPDATE providers SET assigned_mesh_port = ?1, updated_at = ?2 WHERE id = ?3",
                params![i64::from(*mesh_port), now, provider_id],
            )?;
        }

        Ok(ProviderPortPlan {
            assignments,
            rejections,
        })
    }

    fn resolve_pinned_port(
        &self,
        provider: &StoredProvider,
        pinned: u16,
        reserved_ports: &HashSet<u16>,
    ) -> Result<u16, PortAllocatorError> {
        if provider.assigned_mesh_port == Some(pinned) {
            return Ok(pinned);
        }

        if reserved_ports.contains(&pinned) {
            return Err(PortAllocatorError::PinnedPortConflict {
                provider_name: provider.provider_name.clone(),
                mesh_port: pinned,
            });
        }

        Ok(pinned)
    }

    fn resolve_unpinned_port(
        &self,
        provider: &StoredProvider,
        reserved_ports: &mut HashSet<u16>,
    ) -> Result<u16, PortAllocatorError> {
        if let Some(assigned) = provider.assigned_mesh_port {
            return Ok(assigned);
        }

        for port in self.config.mesh_port_start..=self.config.mesh_port_end {
            if !reserved_ports.contains(&port) {
                return Ok(port);
            }
        }

        Err(PortAllocatorError::RangeExhausted)
    }
}

fn allocation_rejection_to_error(
    rejection: &ProviderPortPlanRejection,
) -> PortAllocatorError {
    if rejection.error == PortAllocatorError::RangeExhausted.to_string() {
        return PortAllocatorError::RangeExhausted;
    }

    if let Some(suffix) = rejection.error.strip_prefix("pinned mesh port ") {
        if let Some((port_part, provider_name)) = suffix.split_once(" conflicts for provider ") {
            if let Ok(mesh_port) = port_part.parse::<u16>() {
                return PortAllocatorError::PinnedPortConflict {
                    provider_name: provider_name.to_owned(),
                    mesh_port,
                };
            }
        }
    }

    PortAllocatorError::RangeExhausted
}

fn reserved_ports_by_agent(providers: &[StoredProvider]) -> HashSet<u16> {
    providers
        .iter()
        .filter_map(|provider| provider.assigned_mesh_port)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::repo::ProviderRepo;
    use crate::testutil::{test_config, test_env_map, TestDb};
    use common::ProviderDesiredConfig;
    use rusqlite::params;

    struct TestFixture {
        db: TestDb,
        config: Config,
    }

    impl TestFixture {
        fn new() -> Self {
            let db = TestDb::new();
            let config = test_config(db.path());
            Self { db, config }
        }

        fn allocator(&self) -> PortAllocator<'_> {
            PortAllocator::new(&self.config, self.db.connection())
        }
    }

    fn allocate_ports_for(
        db: &TestDb,
        agent_name: &str,
    ) -> Result<ProviderPlanAllocation, PortAllocatorError> {
        let config = test_config(db.path());
        PortAllocator::new(&config, db.connection()).allocate_ports(agent_name, &now())
    }

    fn allocate_ports_for_narrow_range(
        db: &TestDb,
        agent_name: &str,
    ) -> Result<ProviderPlanAllocation, PortAllocatorError> {
        let mut env = test_env_map(db.path().to_string_lossy().into_owned());
        env.insert("CONTROLLER_MESH_PORT_START".to_owned(), "21000".to_owned());
        env.insert("CONTROLLER_MESH_PORT_END".to_owned(), "21001".to_owned());
        let config = Config::from_env_map(env).expect("narrow config");
        PortAllocator::new(&config, db.connection()).allocate_ports(agent_name, &now())
    }

    fn repo(db: &TestDb) -> ProviderRepo<'_> {
        ProviderRepo::new(db.connection())
    }

    fn now() -> String {
        "2026-06-24T12:00:00.000000Z".to_string()
    }

    fn provider_config(
        name: &str,
        models: Vec<&str>,
        mesh_port: Option<u16>,
    ) -> ProviderDesiredConfig {
        ProviderDesiredConfig::try_new(
            name.to_string(),
            "http://10.0.0.2:11434".to_string(),
            "openai".to_string(),
            models.into_iter().map(str::to_string).collect(),
            None,
            None,
            mesh_port,
        )
        .expect("valid provider config")
    }

    fn seed_provider_with_ports(
        db: &TestDb,
        agent_id: i64,
        name: &str,
        pinned_mesh_port: Option<i64>,
        assigned_mesh_port: Option<i64>,
        desired_active: bool,
    ) -> i64 {
        let conn = db.connection();
        conn.execute(
            "INSERT INTO providers (
                agent_id, name, base_url, litellm_adapter, pinned_mesh_port,
                assigned_mesh_port, desired_active, runtime_status, health_status,
                created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'inactive', 'unknown',
                       '2026-06-01T00:00:00.000000Z', '2026-06-01T00:00:00.000000Z')",
            params![
                agent_id,
                name,
                "http://10.0.0.2:11434",
                "openai",
                pinned_mesh_port,
                assigned_mesh_port,
                i64::from(desired_active),
            ],
        )
        .expect("seed provider");
        conn.last_insert_rowid()
    }

    fn assigned_ports(db: &TestDb, agent_id: i64) -> Vec<(String, Option<i64>)> {
        let conn = db.connection();
        let mut stmt = conn
            .prepare(
                "SELECT name, assigned_mesh_port FROM providers
                 WHERE agent_id = ?1 ORDER BY name ASC",
            )
            .expect("prepare");
        stmt.query_map([agent_id], |row| Ok((row.get(0)?, row.get(1)?)))
            .expect("query")
            .collect::<Result<Vec<_>, _>>()
            .expect("rows")
    }

    #[test]
    fn auto_assigns_first_available_port_in_range() {
        let fixture = TestFixture::new();
        let operator_id = fixture.db.seed_operator("sub-alice", "Alice");
        fixture.db.seed_agent("alice-workstation", operator_id);

        repo(&fixture.db)
            .upsert_desired_providers(
                "alice-workstation",
                &[provider_config("ollama", vec!["llama3"], None)],
                &now(),
            )
            .expect("upsert");

        let plan = fixture
            .allocator()
            .allocate_ports("alice-workstation", &now())
            .expect("allocate");

        assert_eq!(
            plan,
            ProviderPlanAllocation {
                providers: vec![ProviderPlanProviderAllocation {
                    provider_name: "ollama".into(),
                    mesh_port: 21_000,
                }],
            }
        );
    }

    #[test]
    fn reuses_existing_assignment_on_repeated_planning() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        seed_provider_with_ports(&db, agent_id, "ollama", None, Some(21_015), true);

        repo(&db)
            .upsert_desired_providers(
                "alice-workstation",
                &[provider_config("ollama", vec!["llama3"], None)],
                &now(),
            )
            .expect("upsert");

        let first = allocate_ports_for(&db, "alice-workstation")
            .expect("first");
        let second = allocate_ports_for(&db, "alice-workstation")
            .expect("second");

        assert_eq!(first, second);
        assert_eq!(first.providers[0].mesh_port, 21_015);
    }

    #[test]
    fn unpinned_to_matching_pinned_keeps_same_assignment() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        seed_provider_with_ports(&db, agent_id, "ollama", None, Some(21_010), true);

        repo(&db)
            .upsert_desired_providers(
                "alice-workstation",
                &[provider_config("ollama", vec!["llama3"], Some(21_010))],
                &now(),
            )
            .expect("upsert");

        let plan = allocate_ports_for(&db, "alice-workstation")
            .expect("allocate");

        assert_eq!(plan.providers[0].mesh_port, 21_010);
    }

    #[test]
    fn pinned_provider_receives_requested_port_when_available() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        db.seed_agent("alice-workstation", operator_id);

        repo(&db)
            .upsert_desired_providers(
                "alice-workstation",
                &[provider_config("ollama", vec!["llama3"], Some(21_050))],
                &now(),
            )
            .expect("upsert");

        let plan = allocate_ports_for(&db, "alice-workstation")
            .expect("allocate");

        assert_eq!(plan.providers[0].mesh_port, 21_050);
    }

    #[test]
    fn rejects_same_agent_pinned_conflict() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        db.seed_agent("alice-workstation", operator_id);

        repo(&db)
            .upsert_desired_providers(
                "alice-workstation",
                &[
                    provider_config("ollama", vec!["llama3"], Some(21_020)),
                    provider_config("vllm", vec!["mistral"], Some(21_020)),
                ],
                &now(),
            )
            .expect("upsert");

        let err = allocate_ports_for(&db, "alice-workstation")
            .expect_err("conflict");

        assert!(matches!(
            err,
            PortAllocatorError::PinnedPortConflict {
                provider_name,
                mesh_port: 21_020,
            } if provider_name == "vllm"
        ));
    }

    #[test]
    fn rejects_pinned_conflict_with_inactive_reserved_port() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        seed_provider_with_ports(&db, agent_id, "vllm", None, Some(21_030), false);

        repo(&db)
            .upsert_desired_providers(
                "alice-workstation",
                &[provider_config("ollama", vec!["llama3"], Some(21_030))],
                &now(),
            )
            .expect("upsert");

        let err = allocate_ports_for(&db, "alice-workstation")
            .expect_err("conflict");

        assert!(matches!(
            err,
            PortAllocatorError::PinnedPortConflict {
                provider_name,
                mesh_port: 21_030,
            } if provider_name == "ollama"
        ));
    }

    #[test]
    fn inactive_omitted_provider_reserves_port_and_blocks_reuse() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        seed_provider_with_ports(&db, agent_id, "vllm", None, Some(21_000), false);

        repo(&db)
            .upsert_desired_providers(
                "alice-workstation",
                &[provider_config("ollama", vec!["llama3"], None)],
                &now(),
            )
            .expect("upsert");

        let plan = allocate_ports_for(&db, "alice-workstation")
            .expect("allocate");

        assert_eq!(plan.providers.len(), 1);
        assert_eq!(plan.providers[0].provider_name, "ollama");
        assert_eq!(plan.providers[0].mesh_port, 21_001);

        let rows = assigned_ports(&db, agent_id);
        assert_eq!(
            rows,
            vec![
                ("ollama".to_string(), Some(21_001)),
                ("vllm".to_string(), Some(21_000)),
            ]
        );
    }

    #[test]
    fn omitted_provider_is_not_allocated_but_keeps_reserved_port() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);
        seed_provider_with_ports(&db, agent_id, "ollama", None, Some(21_010), true);
        seed_provider_with_ports(&db, agent_id, "vllm", None, Some(21_011), true);

        repo(&db)
            .upsert_desired_providers(
                "alice-workstation",
                &[provider_config("ollama", vec!["llama3"], None)],
                &now(),
            )
            .expect("upsert");

        let plan = allocate_ports_for(&db, "alice-workstation")
            .expect("allocate");

        assert_eq!(plan.providers.len(), 1);
        assert_eq!(plan.providers[0].provider_name, "ollama");
        assert_eq!(
            assigned_ports(&db, agent_id),
            vec![
                ("ollama".to_string(), Some(21_010)),
                ("vllm".to_string(), Some(21_011)),
            ]
        );
    }

    #[test]
    fn different_agents_may_use_same_mesh_port() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let alice_agent = db.seed_agent("alice-workstation", operator_id);
        db.seed_agent("bob-workstation", operator_id);
        seed_provider_with_ports(&db, alice_agent, "ollama", None, Some(21_000), true);

        repo(&db)
            .upsert_desired_providers(
                "bob-workstation",
                &[provider_config("ollama", vec!["llama3"], None)],
                &now(),
            )
            .expect("upsert");

        let plan = allocate_ports_for(&db, "bob-workstation")
            .expect("allocate");

        assert_eq!(plan.providers[0].mesh_port, 21_000);
    }

    #[test]
    fn returns_range_exhausted_when_no_port_available() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);

        seed_provider_with_ports(&db, agent_id, "reserved-a", None, Some(21_000), false);
        seed_provider_with_ports(&db, agent_id, "reserved-b", None, Some(21_001), false);

        repo(&db)
            .upsert_desired_providers(
                "alice-workstation",
                &[provider_config("ollama", vec!["llama3"], None)],
                &now(),
            )
            .expect("upsert");

        let err = allocate_ports_for_narrow_range(&db, "alice-workstation")
            .expect_err("exhausted");

        assert!(matches!(err, PortAllocatorError::RangeExhausted));
    }

    #[test]
    fn returns_deterministic_provider_ordering() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        db.seed_agent("alice-workstation", operator_id);

        repo(&db)
            .upsert_desired_providers(
                "alice-workstation",
                &[
                    provider_config("zeta", vec!["z-model"], None),
                    provider_config("alpha", vec!["a-model"], None),
                    provider_config("mango", vec!["m-model"], None),
                ],
                &now(),
            )
            .expect("upsert");

        let first = allocate_ports_for(&db, "alice-workstation")
            .expect("first");
        let second = allocate_ports_for(&db, "alice-workstation")
            .expect("second");

        assert_eq!(first, second);
        assert_eq!(
            first
                .providers
                .iter()
                .map(|p| p.provider_name.as_str())
                .collect::<Vec<_>>(),
            vec!["alpha", "mango", "zeta"]
        );
        assert_eq!(first.providers[0].mesh_port, 21_000);
        assert_eq!(first.providers[1].mesh_port, 21_001);
        assert_eq!(first.providers[2].mesh_port, 21_002);
    }

    #[test]
    fn persists_new_assignments_before_returning() {
        let db = TestDb::new();
        let operator_id = db.seed_operator("sub-alice", "Alice");
        let agent_id = db.seed_agent("alice-workstation", operator_id);

        repo(&db)
            .upsert_desired_providers(
                "alice-workstation",
                &[provider_config("ollama", vec!["llama3"], None)],
                &now(),
            )
            .expect("upsert");

        allocate_ports_for(&db, "alice-workstation")
            .expect("allocate");

        assert_eq!(
            assigned_ports(&db, agent_id),
            vec![("ollama".to_string(), Some(21_000))]
        );
    }

    #[test]
    fn unknown_agent_returns_not_found() {
        let db = TestDb::new();
        let err = allocate_ports_for(&db, "missing-agent")
            .expect_err("missing");

        assert!(matches!(err, PortAllocatorError::AgentNameNotFound));
    }
}
