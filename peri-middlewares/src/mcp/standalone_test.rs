use std::path::PathBuf;

use peri_acp_types::builtin_mcp::BUILTIN_RESERVED_INSTANCE_NAMES;

use super::super::builtin::standalone::StandaloneFactory;

#[test]
fn unknown_instance_is_rejected() {
    let error = match StandaloneFactory::try_new("sandbox", PathBuf::from("."), false) {
        Ok(_) => panic!("unknown instance must be rejected"),
        Err(error) => error.to_string(),
    };
    assert!(error.contains("unknown builtin MCP instance: sandbox"));
    for name in BUILTIN_RESERVED_INSTANCE_NAMES.iter() {
        assert!(error.contains(name), "error should list {name}: {error}");
    }
}

#[tokio::test]
async fn standalone_only_builds_capabilities_without_project_authority() {
    for name in BUILTIN_RESERVED_INSTANCE_NAMES.iter() {
        if *name == "board" {
            assert!(StandaloneFactory::try_new(name, PathBuf::from("."), false).is_err());
            continue;
        }
        let factory = StandaloneFactory::try_new(name, PathBuf::from("."), false)
            .unwrap_or_else(|error| panic!("{name} factory: {error}"));
        factory
            .create()
            .unwrap_or_else(|error| panic!("{name} handler: {error}"));
    }
}
