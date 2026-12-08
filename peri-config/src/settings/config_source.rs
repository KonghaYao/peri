use super::{
    fmt, Arc, ConfigurationScope, ConfigurationSnapshot, ConfigurationSource, ConfigurationSystem,
    Debug, Error, Formatter, McpConfigurationSource, Path, PathBuf, PeriConfig, Value,
};

#[derive(Debug, Error)]
pub enum SettingsError {
    #[error("configuration input I/O failed: {0}")]
    Input(#[from] std::io::Error),
    #[error("configuration JSON must be a valid object")]
    InvalidJson,
    #[error("configuration JSON failed: {0}")]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Resolution(#[from] crate::ConfigurationError),
    #[error("configuration authority unavailable; reload the configuration source")]
    AuthorityUnavailable,
    #[error("Global configuration changed; restart Peri before saving workspace settings")]
    GlobalBaselineChanged,
    #[error("configuration revision conflict; reload before saving")]
    Conflict,
}

pub type Result<Output> = std::result::Result<Output, SettingsError>;

pub(super) struct FixedLayoutSource {
    pub(super) workspace: Option<PathBuf>,
    pub(super) project: Option<PathBuf>,
    pub(super) injected_global: Option<String>,
}

impl ConfigurationSource for FixedLayoutSource {
    fn collect(&self, scope: &ConfigurationScope) -> std::io::Result<crate::ConfigurationInputs> {
        crate::source::collect_with_layout_and_global(
            scope,
            self.workspace.as_deref(),
            self.project.as_deref(),
            self.injected_global.as_deref(),
        )
    }

    fn write_if_unchanged(
        &self,
        path: &Path,
        expected: Option<&str>,
        content: &str,
    ) -> std::io::Result<bool> {
        if self.injected_global.is_some() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "injected settings are read-only",
            ));
        }
        McpConfigurationSource.write_if_unchanged(path, expected, content)
    }
}

#[must_use]
pub fn config_path() -> PathBuf {
    crate::io::global_config_path()
}

pub fn set_global_config_path(path: Option<PathBuf>) {
    crate::io::set_global_config_path(path);
}

pub(super) fn workspace_config_path_at(cwd: &Path, global_path: &Path) -> Result<Option<PathBuf>> {
    let path = crate::assembly::workspace_settings_path(cwd);
    if !crate::io::exists(&path)? || crate::io::same_file(&path, global_path)? {
        return Ok(None);
    }
    Ok(Some(path))
}

pub fn workspace_config_path() -> Option<PathBuf> {
    let cwd = crate::io::current_dir().ok()?;
    workspace_config_path_at(&cwd, &config_path()).unwrap_or_else(|error| {
        tracing::warn!(error = %error, "工作区配置路径探测失败");
        None
    })
}

pub struct ConfigSource {
    pub(super) global_path: PathBuf,
    pub(super) workspace_path: Option<PathBuf>,
    pub(super) cwd: PathBuf,
    pub(super) global: PeriConfig,
    pub(super) merged: PeriConfig,
    pub(super) raw_global: Option<String>,
    pub(super) raw_workspace: Option<String>,
    pub(super) layout_error: Option<SettingsError>,
    pub(super) authority: Option<ConfigurationSystem>,
    pub(super) scope: Option<ConfigurationScope>,
}

impl Debug for ConfigSource {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ConfigSource")
            .field("global_path", &self.global_path)
            .field("workspace_path", &self.workspace_path)
            .field("cwd", &self.cwd)
            .field("raw_global", &self.raw_global)
            .field("raw_workspace", &self.raw_workspace)
            .finish_non_exhaustive()
    }
}

impl ConfigSource {
    pub fn load_at(cwd: &Path, global_path: PathBuf) -> Result<Self> {
        let workspace_path = workspace_config_path_at(cwd, &global_path)?;
        Self::load_layout(
            cwd,
            global_path,
            workspace_path,
            Some(crate::assembly::project_mcp_path(cwd)),
            None,
        )
    }

