use super::{
    issue_id, AGENT_ID_PREFIX, AUTOMATION_ID_PREFIX, AUTOMATION_INVOCATION_ID_PREFIX,
    ENVIRONMENT_TEMPLATE_ID_PREFIX,
};

#[test]
fn every_resource_prefix_mints_a_uuid_v7_suffix() {
    for prefix in [
        AGENT_ID_PREFIX,
        ENVIRONMENT_TEMPLATE_ID_PREFIX,
        AUTOMATION_ID_PREFIX,
        AUTOMATION_INVOCATION_ID_PREFIX,
    ] {
        let id = issue_id(prefix);
        let suffix = id
            .strip_prefix(prefix)
            .unwrap_or_else(|| panic!("{id} must start with {prefix}"));
        let parsed = uuid::Uuid::parse_str(suffix).expect("uuid suffix");
        assert_eq!(parsed.get_version_num(), 7, "{id}");
        assert_eq!(parsed.to_string(), suffix, "{id}");
    }
}

#[test]
fn ids_are_distinct() {
    assert_ne!(issue_id(AGENT_ID_PREFIX), issue_id(AGENT_ID_PREFIX));
}
