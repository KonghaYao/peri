use std::collections::BTreeMap;

use super::mcp;
use super::observability;
use super::provider;
use super::ConfigurationError;
use super::ConfigurationField;
use super::ConfigurationInputs;
use super::ConfigurationScope;
use super::SourceIdentity;
use super::DOMAINS;

#[test]
fn workspace_snapshot_rejects_duplicate_meta_harness_targets() {
    let directory = tempfile::tempdir().unwrap();
    let scope = ConfigurationScope::try_new(
        directory.path().join("project"),
        directory.path().join("home/settings.json"),
    )
    .unwrap();
    let inputs = ConfigurationInputs {
        workspace: Some(
            r#"{"config":{"meta_harness":{"13_skills":true,"13_skills":false}}}"#.into(),
        ),
        ..Default::default()
    };
    let error = crate::ConfigurationSnapshot::resolve(scope, inputs).unwrap_err();
    assert!(error
        .to_string()
        .contains("duplicate meta_harness key '13_skills'"));
}

#[test]
fn configuration_errors_preserve_original_parser_causes() {
    use std::error::Error;
    let error =
        super::parse_document(Some("{\n\"token\": "), SourceIdentity::GlobalFile).unwrap_err();
    assert!(error.to_string().contains("line 2"));
    assert!(error.source().unwrap().to_string().contains("EOF"));
}

#[test]
fn every_domain_has_one_shape_and_environment_collection_follows_it() {
    let fields = [
        ConfigurationField::Settings,
        ConfigurationField::McpServers,
        ConfigurationField::McpCache,
        ConfigurationField::BuiltinMcp,
        ConfigurationField::Provider,
        ConfigurationField::Observability,
        ConfigurationField::Ui,
        ConfigurationField::Resources,
        ConfigurationField::Betas,
    ];
    for field in fields {
        assert_eq!(
            DOMAINS
                .iter()
                .filter(|domain| domain.field == field)
                .count(),
            1,
            "每个配置领域必须有且仅有一份来源声明"
        );
    }
    assert_eq!(DOMAINS.len(), fields.len());
    let keys = super::environment_keys();
    assert!(keys.contains(&mcp::MCP_CACHE_ENV));
    assert!(keys.contains(&mcp::MCP_BUILTIN_ENV));
    {
        let provider_and_observability_keys = provider::ENVIRONMENT_KEYS
            .iter()
            .chain(observability::ENVIRONMENT_KEYS);
        for key in provider_and_observability_keys {
            assert!(keys.contains(key), "缺少具名环境来源 {key}");
        }
    }
    assert!(keys.windows(2).all(|pair| pair[0] < pair[1]));
}

#[test]
fn provenance_uses_declared_sources_for_each_domain() {
    let inputs = ConfigurationInputs {
        global: Some("{}".into()),
        global_mcp: Some("{}".into()),
        workspace: Some("{}".into()),
        project: Some("{}".into()),
        environment: BTreeMap::from([
            (mcp::MCP_CACHE_ENV.into(), "off".into()),
            (mcp::MCP_BUILTIN_ENV.into(), "off".into()),
        ]),
    };
    let directory = tempfile::tempdir().unwrap();
    let scope = ConfigurationScope::try_new(
        directory.path().join("project"),
        directory.path().join("home/settings.json"),
    )
    .unwrap();
    let snapshot = crate::ConfigurationSnapshot::resolve(scope, inputs).unwrap();
    assert_eq!(
        snapshot.explain(ConfigurationField::McpCache).contributors,
        vec![
            SourceIdentity::Defaults,
            SourceIdentity::GlobalMcpFile,
            SourceIdentity::ProjectMcpFile,
            SourceIdentity::Environment(mcp::MCP_CACHE_ENV.into()),
        ]
    );
    assert_eq!(
        snapshot
            .explain(ConfigurationField::BuiltinMcp)
            .contributors,
        vec![
            SourceIdentity::Defaults,
            SourceIdentity::Environment(mcp::MCP_BUILTIN_ENV.into()),
        ]
    );
    assert_eq!(
        snapshot.explain(ConfigurationField::Settings).contributors,
        vec![
            SourceIdentity::Defaults,
            SourceIdentity::GlobalFile,
            SourceIdentity::WorkspaceFile,
        ]
    );
    assert_eq!(
        snapshot.explain(ConfigurationField::Betas).contributors,
        vec![
            SourceIdentity::Defaults,
            SourceIdentity::GlobalFile,
            SourceIdentity::WorkspaceFile,
        ],
        "flag 覆盖的参与来源是 global + workspace"
    );
    assert!(!snapshot.builtin_mcp_enabled());
}

/// settings 来源的非法观测值把错误定位到 global 文档，并保留结构化原因。
#[test]
fn invalid_observability_settings_value_maps_to_global_file() {
    use crate::observability::{ConfigValueSource, LangfuseConfigError};
    let directory = tempfile::tempdir().unwrap();
    let scope = ConfigurationScope::try_new(
        directory.path().join("project"),
        directory.path().join("home/settings.json"),
    )
    .unwrap();
    let inputs = ConfigurationInputs {
        global: Some(r#"{"langfuse":{"prepare_max_in_flight":0}}"#.into()),
        workspace: None,
        global_mcp: None,
        project: None,
        environment: BTreeMap::new(),
    };
    let error = crate::ConfigurationSnapshot::resolve(scope, inputs).unwrap_err();
    assert!(matches!(
        &error,
        ConfigurationError::InvalidInput {
            source_identity: SourceIdentity::GlobalFile,
            domain: "observability",
            ..
        }
    ));
    let cause = std::error::Error::source(&error)
        .and_then(|cause| cause.downcast_ref::<LangfuseConfigError>())
        .expect("原因链保留结构化解析错误");
    assert!(matches!(
        cause,
        LangfuseConfigError::Invalid {
            key: "prepare_max_in_flight",
            origin: ConfigValueSource::Settings,
            ..
        }
    ));
}
