-- v5: template object metadata, environment applications and automation template
-- references. The bundle body lives in object storage; no column carries bytes.

ALTER TABLE swarm_environment_templates
    ADD COLUMN file_manifest JSONB NOT NULL DEFAULT '[]'::jsonb,
    ADD COLUMN blob_key TEXT NOT NULL DEFAULT '',
    ADD COLUMN bundle_sha256 TEXT NOT NULL DEFAULT '',
    ADD COLUMN bundle_bytes BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN seed_sha256 TEXT NOT NULL DEFAULT
        '808dd94a42f8aec187f2a1f12d3587cf355834afde1f2cdb80c6b5a98d04d04c',
    ADD COLUMN network_explicit BOOLEAN NOT NULL DEFAULT TRUE,
    ADD CONSTRAINT swarm_templates_file_manifest_shape CHECK (
        CASE WHEN jsonb_typeof(file_manifest) = 'array'
             THEN jsonb_array_length(file_manifest) <= 50
              AND octet_length(file_manifest::text) <= 524288
             ELSE FALSE END
    ),
    ADD CONSTRAINT swarm_templates_blob_shape CHECK (
        CASE
          WHEN jsonb_typeof(file_manifest) <> 'array' THEN FALSE
          WHEN jsonb_array_length(file_manifest) = 0 THEN
               blob_key = '' AND bundle_sha256 = '' AND bundle_bytes = 0
          ELSE blob_key <> '' AND bundle_sha256 <> ''
               AND bundle_bytes BETWEEN 1 AND 4399530
        END
    ),
    ADD CONSTRAINT swarm_templates_bundle_digest CHECK (
        bundle_sha256 = '' OR bundle_sha256 ~ '^[a-f0-9]{64}$'
    ),
    ADD CONSTRAINT swarm_templates_seed_digest CHECK (
        seed_sha256 ~ '^[a-f0-9]{64}$'
    ),
    ADD CONSTRAINT swarm_templates_blob_key_shape CHECK (
        blob_key = '' OR (
            bundle_sha256 <> ''
            AND octet_length(blob_key) BETWEEN 1 AND 512
            AND blob_key ~ '^[a-z0-9][a-z0-9._/-]*$'
            AND position('..' in blob_key) = 0
            AND position('//' in blob_key) = 0
            AND right(blob_key, 1) <> '/'
            AND right(blob_key, 72) = '/' || bundle_sha256 || '.bundle'
        )
    ),
    ADD CONSTRAINT swarm_templates_implicit_network_is_default CHECK (
        network_explicit OR network =
          '{"access":"enabled","allowed_domains":[],"blocked_domains":[]}'::jsonb
    );

-- Existing v4 rows were written before this bit existed, so they keep the safe
-- "explicit" value; only rows created after this point default to implicit.
ALTER TABLE swarm_environment_templates
    ALTER COLUMN network_explicit SET DEFAULT FALSE;

CREATE TABLE swarm_environment_applications (
    logical_env_id TEXT PRIMARY KEY
        REFERENCES swarm_bindings(logical_env_id) ON DELETE CASCADE,
    environment_template_id TEXT COLLATE "C" NOT NULL,
    seed_sha256 TEXT NOT NULL,
    files JSONB NOT NULL DEFAULT '[]'::jsonb,
    CONSTRAINT swarm_env_app_namespace CHECK (left(logical_env_id, 8) = 'env_tpl_'),
    CONSTRAINT swarm_env_app_identity CHECK (
        octet_length(environment_template_id) BETWEEN 1 AND 64
        AND seed_sha256 ~ '^[a-f0-9]{64}$'
    ),
    CONSTRAINT swarm_env_app_files_shape CHECK (
        CASE WHEN jsonb_typeof(files) = 'array'
             THEN jsonb_array_length(files) <= 50
              AND octet_length(files::text) <= 524288
             ELSE FALSE END
    )
);

-- D1 installs the final shape; D3 is the first writer of a non-NULL value.
ALTER TABLE swarm_automations
    ADD COLUMN target_environment_template_id TEXT COLLATE "C",
    ADD CONSTRAINT swarm_automations_template_fk
        FOREIGN KEY (target_environment_template_id)
        REFERENCES swarm_environment_templates(id) ON DELETE RESTRICT,
    ADD CONSTRAINT swarm_automations_template_matches_target CHECK (
        target_environment_template_id IS NOT DISTINCT FROM
            (target_json #>> '{environment,environment_template_id}')
    ),
    ADD CONSTRAINT swarm_automations_template_is_hosted CHECK (
        target_environment_template_id IS NULL OR COALESCE(
            (target_json->>'type' = 'new_session'
             AND target_json #>> '{environment,type}' = 'openai_hosted'
             AND target_json #>> '{environment,environment_id}' IS NULL), FALSE)
    );

CREATE INDEX swarm_automations_by_target_template
    ON swarm_automations (target_environment_template_id, id)
    WHERE target_environment_template_id IS NOT NULL;