    /// Resolve a complete settings document supplied by a trusted process launcher.
    /// This source never reads or writes global/workspace settings files.
    pub fn load_injected_at(cwd: &Path, global_path: PathBuf, settings: String) -> Result<Self> {
        Self::load_layout(
            cwd,
            global_path,
            None,
            Some(crate::assembly::project_mcp_path(cwd)),
            Some(settings),
        )
    }

    pub(super) fn load_layout(
        cwd: &Path,
        global_path: PathBuf,
        workspace_path: Option<PathBuf>,
        project_path: Option<PathBuf>,
        injected_global: Option<String>,
    ) -> Result<Self> {
        let scope = ConfigurationScope::try_new(cwd.to_owned(), global_path.clone())?;
        let authority = ConfigurationSystem::new(Arc::new(FixedLayoutSource {
            workspace: workspace_path.clone(),
            project: project_path,
            injected_global,
        }));
        let snapshot = authority.resolve(scope.clone())?;
        Ok(Self {
            global_path,
            workspace_path,
            cwd: cwd.to_owned(),
            global: snapshot.global_settings().clone(),
            merged: snapshot.settings().clone(),
            raw_global: snapshot.inputs().global.clone(),
            raw_workspace: snapshot.inputs().workspace.clone(),
            layout_error: None,
            authority: Some(authority),
            scope: Some(scope),
        })
    }

    pub fn load() -> Result<Self> {
        let cwd = crate::io::current_dir()?;
        Self::load_at(&cwd, config_path())
    }

    #[must_use]
    pub fn load_lenient() -> Self {
        match crate::io::current_dir() {
            Ok(cwd) => Self::load_at_lenient(&cwd, config_path()),
            Err(error) => {
                tracing::warn!(error = %error, "无法获取当前工作目录，配置不可写");
                let global_path = config_path();
                let (global, raw_global) = load_with_raw(&global_path).unwrap_or_else(|error| {
                    tracing::warn!(path = %global_path.display(), error = %error, "全局配置解析失败，按空配置继续");
                    (PeriConfig::default(), None)
                });
                Self {
                    global_path,
                    workspace_path: None,
                    cwd: PathBuf::new(),
                    merged: global.clone(),
                    global,
                    raw_global,
                    raw_workspace: None,
                    layout_error: Some(error.into()),
                    authority: None,
                    scope: None,
                }
            }
        }
    }

    pub fn load_standalone(path: PathBuf) -> Result<Self> {
        let path = if path.is_absolute() {
            path
        } else {
            crate::io::current_dir()?.join(path)
        };
        let cwd = crate::io::current_dir()?;
        Self::load_layout(&cwd, path, None, None, None)
    }

    /// Resolve one inline settings document without reading settings or project files.
    /// The path only identifies the configuration scope; this source is read-only.
    pub fn load_standalone_inline_at(
        cwd: &Path,
        global_path: PathBuf,
        settings: String,
    ) -> Result<Self> {
        Self::load_layout(cwd, global_path, None, None, Some(settings))
    }

    #[must_use]
    pub fn load_at_lenient(cwd: &Path, global_path: PathBuf) -> Self {
        let authority_error = match Self::load_at(cwd, global_path.clone()) {
            Ok(source) => return source,
            Err(error) => error,
        };
        let (workspace_path, layout_error) = match workspace_config_path_at(cwd, &global_path) {
            Ok(path) => (path, None),
            Err(error) => {
                tracing::warn!(error = %error, "工作区配置路径探测失败，配置不可写");
                (None, Some(error))
            }
        };
        let (global, raw_global) = load_with_raw(&global_path).unwrap_or_else(|error| {
            tracing::warn!(path = %global_path.display(), error = %error, "全局配置解析失败，按空配置继续");
            (PeriConfig::default(), None)
        });
        let (workspace, raw_workspace) = match workspace_path.as_deref() {
            Some(path) => match load_with_raw(path) {
                Ok((workspace, raw)) => (Some(workspace), raw),
                Err(error) => {
                    tracing::warn!(error = %error, "工作区配置解析失败，按空配置继续");
                    (None, None)
                }
            },
            None => (None, None),
        };
        let mut merged = global.clone();
        if let Some(workspace) = &workspace {
            merged.config.merge_overrides(workspace.config.clone());
        }
        Self {
            global_path,
            workspace_path,
            cwd: cwd.to_owned(),
            global,
            merged,
            raw_global,
            raw_workspace,
            layout_error: layout_error.or(Some(authority_error)),
            authority: None,
            scope: None,
        }
    }

