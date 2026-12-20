//! 共享依赖分析：在 `${VAR}` 展开前读取原始模板（设计 §9.2）。

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use peri_acp_types::plugin::{
    ConfigSource, McpRegistryInputDecl, McpRegistryInstallRef, McpServerConfig,
};

use super::tree::DiagnosticScope;

/// 宿主环境存在性（只问「有没有 / 是否非空」，不取回秘密值）。
pub trait EnvPresence: Send + Sync {
    fn is_present_nonempty(&self, name: &str) -> bool;
}

/// 进程环境实现。
#[derive(Debug, Default, Clone, Copy)]
pub struct ProcessEnv;

impl EnvPresence for ProcessEnv {
    fn is_present_nonempty(&self, name: &str) -> bool {
        std::env::var(name)
            .map(|value| !value.is_empty())
            .unwrap_or(false)
    }
}

/// 测试 / 注入用的环境表（值只用于存在性，诊断输出不带回）。
#[derive(Debug, Default, Clone)]
pub struct MapEnv {
    pub entries: BTreeMap<String, String>,
}

impl EnvPresence for MapEnv {
    fn is_present_nonempty(&self, name: &str) -> bool {
        self.entries
            .get(name)
            .is_some_and(|value| !value.is_empty())
    }
}

/// `${VAR}` 引用分类。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TemplateRefKind {
    /// 宿主环境变量。
    HostEnv {
        name: String,
        required: bool,
        secret: bool,
        /// 相对实例的 JSON Pointer 或字段路径说明。
        target: String,
        /// 手写模板推断（非 x-registry.inputs）。
        inferred: bool,
    },
    PluginRoot,
    PluginData,
    UserConfig {
        key: String,
    },
}

/// 单项依赖分析结果（不含任何秘密值）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnalyzedDependency {
    pub kind: TemplateRefKind,
    pub present: bool,
}

/// npm / Node 可发现性（静态 PATH 查找，不启动进程）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeDiscoverability {
    pub node_found: bool,
    pub npx_found: bool,
    pub node_path: Option<PathBuf>,
    pub npx_path: Option<PathBuf>,
}

/// HTTP 结构检查结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpStructureCheck {
    pub url_ok: bool,
    pub url_message: String,
    pub header_issues: Vec<(String, String)>,
}

/// 单实例依赖分析汇总。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DependencyAnalysis {
    pub refs: Vec<AnalyzedDependency>,
    pub runtime: Option<RuntimeDiscoverability>,
    pub http: Option<HttpStructureCheck>,
    pub npm_install: Option<(String, String)>,
}

impl DependencyAnalysis {
    /// 阻塞启动的必需宿主依赖名（仅名字）。
    #[must_use]
    pub fn missing_required_host_envs(&self) -> Vec<String> {
        self.refs
            .iter()
            .filter_map(|item| match &item.kind {
                TemplateRefKind::HostEnv { name, required, .. } if *required && !item.present => {
                    Some(name.clone())
                }
                _ => None,
            })
            .collect()
    }

    /// 普通实例准入跳过理由（脱敏，仅名字）。
    #[must_use]
    pub fn blocking_skip_reason(&self) -> Option<String> {
        let missing = self.missing_required_host_envs();
        if !missing.is_empty() {
            return Some(format!(
                "missing required environment variable(s): {}",
                missing.join(", ")
            ));
        }
        if let Some(runtime) = &self.runtime {
            let mut parts = Vec::new();
            if !runtime.node_found {
                parts.push("Node.js");
            }
            if !runtime.npx_found {
                parts.push("npx");
            }
            if !parts.is_empty() {
                return Some(format!(
                    "required runtime not discoverable on PATH: {}",
                    parts.join(", ")
                ));
            }
        }
        if let Some(http) = &self.http {
            if !http.url_ok {
                return Some(http.url_message.clone());
            }
        }
        None
    }
}

