-- Controller SQLite baseline schema (PRD-001 issue 005).

CREATE TABLE operators (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    oidc_subject TEXT NOT NULL,
    display_name TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    CONSTRAINT uq_operators_oidc_subject UNIQUE (oidc_subject)
);

CREATE TABLE auth_sessions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    polling_handle TEXT NOT NULL,
    login_hint TEXT NOT NULL,
    oidc_state TEXT NOT NULL,
    oidc_nonce TEXT NOT NULL,
    expires_at TEXT NOT NULL,
    status TEXT NOT NULL,
    operator_id INTEGER,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    completed_at TEXT,
    CONSTRAINT uq_auth_sessions_polling_handle UNIQUE (polling_handle),
    CONSTRAINT uq_auth_sessions_oidc_state UNIQUE (oidc_state),
    CONSTRAINT fk_auth_sessions_operator_id
        FOREIGN KEY (operator_id) REFERENCES operators (id) ON DELETE SET NULL
);

CREATE TABLE agents (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    agent_name TEXT NOT NULL,
    operator_id INTEGER NOT NULL,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    CONSTRAINT uq_agents_agent_name UNIQUE (agent_name),
    CONSTRAINT fk_agents_operator_id
        FOREIGN KEY (operator_id) REFERENCES operators (id)
);

CREATE TABLE agent_tokens (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    agent_id INTEGER NOT NULL,
    token_hash TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    revoked_at TEXT,
    CONSTRAINT fk_agent_tokens_agent_id
        FOREIGN KEY (agent_id) REFERENCES agents (id) ON DELETE CASCADE
);

-- At most one active (non-revoked) token per agent.
CREATE UNIQUE INDEX idx_agent_tokens_one_active_per_agent
    ON agent_tokens (agent_id)
    WHERE revoked_at IS NULL;

CREATE TABLE providers (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    agent_id INTEGER NOT NULL,
    name TEXT NOT NULL,
    base_url TEXT NOT NULL,
    litellm_adapter TEXT NOT NULL,
    health_url TEXT,
    api_key TEXT,
    pinned_mesh_port INTEGER,
    assigned_mesh_port INTEGER,
    desired_active INTEGER NOT NULL DEFAULT 1,
    runtime_status TEXT NOT NULL,
    health_status TEXT NOT NULL,
    mesh_ip TEXT,
    activation_error TEXT,
    last_registered_at TEXT,
    last_heartbeat_at TEXT,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    CONSTRAINT fk_providers_agent_id
        FOREIGN KEY (agent_id) REFERENCES agents (id) ON DELETE CASCADE
);

CREATE UNIQUE INDEX idx_providers_name_per_agent
    ON providers (agent_id, name);

CREATE UNIQUE INDEX idx_providers_assigned_mesh_port_per_agent
    ON providers (agent_id, assigned_mesh_port)
    WHERE assigned_mesh_port IS NOT NULL;

CREATE TABLE provider_models (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    provider_id INTEGER NOT NULL,
    model TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    CONSTRAINT fk_provider_models_provider_id
        FOREIGN KEY (provider_id) REFERENCES providers (id) ON DELETE CASCADE
);

CREATE UNIQUE INDEX idx_provider_models_model_per_provider
    ON provider_models (provider_id, model);

CREATE TABLE litellm_models (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    provider_model_id INTEGER NOT NULL,
    published_model_name TEXT NOT NULL,
    litellm_model_id TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    CONSTRAINT uq_litellm_models_published_model_name UNIQUE (published_model_name),
    CONSTRAINT fk_litellm_models_provider_model_id
        FOREIGN KEY (provider_model_id) REFERENCES provider_models (id) ON DELETE CASCADE
);

CREATE TABLE reconciliation_state (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    status TEXT NOT NULL,
    last_success_at TEXT,
    last_error TEXT,
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);