    #[must_use]
    pub fn global_path(&self) -> &Path {
        &self.global_path
    }

    pub fn workspace_path(&self) -> Option<&Path> {
        self.workspace_path.as_deref()
    }

    #[must_use]
    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    pub fn raw_global(&self) -> Option<&str> {
        self.raw_global.as_deref()
    }

    /// Resource policy from this selected source, including a lenient source
    /// without a published snapshot. Missing or invalid source data has no
    /// trustworthy policy and must be handled by the caller explicitly.
    pub fn resource_configuration(&self) -> Option<crate::resources::ResourceConfiguration> {
        if let Some(snapshot) = self.snapshot() {
            return Some(*snapshot.resources());
        }
        let document: Value = serde_json::from_str(self.raw_global.as_deref()?).ok()?;
        Some(crate::resources::resolve(&document))
    }

    pub fn raw_workspace(&self) -> Option<&str> {
        self.raw_workspace.as_deref()
    }

    /// Beta flag 有效值投影 from this selected source.
    ///
    /// **只**从已发布快照投影：没有快照（lenient / authority 不可用 / scope 未解析）
    /// 时返回空投影（一切按 false）——设计「快照缺失、未覆盖与未知 id 一律按 false，
    /// 配置面不可用不得导致能力意外开启」的字面口径，不按内存草稿视图回升。
    /// 有快照时不重读文件。
    #[must_use]
    pub fn beta_flags(&self) -> crate::betas::BetaFlags {
        self.snapshot()
            .map(|snapshot| snapshot.flags().clone())
            .unwrap_or_default()
    }

    #[must_use]
    pub fn is_workspace(&self) -> bool {
        self.workspace_path.is_some()
    }

    #[must_use]
    pub fn global_config(&self) -> &PeriConfig {
        &self.global
    }

    #[must_use]
    pub fn loaded_merged(&self) -> PeriConfig {
        self.snapshot()
            .map(|snapshot| snapshot.settings().clone())
            .unwrap_or_else(|| self.merged.clone())
    }

    pub fn snapshot(&self) -> Option<Arc<ConfigurationSnapshot>> {
        self.authority.as_ref()?.current(self.scope.as_ref()?)
    }

    pub fn reload_merged(&self) -> Result<PeriConfig> {
        if self.layout_error.is_some() {
            return Err(SettingsError::AuthorityUnavailable);
        }
        if let (Some(authority), Some(scope)) = (&self.authority, &self.scope) {
            return Ok(authority.resolve(scope.clone())?.settings().clone());
        }
        Err(SettingsError::AuthorityUnavailable)
    }

    pub fn save(
        &self,
        expected_revision: crate::ConfigurationRevision,
        merged: &PeriConfig,
    ) -> Result<Arc<ConfigurationSnapshot>> {
        let (authority, scope) = self.writable_authority()?;
        Ok(authority.update(scope, expected_revision, merged)?)
    }