/// 从原始配置提取并判定依赖（**不**调用 `expand_env_vars`）。
pub fn analyze_dependencies(config: &McpServerConfig, env: &dyn EnvPresence) -> DependencyAnalysis {
    let input_index = input_decl_index(config);
    let mut refs = collect_template_refs(config, &input_index);
    // 以 inputs 声明补齐模板中未出现但已声明的项（失效映射仍可见）。
    for (name, decl) in &input_index {
        if refs
            .iter()
            .any(|r| matches!(&r.kind, TemplateRefKind::HostEnv { name: n, .. } if n == name))
        {
            continue;
        }
        refs.push(AnalyzedDependency {
            kind: TemplateRefKind::HostEnv {
                name: name.clone(),
                required: decl.required,
                secret: decl.secret,
                target: decl.target.clone(),
                inferred: false,
            },
            present: env.is_present_nonempty(name),
        });
    }
    for item in &mut refs {
        if let TemplateRefKind::HostEnv { name, .. } = &item.kind {
            item.present = env.is_present_nonempty(name);
        } else {
            // 插件占位符是否可用由调用方上下文决定；静态默认记为未知存在性。
            item.present = false;
        }
    }

    let runtime = if is_npx_command(config) {
        Some(discover_node_npx())
    } else {
        None
    };

    let http = if config.url.is_some() {
        Some(check_http_structure(config))
    } else {
        None
    };

    let npm_install = config.x_registry.as_ref().and_then(|x| match &x.install {
        McpRegistryInstallRef::Npm {
            identifier,
            version,
            ..
        } => Some((identifier.clone(), version.clone())),
        _ => None,
    });

    DependencyAnalysis {
        refs,
        runtime,
        http,
        npm_install,
    }
}

fn input_decl_index(config: &McpServerConfig) -> BTreeMap<String, McpRegistryInputDecl> {
    let mut map = BTreeMap::new();
    if let Some(x) = &config.x_registry {
        for input in &x.inputs {
            map.insert(input.env.clone(), input.clone());
        }
    }
    map
}

fn collect_template_refs(
    config: &McpServerConfig,
    inputs: &BTreeMap<String, McpRegistryInputDecl>,
) -> Vec<AnalyzedDependency> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();

    let mut push_from = |raw: &str, target: &str| {
        for name in extract_template_vars(raw) {
            if !seen.insert(name.clone()) {
                continue;
            }
            out.push(classify_ref(&name, target, inputs));
        }
    };

    if let Some(command) = &config.command {
        push_from(command, "/command");
    }
    if let Some(args) = &config.args {
        for (index, arg) in args.iter().enumerate() {
            push_from(arg, &format!("/args/{index}"));
        }
    }
    if let Some(env_map) = &config.env {
        for (key, value) in env_map {
            push_from(value, &format!("/env/{key}"));
        }
    }
    if let Some(url) = &config.url {
        push_from(url, "/url");
    }
    if let Some(headers) = &config.headers {
        for (key, value) in headers {
            push_from(value, &format!("/headers/{key}"));
        }
    }
    out
}

fn classify_ref(
    name: &str,
    target: &str,
    inputs: &BTreeMap<String, McpRegistryInputDecl>,
) -> AnalyzedDependency {
    if name == "CLAUDE_PLUGIN_ROOT" {
        return AnalyzedDependency {
            kind: TemplateRefKind::PluginRoot,
            present: false,
        };
    }
    if name == "CLAUDE_PLUGIN_DATA" {
        return AnalyzedDependency {
            kind: TemplateRefKind::PluginData,
            present: false,
        };
    }
    if let Some(key) = name.strip_prefix("user_config.") {
        return AnalyzedDependency {
            kind: TemplateRefKind::UserConfig {
                key: key.to_string(),
            },
            present: false,
        };
    }
    if let Some(decl) = inputs.get(name) {
        return AnalyzedDependency {
            kind: TemplateRefKind::HostEnv {
                name: name.to_string(),
                required: decl.required,
                secret: decl.secret,
                target: if decl.target.is_empty() {
                    target.to_string()
                } else {
                    decl.target.clone()
                },
                inferred: false,
            },
            present: false,
        };
    }
    // 手写 / 未声明可选性：保守按必需，并标记由模板推断。
    AnalyzedDependency {
        kind: TemplateRefKind::HostEnv {
            name: name.to_string(),
            required: true,
            secret: false,
            target: target.to_string(),
            inferred: true,
        },
        present: false,
    }
}

/// 提取 `${VAR}` 变量名；不展开、不求值。
pub fn extract_template_vars(input: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '$' && chars.peek() == Some(&'{') {
            chars.next();
            let name: String = chars.by_ref().take_while(|&ch| ch != '}').collect();
            if !name.is_empty() {
                names.push(name);
            }
        }
    }
    names
}

