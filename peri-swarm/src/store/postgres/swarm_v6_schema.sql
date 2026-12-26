-- v6. Store ID prefixes are disjoint. Matching checks on both ends of
-- the foreign keys prevent a history membership from referencing memory
-- and prevent a note from referencing history, including during races.
CREATE TABLE swarm_stores (
    store_id   TEXT COLLATE "C" PRIMARY KEY,
    kind       TEXT NOT NULL,
    name       TEXT,
    metadata   JSONB CHECK (jsonb_typeof(metadata) = 'object'),
    created_at BIGINT NOT NULL CHECK (created_at >= 0),
    CONSTRAINT swarm_stores_kind_check CHECK (
        (kind = 'history' AND starts_with(store_id, 'histstore_')) OR
        (kind = 'memory' AND starts_with(store_id, 'memstore_'))
    )
);

CREATE TABLE swarm_history_sessions (
    store_id    TEXT COLLATE "C" REFERENCES swarm_stores(store_id) ON DELETE CASCADE
                CHECK (starts_with(store_id, 'histstore_')),
    logical_id  TEXT COLLATE "C" REFERENCES swarm_sessions(logical_id) ON DELETE CASCADE,
    enrolled_at BIGINT NOT NULL CHECK (enrolled_at >= 0),
    PRIMARY KEY (store_id, logical_id)
);

CREATE TABLE swarm_memory_notes (
    note_id    TEXT COLLATE "C" PRIMARY KEY CHECK (starts_with(note_id, 'note_')),
    store_id   TEXT COLLATE "C" NOT NULL REFERENCES swarm_stores(store_id) ON DELETE CASCADE
               CHECK (starts_with(store_id, 'memstore_')),
    path       TEXT COLLATE "C" NOT NULL,
    content    TEXT NOT NULL,
    revision   BIGINT NOT NULL CHECK (revision >= 1),
    created_at BIGINT NOT NULL CHECK (created_at >= 0),
    updated_at BIGINT NOT NULL CHECK (updated_at >= created_at),
    UNIQUE (store_id, path)
);

CREATE INDEX swarm_stores_by_kind ON swarm_stores (kind, created_at DESC, store_id DESC);
CREATE INDEX swarm_history_by_store ON swarm_history_sessions (store_id, enrolled_at DESC, logical_id DESC);
CREATE INDEX swarm_history_by_session ON swarm_history_sessions (logical_id);
CREATE INDEX swarm_notes_by_store ON swarm_memory_notes (store_id, note_id DESC);
