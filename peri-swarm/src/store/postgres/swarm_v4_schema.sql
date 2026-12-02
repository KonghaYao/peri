ALTER TABLE swarm_sessions
    ADD COLUMN agent_id TEXT COLLATE "C",
    ADD COLUMN agent_json JSONB;

-- model/instructions/mcp_json stay in place as part of the root snapshot.
-- The JSON literal is pinned to the Rust defaults by a unit test.
UPDATE swarm_sessions
   SET agent_id = 'root',
       agent_json = '{"name":null,"reasoning":{"effort":null,"summary":null},"text":{"format":{"type":"text"},"verbosity":"medium"},"service_tier":"auto","multi_agent":{"enabled":false,"max_concurrent_subagents":null},"compaction":{"async":false},"experimental":{"time_awareness":false}}'::jsonb
 WHERE agent_id IS NULL AND agent_json IS NULL;

ALTER TABLE swarm_sessions
    ALTER COLUMN agent_id SET NOT NULL,
    ALTER COLUMN agent_json SET NOT NULL,
    ADD CONSTRAINT swarm_sessions_agent_id_v4_check
        CHECK (char_length(agent_id) BETWEEN 1 AND 64),
    ADD CONSTRAINT swarm_sessions_agent_json_v4_check CHECK (
        jsonb_typeof(agent_json) = 'object'
        AND agent_json ?& ARRAY[
            'name', 'reasoning', 'text', 'service_tier', 'multi_agent', 'compaction',
            'experimental'
        ]
        AND jsonb_typeof(agent_json->'name') IN ('null', 'string')
        AND (agent_id <> 'root' OR jsonb_typeof(agent_json->'name') = 'null')
        AND jsonb_typeof(agent_json->'reasoning') = 'object'
        AND jsonb_typeof(agent_json->'text') = 'object'
        AND jsonb_typeof(agent_json->'service_tier') = 'string'
        AND jsonb_typeof(agent_json->'multi_agent') = 'object'
        AND jsonb_typeof(agent_json->'compaction') = 'object'
        AND jsonb_typeof(agent_json->'experimental') = 'object'
    );

CREATE INDEX swarm_sessions_by_agent_id ON swarm_sessions (agent_id, logical_id);
