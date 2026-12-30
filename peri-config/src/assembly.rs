//! The configuration entity: its sources, domain merge rules and consumer projections.
//! Source adapters collect bytes; this module alone assembles their meaning.

use std::collections::HashMap;
use std::path::Path;
use std::path::PathBuf;

use peri_acp_types::plugin::{ConfigSource, McpServerConfig};
use serde_json::Value;

use crate::app::PeriConfig;
use crate::betas;
use crate::betas::BetaFlags;
use crate::mcp;
use crate::mcp::McpConfigFile;
use crate::observability;
use crate::observability::LangfuseConfig;
use crate::provider;
use crate::provider::ResolvedProvider;
use crate::resources;
use crate::resources::ResourceConfiguration;
use crate::system::ConfigurationError;
use crate::system::ConfigurationField;
use crate::system::ConfigurationInputs;
use crate::system::ConfigurationRevision;
use crate::system::ConfigurationScope;
use crate::system::FieldExplanation;
use crate::system::SourceIdentity;
use crate::ui::TuiConfig;

#[derive(Clone, Copy)]
enum Source {
    Global,
    GlobalMcp,
    Workspace,
    // Added only by mcp_with_plugins; the base snapshot has no discovered plugin input.
    PluginMcp,
    ProjectMcp,
    Environment(&'static [&'static str]),
}

struct DomainShape {
    field: ConfigurationField,
    sources: &'static [Source],
    merge_rule: &'static str,
}

// Declare source participation once. Domain-specific merge functions below implement these
// rules; this table also drives input collection and the public provenance explanation.
const DOMAINS: &[DomainShape] = &[
    DomainShape {
        field: ConfigurationField::Settings,
        sources: &[Source::Global, Source::Workspace],
        merge_rule: "workspace overrides by domain rules; profiles replace as a unit",
    },
    DomainShape {
        field: ConfigurationField::McpServers,
        sources: &[Source::GlobalMcp, Source::PluginMcp, Source::ProjectMcp],
        merge_rule: "global < plugin < project; manual namespaces deduplicate plugins",
    },
    DomainShape {
        field: ConfigurationField::McpCache,
        sources: &[
            Source::GlobalMcp,
            Source::ProjectMcp,
            Source::Environment(&[mcp::MCP_CACHE_ENV]),
        ],
        merge_rule: "any false disables; true never relaxes another source",
    },
    DomainShape {
        field: ConfigurationField::BuiltinMcp,
        sources: &[Source::Environment(&[mcp::MCP_BUILTIN_ENV])],
        merge_rule: "off/0 disables runtime builtin injection; absent or unknown enables",
    },
    DomainShape {
        field: ConfigurationField::Provider,
        sources: &[
            Source::Global,
            Source::Workspace,
            Source::Environment(provider::ENVIRONMENT_KEYS),
        ],
        merge_rule: "settings profiles first; environment provider is fallback only",
    },
    DomainShape {
        field: ConfigurationField::Observability,
        sources: &[
            Source::Global,
            Source::Environment(observability::ENVIRONMENT_KEYS),
        ],
        merge_rule: "global settings then named environment overrides",
    },
    DomainShape {
        field: ConfigurationField::Ui,
        sources: &[Source::Global, Source::Workspace],
        merge_rule: "workspace overrides by domain rules; profiles replace as a unit",
    },
    DomainShape {
        field: ConfigurationField::Resources,
        sources: &[Source::Global],
        merge_rule: "global nested disableBundledSkills precedes top-level; default false",
    },
    DomainShape {
        field: ConfigurationField::Betas,
        sources: &[Source::Global, Source::Workspace],
        merge_rule:
            "per flag id merge; workspace wins (explicit false closes global true); default false",
    },
];

pub(crate) fn workspace_settings_path(cwd: &Path) -> PathBuf {
    cwd.join(".peri/settings.json")
}

pub(crate) fn project_mcp_path(cwd: &Path) -> PathBuf {
    cwd.join(".mcp.json")
}

