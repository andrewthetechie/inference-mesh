CREATE TABLE IF NOT EXISTS routes (
    contributor   TEXT        NOT NULL,
    host          TEXT        NOT NULL,
    name          TEXT        NOT NULL,
    backend_type  TEXT        NOT NULL,
    model         TEXT        NOT NULL,
    mesh_ip       TEXT        NOT NULL,
    mesh_port     INTEGER     NOT NULL,
    healthy       BOOLEAN     NOT NULL DEFAULT FALSE,
    last_seen_at  TIMESTAMPTZ,
    created_at    TIMESTAMPTZ NOT NULL DEFAULT now(),

    -- Reserved for future weighting (PRD-008+); nullable, unused in MVP.
    model_size_b  INTEGER,
    gpu_class     TEXT,
    vram_gb       INTEGER,

    PRIMARY KEY (contributor, host, name)
);
