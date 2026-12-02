CREATE TABLE swarm_agents (
    id           TEXT COLLATE "C" PRIMARY KEY,
    created_at   BIGINT NOT NULL CHECK (created_at >= 0),
    updated_at   BIGINT NOT NULL CHECK (updated_at >= created_at),
    name         TEXT CHECK (name IS NULL OR octet_length(name) BETWEEN 1 AND 256),
    model        TEXT NOT NULL CHECK (octet_length(model) BETWEEN 1 AND 256),
    instructions TEXT CHECK (instructions IS NULL OR octet_length(instructions) <= 65536),
    metadata     JSONB NOT NULL DEFAULT '{}'::jsonb CHECK (jsonb_typeof(metadata) = 'object'),
    multi_agent  JSONB NOT NULL CHECK (jsonb_typeof(multi_agent) = 'object'),
    reasoning    JSONB NOT NULL CHECK (jsonb_typeof(reasoning) = 'object'),
    service_tier TEXT NOT NULL DEFAULT 'auto'
        CHECK (service_tier IN ('auto','default','flex','priority','fast','ultrafast')),
    text         JSONB NOT NULL CHECK (jsonb_typeof(text) = 'object'),
    tools        JSONB NOT NULL DEFAULT '[]'::jsonb
        CHECK (jsonb_typeof(tools) = 'array' AND pg_column_size(tools) <= 4194304),
    compaction   JSONB NOT NULL CHECK (jsonb_typeof(compaction) = 'object'),
    experimental JSONB NOT NULL CHECK (jsonb_typeof(experimental) = 'object')
);

CREATE TABLE swarm_environment_templates (
    id                     TEXT COLLATE "C" PRIMARY KEY,
    created_at             BIGINT NOT NULL CHECK (created_at >= 0),
    updated_at             BIGINT NOT NULL CHECK (updated_at >= created_at),
    name                   TEXT CHECK (name IS NULL OR octet_length(name) BETWEEN 1 AND 256),
    capability_directories JSONB NOT NULL DEFAULT '[]'::jsonb CHECK (jsonb_typeof(capability_directories) = 'array'),
    desktop                JSONB CHECK (desktop IS NULL OR jsonb_typeof(desktop) = 'object'),
    network                JSONB NOT NULL CHECK (jsonb_typeof(network) = 'object'),
    packages               JSONB NOT NULL CHECK (jsonb_typeof(packages) = 'object'),
    skills                 JSONB NOT NULL DEFAULT '[]'::jsonb CHECK (jsonb_typeof(skills) = 'array')
);

CREATE TABLE swarm_automations (
    id                TEXT COLLATE "C" PRIMARY KEY,
    created_at        BIGINT NOT NULL CHECK (created_at >= 0),
    name              TEXT NOT NULL CHECK (octet_length(name) BETWEEN 1 AND 256),
    type              TEXT NOT NULL CHECK (type IN ('once','periodic')),
    status            TEXT NOT NULL CHECK (status IN ('active','paused','completed')),
    pause_reason      TEXT CHECK (pause_reason IS NULL OR pause_reason = 'target_session_failed'),
    created_by        JSONB NOT NULL CHECK (jsonb_typeof(created_by) = 'object'
                        AND created_by->>'type' IN ('developer','agent')),
    metadata          JSONB NOT NULL DEFAULT '{}'::jsonb CHECK (jsonb_typeof(metadata) = 'object'),
    expression        TEXT,
    timezone          TEXT,
    run_at            BIGINT CHECK (run_at IS NULL OR run_at >= 0),
    next_run_at       BIGINT CHECK (next_run_at IS NULL OR next_run_at >= 0),
    target_json       JSONB NOT NULL CHECK (jsonb_typeof(target_json) = 'object'
                        AND target_json->>'type' IN ('new_session','existing_session')),
    target_agent_id   TEXT REFERENCES swarm_agents(id) ON DELETE RESTRICT,
    target_session_id TEXT,
    CHECK ((type = 'periodic' AND expression IS NOT NULL AND timezone IS NOT NULL AND run_at IS NULL)
        OR (type = 'once' AND run_at IS NOT NULL AND expression IS NULL AND timezone IS NULL)),
    CHECK ((status = 'active' AND next_run_at IS NOT NULL)
        OR (status IN ('paused','completed') AND next_run_at IS NULL)),
    CHECK (type = 'once' OR status <> 'completed'),
    CHECK (pause_reason IS NULL OR status = 'paused'),
    CHECK (target_agent_id IS NOT DISTINCT FROM (target_json->>'agent_id')),
    CHECK (target_session_id IS NOT DISTINCT FROM (target_json->>'session_id'))
);

CREATE INDEX swarm_automations_due ON swarm_automations (next_run_at, id)
    WHERE status = 'active' AND next_run_at IS NOT NULL;
CREATE INDEX swarm_automations_by_target_session ON swarm_automations (target_session_id, id)
    WHERE target_session_id IS NOT NULL;
CREATE INDEX swarm_automations_by_target_agent ON swarm_automations (target_agent_id, id)
    WHERE target_agent_id IS NOT NULL;

CREATE TABLE swarm_automation_invocations (
    automation_id  TEXT COLLATE "C" NOT NULL REFERENCES swarm_automations(id) ON DELETE CASCADE,
    id             TEXT COLLATE "C" NOT NULL,
    created_at     BIGINT NOT NULL CHECK (created_at >= 0),
    scheduled_at   BIGINT CHECK (scheduled_at IS NULL OR scheduled_at >= 0),
    status         TEXT NOT NULL CHECK (status IN ('queued','completed','failed','skipped')),
    source_json    JSONB NOT NULL CHECK (jsonb_typeof(source_json) = 'object'),
    session_id     TEXT,
    error_json     JSONB CHECK (error_json IS NULL OR jsonb_typeof(error_json) = 'object'),
    skip_reason    TEXT CHECK (skip_reason IS NULL OR skip_reason = 'pending_delivery'),
    claimed_by     TEXT,
    lease_expires_at BIGINT,
    attempts       INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    finished_at    BIGINT,
    PRIMARY KEY (automation_id, id),
    CHECK ((claimed_by IS NULL) = (lease_expires_at IS NULL)),
    CHECK (status = 'queued' OR (claimed_by IS NULL AND lease_expires_at IS NULL)),
    CHECK (skip_reason IS NULL OR status = 'skipped'),
    CHECK (error_json IS NULL OR status = 'failed')
);

CREATE UNIQUE INDEX swarm_automation_invocations_occurrence
    ON swarm_automation_invocations (automation_id, scheduled_at)
    WHERE scheduled_at IS NOT NULL;
CREATE INDEX swarm_automation_invocations_queue
    ON swarm_automation_invocations (created_at, id)
    WHERE status = 'queued';