pub(crate) fn environment_keys() -> Vec<&'static str> {
    let mut keys: Vec<_> = DOMAINS
        .iter()
        .flat_map(|domain| domain.sources)
        .filter_map(|source| match source {
            Source::Environment(keys) => Some(*keys),
            _ => None,
        })
        .flatten()
        .copied()
        .collect();
    keys.sort_unstable();
    keys.dedup();
    keys
}

pub(crate) fn explain(
    field: ConfigurationField,
    revision: ConfigurationRevision,
    inputs: &ConfigurationInputs,
) -> FieldExplanation {
    let shape = DOMAINS
        .iter()
        .find(|domain| domain.field == field)
        .expect("every configuration field has a domain shape");
    let mut contributors = vec![SourceIdentity::Defaults];
    for source in shape.sources {
        match source {
            Source::Global if inputs.global.is_some() => {
                contributors.push(SourceIdentity::GlobalFile);
            }
            Source::GlobalMcp if inputs.global_mcp.is_some() => {
                contributors.push(SourceIdentity::GlobalMcpFile);
            }
            Source::Workspace if inputs.workspace.is_some() => {
                contributors.push(SourceIdentity::WorkspaceFile);
            }
            Source::ProjectMcp if inputs.project.is_some() => {
                contributors.push(SourceIdentity::ProjectMcpFile);
            }
            Source::PluginMcp => {} // No plugin source is present in ConfigurationInputs.
            Source::Environment(keys) => contributors.extend(
                keys.iter()
                    .filter(|key| inputs.environment.contains_key(**key))
                    .map(|key| SourceIdentity::Environment((*key).to_owned())),
            ),
            _ => {}
        }
    }
    FieldExplanation {
        field,
        revision,
        contributors,
        rule: shape.merge_rule,
    }
}

pub(crate) struct ResolvedConfiguration {
    pub settings: PeriConfig,
    pub global_settings: PeriConfig,
    pub mcp: McpConfigFile,
    pub provider: Option<ResolvedProvider>,
    pub observability: LangfuseConfig,
    pub ui: TuiConfig,
    pub resources: ResourceConfiguration,
    pub betas: BetaFlags,
}

pub(crate) fn resolve(
    scope: &ConfigurationScope,
    inputs: &ConfigurationInputs,
) -> Result<ResolvedConfiguration, ConfigurationError> {
    let global = parse_document(inputs.global.as_deref(), SourceIdentity::GlobalFile)?;
    let workspace = parse_document(inputs.workspace.as_deref(), SourceIdentity::WorkspaceFile)?;
    let global_settings = parse_settings(
        &global,
        inputs.global.as_deref(),
        SourceIdentity::GlobalFile,
    )?;
    let mut settings = global_settings.clone();
    if inputs.workspace.is_some() {
        let overrides = parse_settings(
            &workspace,
            inputs.workspace.as_deref(),
            SourceIdentity::WorkspaceFile,
        )?;
        settings.config.merge_overrides(overrides.config);
    }
    let mcp = resolve_mcp(scope, inputs, &HashMap::new())?;
    // Persistence validation: provider-level defects reject the document, an unfinished
    // profile capacity gap only leaves the effective provider unavailable.
    let provider =
        provider::try_resolve_snapshot(&settings, &inputs.environment).map_err(|error| {
            ConfigurationError::InvalidInput {
                cause: Box::new(error),
                source_identity: if workspace.get("config").is_some_and(|config| {
                    ["providers", "profiles", "active_alias"]
                        .iter()
                        .any(|key| config.get(*key).is_some())
                }) {
                    SourceIdentity::WorkspaceFile
                } else {
                    SourceIdentity::GlobalFile
                },
                domain: "provider",
            }
        })?;
    // 新观测键的胜出值非法时拒绝整个快照，并按实际来源定位：settings 来自 global 文档，
    // 环境来自具名变量本身。
    let observability = observability::resolve(&global, &inputs.environment).map_err(|error| {
        let source_identity = match &error {
            observability::LangfuseConfigError::Invalid { key, origin, .. } => match origin {
                observability::ConfigValueSource::Settings => SourceIdentity::GlobalFile,
                observability::ConfigValueSource::Environment => {
                    SourceIdentity::Environment((*key).to_owned())
                }
            },
        };
        ConfigurationError::InvalidInput {
            cause: Box::new(error),
            source_identity,
            domain: "observability",
        }
    })?;
    let ui = TuiConfig::from_extra(&settings.config.extra);
    let resources = resources::resolve(&global);
    // beta flag 投影由**合并后** settings 派生（workspace 覆盖已生效），来源层对照
    // 同一 scope 的 global 层。
    let betas = betas::resolve(&global_settings, &settings);
    Ok(ResolvedConfiguration {
        settings,
        global_settings,
        mcp,
        provider,
        observability,
        ui,
        resources,
        betas,
    })
}

