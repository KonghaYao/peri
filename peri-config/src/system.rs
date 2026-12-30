use std::collections::BTreeMap;
use std::collections::HashMap;
use std::fmt;
use std::fmt::{Debug, Formatter};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::app::PeriConfig;
use crate::assembly;
use crate::betas::BetaFlags;
use crate::mcp::McpCachePolicy;
use crate::mcp::McpConfigFile;
use crate::mcp_global_write::{
    apply_registry_change, apply_server_change, GlobalMcpServerChange, GlobalMcpServerPreview,
    McpRegistrySourceChange,
};
use crate::mcp_registries::{effective_mcp_registries, McpRegistrySourceConfig};
use crate::observability::LangfuseConfig;
use crate::provider::ResolvedProvider;
use crate::resources::ResourceConfiguration;
use crate::source::ConfigurationSource;
use crate::source::McpConfigurationSource;
use crate::ui::TuiConfig;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ConfigurationScope {
    pub cwd: PathBuf,
    pub global_settings: PathBuf,
}

impl ConfigurationScope {
    /// Binds configuration lookup to absolute workspace and global settings paths.
    /// Relative paths return `InvalidScope`, so later resolution cannot depend on
    /// the process working directory changing.
    pub fn try_new(cwd: PathBuf, global_settings: PathBuf) -> Result<Self, ConfigurationError> {
        let scope = Self {
            cwd,
            global_settings,
        };
        scope.validate()?;
        Ok(scope)
    }

