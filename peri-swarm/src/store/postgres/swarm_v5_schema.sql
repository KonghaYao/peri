CREATE TABLE swarm_artifacts (
    artifact_id     TEXT COLLATE "C" PRIMARY KEY,
    logical_id      TEXT NOT NULL REFERENCES swarm_sessions(logical_id) ON DELETE CASCADE,
    name            TEXT NOT NULL CHECK (octet_length(name) BETWEEN 1 AND 255),
    sha256          TEXT NOT NULL CHECK (sha256 ~ '^[0-9a-f]{64}$'),
    metadata_json   JSONB NOT NULL DEFAULT '{}'::jsonb
                    CHECK (jsonb_typeof(metadata_json) = 'object'),
    source          TEXT NOT NULL CHECK (char_length(source) BETWEEN 1 AND 64),
    created_at      BIGINT NOT NULL CHECK (created_at >= 0),
    expires_at      BIGINT CHECK (expires_at IS NULL OR expires_at >= created_at),
    idempotency_key TEXT CHECK (
        idempotency_key IS NULL OR char_length(idempotency_key) BETWEEN 1 AND 128
    )
);

-- Session listing order: newest first with artifact_id as the key cursor.
CREATE INDEX swarm_artifacts_by_session
    ON swarm_artifacts (logical_id, created_at DESC, artifact_id DESC);

-- One idempotency key per session, only for rows that carry one.
CREATE UNIQUE INDEX swarm_artifacts_by_idempotency
    ON swarm_artifacts (logical_id, idempotency_key)
    WHERE idempotency_key IS NOT NULL;

-- Blob reference count for optional garbage collection.
CREATE INDEX swarm_artifacts_by_sha256 ON swarm_artifacts (sha256);