pub(crate) fn resolve_mcp(
    scope: &ConfigurationScope,
    inputs: &ConfigurationInputs,
    plugins: &HashMap<String, McpServerConfig>,
) -> Result<McpConfigFile, ConfigurationError> {
    let global = parse_document(inputs.global_mcp.as_deref(), SourceIdentity::GlobalMcpFile)?;
    let project = parse_document(inputs.project.as_deref(), SourceIdentity::ProjectMcpFile)?;
    let mut global =
        mcp::parse_project(&global).map_err(|error| ConfigurationError::InvalidInput {
            cause: Box::new(error),
            source_identity: SourceIdentity::GlobalMcpFile,
            domain: "MCP",
        })?;
    let mut project =
        mcp::parse_project(&project).map_err(|error| ConfigurationError::InvalidInput {
            cause: Box::new(error),
            source_identity: SourceIdentity::ProjectMcpFile,
            domain: "MCP",
        })?;
    mcp::validate_config(&global).map_err(|error| ConfigurationError::InvalidInput {
        cause: Box::new(error),
        source_identity: SourceIdentity::GlobalMcpFile,
        domain: "MCP",
    })?;
    mcp::validate_config(&project).map_err(|error| ConfigurationError::InvalidInput {
        cause: Box::new(error),
        source_identity: SourceIdentity::ProjectMcpFile,
        domain: "MCP",
    })?;
    let global_source = mcp::global_mcp_path(&scope.global_settings);
    for server in global.mcp_servers.values_mut() {
        server.source = Some(ConfigSource::Global(global_source.clone()));
    }
    for server in project.mcp_servers.values_mut() {
        server.source = Some(ConfigSource::Project(project_mcp_path(&scope.cwd)));
    }
    mcp::resolve_from_files(&global, &project, plugins, &inputs.environment).map_err(|error| {
        ConfigurationError::InvalidInput {
            cause: Box::new(error),
            source_identity: if plugins.is_empty() {
                SourceIdentity::Environment(mcp::MCP_CACHE_ENV.to_owned())
            } else {
                SourceIdentity::Defaults
            },
            domain: if plugins.is_empty() {
                "MCP cache"
            } else {
                "MCP plugin inputs"
            },
        }
    })
}

pub(crate) fn parse_document(
    content: Option<&str>,
    source_identity: SourceIdentity,
) -> Result<Value, ConfigurationError> {
    match content {
        None => Ok(serde_json::json!({})),
        Some(content) => {
            let document: Value = serde_json::from_str(content).map_err(|error| {
                ConfigurationError::InvalidInput {
                    cause: Box::new(error),
                    source_identity: source_identity.clone(),
                    domain: "JSON",
                }
            })?;
            if !document.is_object() {
                return Err(ConfigurationError::InvalidInput {
                    source_identity,
                    domain: "JSON object",
                    cause: Box::new(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "expected a JSON object",
                    )),
                });
            }
            Ok(document)
        }
    }
}

fn parse_settings(
    document: &Value,
    raw: Option<&str>,
    source_identity: SourceIdentity,
) -> Result<PeriConfig, ConfigurationError> {
    crate::app::warn_legacy_compact_keys(document);
    crate::app::warn_unknown_profile_slots(document);
    let mut config: PeriConfig = serde_json::from_str(raw.unwrap_or("{}")).map_err(|error| {
        ConfigurationError::InvalidInput {
            cause: Box::new(error),
            source_identity,
            domain: "settings",
        }
    })?;
    config.config.validate_overrides();
    Ok(config)
}

#[cfg(test)]
#[path = "assembly_test.rs"]
mod tests;
