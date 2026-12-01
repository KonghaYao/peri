CREATE TABLE swarm_vaults (
    id          TEXT COLLATE "C" PRIMARY KEY,
    created_at  BIGINT NOT NULL CHECK (created_at >= 0),
    name        TEXT CHECK (name IS NULL OR octet_length(name) BETWEEN 1 AND 256),
    metadata    JSONB NOT NULL DEFAULT '{}'::jsonb CHECK (jsonb_typeof(metadata) = 'object')
);

CREATE TABLE swarm_vault_credentials (
    id              TEXT COLLATE "C" PRIMARY KEY,
    vault_id        TEXT COLLATE "C" NOT NULL REFERENCES swarm_vaults(id) ON DELETE CASCADE,
    created_at      BIGINT NOT NULL CHECK (created_at >= 0),
    updated_at      BIGINT NOT NULL CHECK (updated_at >= created_at),
    name            TEXT NOT NULL CHECK (octet_length(name) BETWEEN 1 AND 256),
    metadata        JSONB NOT NULL DEFAULT '{}'::jsonb CHECK (jsonb_typeof(metadata) = 'object'),
    auth_type       TEXT NOT NULL CHECK (auth_type = 'environment_variable'),
    secret_name     TEXT COLLATE "C" NOT NULL CHECK (secret_name ~ '^[A-Za-z_][A-Za-z0-9_]{0,127}$'),
    networking_type TEXT NOT NULL CHECK (networking_type IN ('limited', 'unrestricted')),
    allowed_hosts   TEXT[] NOT NULL DEFAULT ARRAY[]::TEXT[],
    secret_revision BIGINT NOT NULL DEFAULT 1 CHECK (secret_revision >= 1),
    crypto_version  SMALLINT NOT NULL DEFAULT 1 CHECK (crypto_version = 1),
    key_id          TEXT COLLATE "C" NOT NULL CHECK (key_id ~ '^[0-9a-f]{32}$'),
    nonce           BYTEA NOT NULL CHECK (octet_length(nonce) = 12),
    ciphertext      BYTEA NOT NULL CHECK (octet_length(ciphertext) BETWEEN 17 AND 8208),
    CHECK (array_position(allowed_hosts, NULL) IS NULL),
    CHECK ((networking_type = 'limited' AND cardinality(allowed_hosts) BETWEEN 1 AND 16)
        OR (networking_type = 'unrestricted' AND cardinality(allowed_hosts) = 0))
);

CREATE INDEX swarm_vault_credentials_by_vault
    ON swarm_vault_credentials (vault_id, id);

CREATE TABLE swarm_session_vault_mounts (
    logical_id      TEXT PRIMARY KEY REFERENCES swarm_sessions(logical_id) ON DELETE CASCADE,
    generation      BIGINT NOT NULL CHECK (generation >= 1),
    vault_ids       TEXT[] NOT NULL DEFAULT ARRAY[]::TEXT[],
    allowed_domains TEXT[],
    crypto_version  SMALLINT,
    key_id          TEXT COLLATE "C",
    nonce           BYTEA,
    ciphertext      BYTEA,
    CHECK (cardinality(vault_ids) <= 16 AND array_position(vault_ids, NULL) IS NULL),
    CHECK (allowed_domains IS NULL OR
           (cardinality(allowed_domains) BETWEEN 1 AND 32 AND array_position(allowed_domains, NULL) IS NULL)),
    CHECK ((cardinality(vault_ids) = 0 AND crypto_version IS NULL
            AND key_id IS NULL AND nonce IS NULL AND ciphertext IS NULL)
        OR (cardinality(vault_ids) > 0 AND crypto_version IS NOT NULL AND crypto_version = 1
            AND key_id IS NOT NULL AND key_id ~ '^[0-9a-f]{32}$'
            AND nonce IS NOT NULL AND octet_length(nonce) = 12
            AND ciphertext IS NOT NULL AND octet_length(ciphertext) BETWEEN 17 AND 524304))
);
