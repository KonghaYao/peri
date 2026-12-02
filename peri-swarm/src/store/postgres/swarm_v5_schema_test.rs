use super::{check_matches, normalize_definition, CheckSpec, CHECK_SPECS, TEMPLATE_MATCHES_TARGET};

fn check(name: &str) -> &CheckSpec {
    CHECK_SPECS.iter().find(|spec| spec.name == name).unwrap()
}

#[test]
fn normalization_preserves_token_boundaries_quotes_and_grouping() {
    assert_eq!(
        normalize_definition("CHECK (\n \"left\"(logical_env_id, 8) = 'env_tpl_'::text)"),
        normalize_definition("CHECK(\"left\"(logical_env_id,8) = 'env_tpl_'::text)")
    );
    for (lhs, rhs) in [
        ("('a  b')", "('a b')"),
        ("('it''s')", "('its')"),
        ("(\"a  b\")", "(\"a b\")"),
        ("a IS NOT NULL", "a IS NOTNULL"),
        ("a AND (b OR c)", "(a AND b) OR c"),
    ] {
        assert_ne!(normalize_definition(lhs), normalize_definition(rhs));
    }
}

#[test]
fn check_shape_accepts_postgres_case_between_and_distinct_deparses() {
    assert!(check_matches(
        check("swarm_templates_blob_shape"),
        "CHECK (
        CASE
            WHEN jsonb_typeof(file_manifest) <> 'array'::text THEN false
            WHEN jsonb_array_length(file_manifest) = 0 THEN blob_key = ''::text AND bundle_sha256 = ''::text AND bundle_bytes = 0
            ELSE blob_key <> ''::text AND bundle_sha256 <> ''::text AND bundle_bytes >= 1 AND bundle_bytes <= 4399530
        END)"
    ));
    assert!(check_matches(
        check(TEMPLATE_MATCHES_TARGET),
        "CHECK (NOT target_environment_template_id IS DISTINCT FROM (target_json #>> '{environment,environment_template_id}'::text[]))"
    ));
}

#[test]
fn check_shape_accepts_position_deparse_but_not_reversed_arguments() {
    let spec = check("swarm_templates_blob_key_shape");
    let deparsed = |first| {
        format!(
            r#"CHECK (blob_key = ''::text OR bundle_sha256 <> ''::text AND octet_length(blob_key) >= 1 AND octet_length(blob_key) <= 512 AND blob_key ~ '^[a-z0-9][a-z0-9._/-]*$'::text AND {first} = 0 AND "position"(blob_key, '//'::text) = 0 AND "right"(blob_key, 1) <> '/'::text AND "right"(blob_key, 72) = (('/'::text || bundle_sha256) || '.bundle'::text))"#,
        )
    };
    assert!(check_matches(
        spec,
        &deparsed(r#""position"(blob_key, '..'::text)"#)
    ));
    assert!(!check_matches(
        spec,
        &deparsed(r#""position"('..'::text, blob_key)"#)
    ));
}

#[test]
fn check_shape_refuses_weaker_alternatives_and_changed_literals() {
    let spec = check("swarm_env_app_namespace");
    for definition in [
        r#"CHECK ("left"(logical_env_id, 8) = 'env_tpl_'::text OR logical_env_id <> ''::text)"#,
        r#"CHECK ("left"(logical_env_id, 8) = 'env_tpl_'::text OR NULL::boolean)"#,
        r#"CHECK ("left"(logical_env_id, 8) = 'ENV_tpl_'::text)"#,
        r#"CHECK ("left"(logical_env_id, 8) = 'env_tpl_ '::text)"#,
    ] {
        assert!(!check_matches(spec, definition));
    }
    let spec = check("swarm_templates_blob_key_shape");
    let regrouped = spec
        .definition
        .replacen("CHECK (blob_key", "CHECK ((blob_key", 1)
        .replacen(
            "OR bundle_sha256 <> ''::text",
            "OR bundle_sha256 <> ''::text)",
            1,
        );
    assert!(!check_matches(spec, &regrouped));
}