fn is_npx_command(config: &McpServerConfig) -> bool {
    match config.command.as_deref() {
        Some(cmd) => {
            let base = Path::new(cmd)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(cmd);
            base == "npx" || base == "npx.cmd" || base == "npx.exe"
        }
        None => matches!(
            config.x_registry.as_ref().map(|x| &x.install),
            Some(McpRegistryInstallRef::Npm { .. })
        ),
    }
}

/// 在 PATH 上查找可执行文件存在性（不 spawn）。
pub fn discover_node_npx() -> RuntimeDiscoverability {
    let node = find_on_path("node");
    let npx = find_on_path("npx");
    RuntimeDiscoverability {
        node_found: node.is_some(),
        npx_found: npx.is_some(),
        node_path: node,
        npx_path: npx,
    }
}

fn find_on_path(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if is_executable(&candidate) {
            return Some(candidate);
        }
        #[cfg(windows)]
        {
            let with_exe = dir.join(format!("{name}.exe"));
            if is_executable(&with_exe) {
                return Some(with_exe);
            }
            let with_cmd = dir.join(format!("{name}.cmd"));
            if is_executable(&with_cmd) {
                return Some(with_cmd);
            }
        }
    }
    None
}

fn is_executable(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .map(|meta| meta.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn check_http_structure(config: &McpServerConfig) -> HttpStructureCheck {
    let mut header_issues = Vec::new();
    let url_raw = config.url.as_deref().unwrap_or("");
    let (url_ok, url_message) = validate_url_template(url_raw);

    if let Some(headers) = &config.headers {
        for (name, value) in headers {
            if let Some(issue) = validate_header_template(name, value) {
                header_issues.push((name.clone(), issue));
            }
        }
    }

    HttpStructureCheck {
        url_ok,
        url_message,
        header_issues,
    }
}

fn validate_url_template(raw: &str) -> (bool, String) {
    if raw.trim().is_empty() {
        return (false, "HTTP url template is empty".into());
    }
    // 用占位符替换 `${VAR}` 再做结构检查，避免读取真实环境值。
    let structural = replace_templates_with_placeholder(raw, "placeholder");
    match url::Url::parse(&structural) {
        Ok(parsed) => {
            if parsed.scheme() != "http" && parsed.scheme() != "https" {
                (
                    false,
                    format!(
                        "HTTP url template scheme must be http/https (got `{}`)",
                        parsed.scheme()
                    ),
                )
            } else if parsed.host_str().is_none() {
                (false, "HTTP url template is missing host".into())
            } else {
                (true, "URL template structure is valid".into())
            }
        }
        Err(_) => (
            false,
            "HTTP url template is not a valid URL structure".into(),
        ),
    }
}

fn validate_header_template(name: &str, value: &str) -> Option<String> {
    let lower = name.to_ascii_lowercase();
    if lower == "authorization" {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return Some("Authorization header template is empty".into());
        }
        // Bearer ${TOKEN} / 纯模板均允许；禁止明显的换行注入。
        if value.contains('\n') || value.contains('\r') {
            return Some("Authorization header template contains newline".into());
        }
    }
    if value.contains('\n') || value.contains('\r') {
        return Some(format!("header `{name}` template contains newline"));
    }
    None
}

fn replace_templates_with_placeholder(input: &str, placeholder: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '$' && chars.peek() == Some(&'{') {
            chars.next();
            let _name: String = chars.by_ref().take_while(|&ch| ch != '}').collect();
            result.push_str(placeholder);
        } else {
            result.push(c);
        }
    }
    result
}

pub fn scope_from_source(source: Option<&ConfigSource>) -> DiagnosticScope {
    match source {
        Some(ConfigSource::Global(_)) => DiagnosticScope::Global,
        Some(ConfigSource::Project(_)) => DiagnosticScope::Project,
        Some(ConfigSource::Plugin) => DiagnosticScope::Plugin,
        Some(ConfigSource::Builtin { .. }) => DiagnosticScope::Builtin,
        Some(ConfigSource::BoardStdio) => DiagnosticScope::Global,
        Some(ConfigSource::Acp) => DiagnosticScope::Acp,
        Some(ConfigSource::WorkspaceRemote) => DiagnosticScope::WorkspaceRemote,
        None => DiagnosticScope::Unknown,
    }
}