    /// Resolve the snapshot [`Self::save`] would publish without writing the target.
    ///
    /// Callers validate the accepted projection before committing a candidate;
    /// the subsequent save still rechecks the revision, so a racing writer
    /// surfaces as a conflict instead of a stale write.
    pub fn preview(
        &self,
        expected_revision: crate::ConfigurationRevision,
        merged: &PeriConfig,
    ) -> Result<Arc<ConfigurationSnapshot>> {
        let (authority, scope) = self.writable_authority()?;
        Ok(authority.preview_update(scope, expected_revision, merged)?)
    }

    /// 预览全局单项 MCP 变更（不写盘）。
    pub fn preview_global_mcp_server(
        &self,
        expected_revision: crate::ConfigurationRevision,
        change: &crate::GlobalMcpServerChange,
    ) -> Result<crate::GlobalMcpServerPreview> {
        let (authority, scope) = self.writable_authority()?;
        Ok(authority.preview_global_mcp_server(scope, expected_revision, change)?)
    }

    /// 应用全局单项 MCP 变更并发布快照。
    pub fn apply_global_mcp_server(
        &self,
        expected_revision: crate::ConfigurationRevision,
        change: &crate::GlobalMcpServerChange,
    ) -> Result<Arc<ConfigurationSnapshot>> {
        let (authority, scope) = self.writable_authority()?;
        Ok(authority.apply_global_mcp_server(scope, expected_revision, change)?)
    }

    pub(super) fn writable_authority(&self) -> Result<(&ConfigurationSystem, &ConfigurationScope)> {
        if self.layout_error.is_some() {
            return Err(SettingsError::AuthorityUnavailable);
        }
        if let (Some(authority), Some(scope), Some(snapshot)) =
            (&self.authority, &self.scope, self.snapshot())
        {
            if self.workspace_path.is_some() && snapshot.global_settings() != &self.global {
                return Err(SettingsError::GlobalBaselineChanged);
            }
            return Ok((authority, scope));
        }
        Err(SettingsError::AuthorityUnavailable)
    }
}

pub fn load() -> Result<PeriConfig> {
    Ok(ConfigSource::load()?.loaded_merged())
}

pub fn load_from(path: &Path) -> Result<PeriConfig> {
    load_with_raw(path).map(|(config, _)| config)
}

pub(super) fn load_with_raw(path: &Path) -> Result<(PeriConfig, Option<String>)> {
    if !crate::io::exists(path)? {
        return Ok((PeriConfig::default(), None));
    }
    let content = crate::io::read_text(path)?;
    let document: Value = serde_json::from_str(&content).map_err(SettingsError::Json)?;
    if !document.is_object() {
        return Err(SettingsError::InvalidJson);
    }
    crate::app::warn_legacy_compact_keys(&document);
    crate::app::warn_unknown_profile_slots(&document);
    let mut config: PeriConfig = serde_json::from_str(&content).map_err(SettingsError::Json)?;
    config.config.validate_overrides();
    Ok((config, Some(content)))
}

pub fn save_to(config: &PeriConfig, path: &Path) -> Result<()> {
    let raw = match crate::io::read_text(path) {
        Ok(content) => Some(content),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    save_preserving_siblings(config, path, raw.as_deref())
}

pub(super) fn save_preserving_siblings(
    config: &PeriConfig,
    path: &Path,
    raw: Option<&str>,
) -> Result<()> {
    let mut serialized = serde_json::to_value(config).map_err(SettingsError::Json)?;
    if let (Some(raw), Some(serialized)) = (raw, serialized.as_object_mut()) {
        let existing: Value = serde_json::from_str(raw).map_err(SettingsError::Json)?;
        let Value::Object(mut existing) = existing else {
            return Err(SettingsError::InvalidJson);
        };
        for key in serialized.keys() {
            existing.remove(key);
        }
        existing.extend(serialized.clone());
        *serialized = existing;
    }
    let content = serde_json::to_string_pretty(&serialized).map_err(SettingsError::Json)?;
    if !crate::io::write_text_if_unchanged(path, raw, &content)? {
        return Err(SettingsError::Conflict);
    }
    Ok(())
}