    fn validate(&self) -> Result<(), ConfigurationError> {
        if !self.cwd.is_absolute() || !self.global_settings.is_absolute() {
            return Err(ConfigurationError::InvalidScope);
        }
        Ok(())
    }
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigurationInputs {
    pub global: Option<String>,
    #[serde(default)]
    pub global_mcp: Option<String>,
    pub workspace: Option<String>,
    pub project: Option<String>,
    pub environment: BTreeMap<String, String>,
}

impl fmt::Debug for ConfigurationInputs {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ConfigurationInputs")
            .field("global", &self.global)
            .field("global_mcp", &self.global_mcp.is_some())
            .field("workspace", &self.workspace)
            .field("project", &self.project)
            .field("environment", &self.environment)
            .finish()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct ConfigurationRevision([u8; 32]);

impl fmt::Debug for ConfigurationRevision {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("ConfigurationRevision(")?;
        for byte in self.0 {
            write!(formatter, "{byte:02x}")?;
        }
        formatter.write_str(")")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceIdentity {
    Defaults,
    GlobalFile,
    GlobalMcpFile,
    WorkspaceFile,
    ProjectMcpFile,
    Environment(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigurationField {
    Settings,
    McpServers,
    McpCache,
    BuiltinMcp,
    Provider,
    Observability,
    Ui,
    Resources,
    Betas,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldExplanation {
    pub field: ConfigurationField,
    pub revision: ConfigurationRevision,
    pub contributors: Vec<SourceIdentity>,
    pub rule: &'static str,
}

#[derive(Debug, Error)]
pub enum ConfigurationError {
    #[error("configuration scope requires absolute paths")]
    InvalidScope,
    #[error("configuration input I/O failed: {0}")]
    InputUnavailable(#[source] std::io::Error),
    #[error("invalid configuration in {source_identity:?} ({domain}): {cause}")]
    InvalidInput {
        source_identity: SourceIdentity,
        domain: &'static str,
        #[source]
        cause: Box<dyn std::error::Error + Send + Sync>,
    },
    #[error("configuration revision conflict; reload before saving")]
    Conflict,
    #[error("configuration scope has not been resolved")]
    UnresolvedScope,
    #[error("configuration update could not be serialized: {0}")]
    Serialization(#[source] serde_json::Error),
}

#[derive(Clone)]
pub struct ConfigurationSnapshot {
    scope: ConfigurationScope,
    revision: ConfigurationRevision,
    inputs: ConfigurationInputs,
    settings: PeriConfig,
    global_settings: PeriConfig,
    mcp: McpConfigFile,
    effective_provider: Option<ResolvedProvider>,
    observability: LangfuseConfig,
    ui: TuiConfig,
    resources: ResourceConfiguration,
    betas: BetaFlags,
}

impl fmt::Debug for ConfigurationSnapshot {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ConfigurationSnapshot")
            .field("scope", &self.scope)
            .field("revision", &self.revision)
            .field("inputs", &self.inputs)
            .field("settings", &self.settings)
            .field("global_settings", &self.global_settings)
            .field("mcp", &self.mcp)
            .field("effective_provider", &self.effective_provider)
            .field("observability", &self.observability)
            .field("ui", &self.ui)
            .field("resources", &self.resources)
            .field("betas", &self.betas)
            .finish()
    }
}

impl ConfigurationSnapshot {
    pub fn resolve(
        scope: ConfigurationScope,
        inputs: ConfigurationInputs,
    ) -> Result<Self, ConfigurationError> {
        scope.validate()?;
        let resolved = assembly::resolve(&scope, &inputs)?;
        let revision = revision_of(&scope, &inputs)?;
        Ok(Self {
            scope,
            revision,
            inputs,
            settings: resolved.settings,
            global_settings: resolved.global_settings,
            mcp: resolved.mcp,
            effective_provider: resolved.provider,
            observability: resolved.observability,
            ui: resolved.ui,
            resources: resolved.resources,
            betas: resolved.betas,
        })
    }

    #[must_use]
    pub fn scope(&self) -> &ConfigurationScope {
        &self.scope
    }

    #[must_use]
    pub fn revision(&self) -> ConfigurationRevision {
        self.revision
    }

    #[must_use]
    pub fn settings(&self) -> &PeriConfig {
        &self.settings
    }

    pub(crate) fn global_settings(&self) -> &PeriConfig {
        &self.global_settings
    }

    pub(crate) fn inputs(&self) -> &ConfigurationInputs {
        &self.inputs
    }

    #[must_use]
    pub fn mcp(&self) -> &McpConfigFile {
        &self.mcp
    }

    pub fn mcp_with_plugins(
        &self,
        plugins: &HashMap<String, peri_acp_types::plugin::McpServerConfig>,
    ) -> Result<McpConfigFile, ConfigurationError> {
        assembly::resolve_mcp(&self.scope, &self.inputs, plugins)
    }

    pub fn bare_mcp(&self) -> Result<McpConfigFile, ConfigurationError> {
        crate::mcp::resolve(
            &serde_json::json!({}),
            &serde_json::json!({}),
            &HashMap::new(),
            &self.inputs.environment,
        )
        .map_err(|error| ConfigurationError::InvalidInput {
            cause: Box::new(error),
            source_identity: SourceIdentity::Environment(crate::mcp::MCP_CACHE_ENV.to_owned()),
            domain: "MCP cache",
        })
    }

    #[must_use]
    pub fn cache_policy(&self) -> McpCachePolicy {
        McpCachePolicy::from_setting(self.mcp.mcp_cache)
    }

    pub fn provider(&self) -> Option<&ResolvedProvider> {
        self.effective_provider.as_ref()
    }

    #[must_use]
    pub fn observability(&self) -> &LangfuseConfig {
        &self.observability
    }

    #[must_use]
    pub fn ui(&self) -> &TuiConfig {
        &self.ui
    }

    #[must_use]
    pub fn resources(&self) -> &ResourceConfiguration {
        &self.resources
    }

    /// Beta flag 有效值投影（由合并后 settings 派生；未覆盖与未知 id 按 false）。
    #[must_use]
    pub fn flags(&self) -> &BetaFlags {
        &self.betas
    }

    #[must_use]
    pub fn builtin_mcp_enabled(&self) -> bool {
        crate::mcp::builtin_enabled(&self.inputs.environment)
    }

    #[must_use]
    pub fn builtin_assembly_mode(&self) -> peri_acp_types::builtin_mcp::BuiltinAssemblyMode {
        crate::mcp::builtin_assembly_mode(&self.inputs.environment)
    }

    /// 有效 Market 来源（未配置时含内置 official；不改写磁盘）。
    #[must_use]
    pub fn mcp_registries(&self) -> BTreeMap<String, McpRegistrySourceConfig> {
        effective_mcp_registries(&self.settings.config.mcp_registries)
    }

    #[must_use]
    pub fn explain(&self, field: ConfigurationField) -> FieldExplanation {
        assembly::explain(field, self.revision, &self.inputs)
    }
}

pub struct ConfigurationSystem {
    source: Arc<dyn ConfigurationSource>,
    snapshots: Mutex<HashMap<ConfigurationScope, Arc<ConfigurationSnapshot>>>,
    /// 串行化配置源 I/O 与发布，避免并发写互相覆盖；读路径不经过此锁。
    ///
    /// `snapshots` 只在读取或替换映射项的瞬间持有，不得跨越 `source` 调用。
    write_gate: Mutex<()>,
}

impl Debug for ConfigurationSystem {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ConfigurationSystem")
            .finish_non_exhaustive()
    }
}

impl Default for ConfigurationSystem {
    fn default() -> Self {
        Self::new(Arc::new(McpConfigurationSource))
    }
}

impl ConfigurationSystem {
    #[must_use]
    pub fn new(source: Arc<dyn ConfigurationSource>) -> Self {
        Self {
            source,
            snapshots: Mutex::new(HashMap::new()),
            write_gate: Mutex::new(()),
        }
    }

    pub fn resolve(
        &self,
        scope: ConfigurationScope,
    ) -> Result<Arc<ConfigurationSnapshot>, ConfigurationError> {
        scope.validate()?;
        let _writer = self
            .write_gate
            .lock()
            .expect("configuration writes must be serialized");
        let inputs = self
            .source
            .collect(&scope)
            .map_err(ConfigurationError::InputUnavailable)?;
        let snapshot = Arc::new(ConfigurationSnapshot::resolve(scope.clone(), inputs)?);
        self.snapshots
            .lock()
            .expect("configuration snapshots must not expose a partially completed update")
            .insert(scope, snapshot.clone());
        Ok(snapshot)
    }

    pub fn current(&self, scope: &ConfigurationScope) -> Option<Arc<ConfigurationSnapshot>> {
        self.snapshots
            .lock()
            .expect("configuration snapshots must not expose a partially completed update")
            .get(scope)
            .cloned()
    }

    pub fn explain(
        &self,
        scope: &ConfigurationScope,
        field: ConfigurationField,
    ) -> Result<FieldExplanation, ConfigurationError> {
        self.current(scope)
            .map(|snapshot| snapshot.explain(field))
            .ok_or(ConfigurationError::UnresolvedScope)
    }

    pub fn update(
        &self,
        scope: &ConfigurationScope,
        expected_revision: ConfigurationRevision,
        settings: &PeriConfig,
    ) -> Result<Arc<ConfigurationSnapshot>, ConfigurationError> {
        self.update_document(scope, expected_revision, |current, inputs| {
            settings_update_document(scope, current, inputs, settings)
        })
    }

    /// Resolve the snapshot an update would publish without writing the target file.
    ///
    /// Callers validate the accepted projection before committing a candidate (for
    /// example, that a setup wizard still has a usable provider). [`Self::update`]
    /// rechecks the revision, so a racing writer surfaces as a conflict instead of
    /// a stale write.
    pub fn preview_update(
        &self,
        scope: &ConfigurationScope,
        expected_revision: ConfigurationRevision,
        settings: &PeriConfig,
    ) -> Result<Arc<ConfigurationSnapshot>, ConfigurationError> {
        let _writer = self
            .write_gate
            .lock()
            .expect("configuration writes must be serialized");
        let current = self
            .snapshots
            .lock()
            .expect("configuration snapshots must not expose a partially completed update")
            .get(scope)
            .cloned()
            .ok_or(ConfigurationError::UnresolvedScope)?;
        if current.revision != expected_revision {
            return Err(ConfigurationError::Conflict);
        }
        let mut inputs = self
            .source
            .collect(scope)
            .map_err(ConfigurationError::InputUnavailable)?;
        if revision_of(scope, &inputs)? != expected_revision {
            return Err(ConfigurationError::Conflict);
        }
        settings_update_document(scope, &current, &mut inputs, settings)?;
        Ok(Arc::new(ConfigurationSnapshot::resolve(
            scope.clone(),
            inputs,
        )?))
    }

    pub fn update_mcp(
        &self,
        scope: &ConfigurationScope,
        expected_revision: ConfigurationRevision,
        config: &McpConfigFile,
    ) -> Result<Arc<ConfigurationSnapshot>, ConfigurationError> {
        self.update_document(scope, expected_revision, |_, inputs| {
            let project_path = assembly::project_mcp_path(&scope.cwd);
            for server in config.mcp_servers.values() {
                match &server.source {
                    None => {}
                    Some(peri_acp_types::plugin::ConfigSource::Project(path))
                        if path == &project_path => {}
                    _ => {
                        return Err(ConfigurationError::InvalidInput {
                            source_identity: SourceIdentity::ProjectMcpFile,
                            domain: "project MCP update cannot import non-project servers",
                            cause: Box::new(std::io::Error::new(
                                std::io::ErrorKind::InvalidInput,
                                "server source is not the current project",
                            )),
                        })
                    }
                }
            }
            let mut document = assembly::parse_document(
                inputs.project.as_deref(),
                SourceIdentity::ProjectMcpFile,
            )?;
            let encoded =
                serde_json::to_value(config).map_err(ConfigurationError::Serialization)?;
            document["mcpServers"] = encoded["mcpServers"].clone();
            if let Some(cache) = encoded.get("mcpCache") {
                document["mcpCache"] = cache.clone();
            } else if let Some(object) = document.as_object_mut() {
                object.remove("mcpCache");
            }
            let expected = inputs.project.clone();
            let content = serde_json::to_string_pretty(&document)
                .map_err(ConfigurationError::Serialization)?;
            inputs.project = Some(content.clone());
            Ok((assembly::project_mcp_path(&scope.cwd), expected, content))
        })
    }

    /// 预览全局单项 MCP 安装/更新/卸载（`.mcp.json` 顶层 `mcpServers`），不写盘。
    pub fn preview_global_mcp_server(
        &self,
        scope: &ConfigurationScope,
        expected_revision: ConfigurationRevision,
        change: &GlobalMcpServerChange,
    ) -> Result<GlobalMcpServerPreview, ConfigurationError> {
        let _writer = self
            .write_gate
            .lock()
            .expect("configuration writes must be serialized");
        let current = self
            .snapshots
            .lock()
            .expect("configuration snapshots must not expose a partially completed update")
            .get(scope)
            .cloned()
            .ok_or(ConfigurationError::UnresolvedScope)?;
        if current.revision != expected_revision {
            return Err(ConfigurationError::Conflict);
        }
        let inputs = self
            .source
            .collect(scope)
            .map_err(ConfigurationError::InputUnavailable)?;
        if revision_of(scope, &inputs)? != expected_revision {
            return Err(ConfigurationError::Conflict);
        }
        let mut document =
            assembly::parse_document(inputs.global_mcp.as_deref(), SourceIdentity::GlobalMcpFile)?;
        apply_server_change(&mut document, change)
    }

    /// 应用全局单项 MCP 变更：CAS 修订 + 原始字节不变才落盘到 `.mcp.json`；失败不发布快照。
    pub fn apply_global_mcp_server(
        &self,
        scope: &ConfigurationScope,
        expected_revision: ConfigurationRevision,
        change: &GlobalMcpServerChange,
    ) -> Result<Arc<ConfigurationSnapshot>, ConfigurationError> {
        self.update_document(scope, expected_revision, |_, inputs| {
            let mut document = assembly::parse_document(
                inputs.global_mcp.as_deref(),
                SourceIdentity::GlobalMcpFile,
            )?;
            apply_server_change(&mut document, change)?;
            let expected = inputs.global_mcp.clone();
            let content = serde_json::to_string_pretty(&document)
                .map_err(ConfigurationError::Serialization)?;
            inputs.global_mcp = Some(content.clone());
            Ok((
                crate::mcp::global_mcp_path(&scope.global_settings),
                expected,
                content,
            ))
        })
    }

    /// 预览 `config.mcpRegistries` 变更（不写盘）。
    pub fn preview_mcp_registries(
        &self,
        scope: &ConfigurationScope,
        expected_revision: ConfigurationRevision,
        change: &McpRegistrySourceChange,
    ) -> Result<BTreeMap<String, McpRegistrySourceConfig>, ConfigurationError> {
        let _writer = self
            .write_gate
            .lock()
            .expect("configuration writes must be serialized");
        let current = self
            .snapshots
            .lock()
            .expect("configuration snapshots must not expose a partially completed update")
            .get(scope)
            .cloned()
            .ok_or(ConfigurationError::UnresolvedScope)?;
        if current.revision != expected_revision {
            return Err(ConfigurationError::Conflict);
        }
        let inputs = self
            .source
            .collect(scope)
            .map_err(ConfigurationError::InputUnavailable)?;
        if revision_of(scope, &inputs)? != expected_revision {
            return Err(ConfigurationError::Conflict);
        }
        let mut document =
            assembly::parse_document(inputs.global.as_deref(), SourceIdentity::GlobalFile)?;
        apply_registry_change(&mut document, change)
    }

    /// 应用 `config.mcpRegistries` 启用/禁用/移除/覆盖；CAS 保护。
    pub fn apply_mcp_registries(
        &self,
        scope: &ConfigurationScope,
        expected_revision: ConfigurationRevision,
        change: &McpRegistrySourceChange,
    ) -> Result<Arc<ConfigurationSnapshot>, ConfigurationError> {
        self.update_document(scope, expected_revision, |_, inputs| {
            let mut document =
                assembly::parse_document(inputs.global.as_deref(), SourceIdentity::GlobalFile)?;
            apply_registry_change(&mut document, change)?;
            let expected = inputs.global.clone();
            let content = serde_json::to_string_pretty(&document)
                .map_err(ConfigurationError::Serialization)?;
            inputs.global = Some(content.clone());
            Ok((scope.global_settings.clone(), expected, content))
        })
    }

    fn update_document(
        &self,
        scope: &ConfigurationScope,
        expected_revision: ConfigurationRevision,
        changes: impl FnOnce(
            &ConfigurationSnapshot,
            &mut ConfigurationInputs,
        ) -> Result<(PathBuf, Option<String>, String), ConfigurationError>,
    ) -> Result<Arc<ConfigurationSnapshot>, ConfigurationError> {
        let _writer = self
            .write_gate
            .lock()
            .expect("configuration writes must be serialized");
        let current = self
            .snapshots
            .lock()
            .expect("configuration snapshots must not expose a partially completed update")
            .get(scope)
            .cloned()
            .ok_or(ConfigurationError::UnresolvedScope)?;
        if current.revision != expected_revision {
            return Err(ConfigurationError::Conflict);
        }
        let mut inputs = self
            .source
            .collect(scope)
            .map_err(ConfigurationError::InputUnavailable)?;
        if revision_of(scope, &inputs)? != expected_revision {
            return Err(ConfigurationError::Conflict);
        }
        let (path, expected, content) = changes(&current, &mut inputs)?;
        let next = Arc::new(ConfigurationSnapshot::resolve(scope.clone(), inputs)?);
        if !self
            .source
            .write_if_unchanged(&path, expected.as_deref(), &content)
            .map_err(ConfigurationError::InputUnavailable)?
        {
            return Err(ConfigurationError::Conflict);
        }
        let mut snapshots = self
            .snapshots
            .lock()
            .expect("configuration snapshots must not expose a partially completed update");
        snapshots.retain(|other_scope, _| {
            other_scope.global_settings != scope.global_settings || other_scope == scope
        });
        snapshots.insert(scope.clone(), next.clone());
        Ok(next)
    }
}

/// Build the target document for a settings update and install it in `inputs`.
///
/// Shared by the committing and preview paths so both resolve exactly the same
/// candidate; only the caller decides whether the resulting bytes are written.
fn settings_update_document(
    scope: &ConfigurationScope,
    current: &ConfigurationSnapshot,
    inputs: &mut ConfigurationInputs,
    settings: &PeriConfig,
) -> Result<(PathBuf, Option<String>, String), ConfigurationError> {
    let workspace = inputs.workspace.is_some();
    let layer = if workspace {
        PeriConfig {
            schema: settings.schema.clone(),
            config: settings
                .config
                .extract_overrides(&current.global_settings.config),
        }
    } else {
        settings.clone()
    };
    let content = if workspace {
        &mut inputs.workspace
    } else {
        &mut inputs.global
    };
    let mut document = assembly::parse_document(
        content.as_deref(),
        if workspace {
            SourceIdentity::WorkspaceFile
        } else {
            SourceIdentity::GlobalFile
        },
    )?;
    let encoded = serde_json::to_value(layer).map_err(ConfigurationError::Serialization)?;
    let mut settings_document = encoded["config"].clone();
    if workspace {
        // 工作区设置保留 MCP / Registry 域原文，仅相对全局写差异。
        for key in ["mcpServers", "mcpCache", "mcpRegistries"] {
            if let Some(original) = document.get("config").and_then(|config| config.get(key)) {
                settings_document[key] = original.clone();
            } else if let Some(object) = settings_document.as_object_mut() {
                object.remove(key);
            }
        }
    } else {
        // 全局设置硬切移除旧 MCP 字段；`mcpRegistries` 仍归设置域保留。
        if let Some(original) = document
            .get("config")
            .and_then(|config| config.get("mcpRegistries"))
        {
            settings_document["mcpRegistries"] = original.clone();
        } else if let Some(object) = settings_document.as_object_mut() {
            object.remove("mcpRegistries");
        }
        if let Some(object) = settings_document.as_object_mut() {
            object.remove("mcpServers");
            object.remove("mcpCache");
        }
        if let Some(root) = document.as_object_mut() {
            root.remove("mcpServers");
            root.remove("mcpCache");
        }
    }
    document["config"] = settings_document;
    if !workspace || document.get("$schema").is_none() {
        if let Some(schema) = encoded.get("$schema") {
            document["$schema"] = schema.clone();
        }
    }
    let expected = content.clone();
    *content =
        Some(serde_json::to_string_pretty(&document).map_err(ConfigurationError::Serialization)?);
    let path = if workspace {
        assembly::workspace_settings_path(&scope.cwd)
    } else {
        scope.global_settings.clone()
    };
    Ok((path, expected, content.clone().expect("encoded document")))
}

fn revision_of(
    scope: &ConfigurationScope,
    inputs: &ConfigurationInputs,
) -> Result<ConfigurationRevision, ConfigurationError> {
    let encoded = serde_json::to_vec(inputs).map_err(ConfigurationError::Serialization)?;
    let mut digest = Sha256::new();
    digest.update(b"peri-configuration-v1");
    for path in [&scope.cwd, &scope.global_settings] {
        let bytes = path.as_os_str().as_encoded_bytes();
        digest.update((bytes.len() as u64).to_le_bytes());
        digest.update(bytes);
    }
    digest.update(encoded);
    Ok(ConfigurationRevision(digest.finalize().into()))
}

#[cfg(test)]
#[path = "system_test.rs"]
mod tests;
