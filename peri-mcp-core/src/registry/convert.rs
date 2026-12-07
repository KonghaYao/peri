//! ServerDetail → InstallPlan / McpServerConfig 纯转换（设计 §4–§5）。

use std::collections::HashMap;

use peri_acp_types::plugin::{
    McpRegistryInputDecl, McpRegistryInstallRef, McpRegistryProvenance, McpServerConfig,
};
use thiserror::Error;

use crate::registry::lifecycle::{parse_lifecycle_status, RegistryLifecycleStatus};
use crate::registry::types::{
    RegistryEnvironmentVariable, RegistryHeader, RegistryPackage, RegistryRemote,
    RegistryServerDetail, RegistryServerJson,
};

/// 公共 npm 源（包未声明 `registryBaseUrl` 时显式写入 argv，保证预览=实际）。
pub const DEFAULT_NPM_REGISTRY: &str = "https://registry.npmjs.org";

/// 可安装计划（纯数据；不执行命令、不写配置）。
#[derive(Debug, Clone)]
pub struct InstallPlan {
    /// 建议本地实例名 = `server.name` 最后一段。
    pub suggested_instance_name: String,
    pub config: McpServerConfig,
    pub lifecycle: RegistryLifecycleStatus,
    /// 未被选中的候选及原因（含选中前跳过的项）。
    pub rejections: Vec<CandidateRejection>,
}

/// 候选拒绝记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidateRejection {
    pub kind: CandidateKind,
    pub reason: String,
}

/// 候选来源。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CandidateKind {
    Package { index: usize },
    Remote { index: usize },
}

/// 转换失败。
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ConvertError {
    #[error("server is deleted; new installs are blocked")]
    Deleted,
    #[error("no supported install candidate")]
    NoSupportedCandidate { rejections: Vec<CandidateRejection> },
}

/// 建议本地实例名：取 `server.name` 最后一个 `/` 之后的片段。
pub fn suggested_instance_name(server_name: &str) -> String {
    server_name
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(server_name)
        .to_string()
}

/// 将详情转为安装计划。`registry_base_url` 须已是规范化目录基址。
pub fn convert_server_detail(
    detail: &RegistryServerDetail,
    registry_base_url: &str,
) -> Result<InstallPlan, ConvertError> {
    let lifecycle = parse_lifecycle_status(detail.meta.as_ref());
    if lifecycle.blocks_install() {
        return Err(ConvertError::Deleted);
    }

    let mut rejections = Vec::new();
    let server = &detail.server;

    // 候选顺序：packages[] 中 npm+stdio（数组序）→ remotes[] 中 streamable-http（数组序）。
    for (index, package) in server.packages.iter().enumerate() {
        match try_convert_npm_package(package, server, registry_base_url) {
            Ok(config) => {
                return Ok(InstallPlan {
                    suggested_instance_name: suggested_instance_name(&server.name),
                    config,
                    lifecycle,
                    rejections,
                });
            }
            Err(reason) => rejections.push(CandidateRejection {
                kind: CandidateKind::Package { index },
                reason,
            }),
        }
    }

    for (index, remote) in server.remotes.iter().enumerate() {
        match try_convert_http_remote(remote, server, registry_base_url) {
            Ok(config) => {
                return Ok(InstallPlan {
                    suggested_instance_name: suggested_instance_name(&server.name),
                    config,
                    lifecycle,
                    rejections,
                });
            }
            Err(reason) => rejections.push(CandidateRejection {
                kind: CandidateKind::Remote { index },
                reason,
            }),
        }
    }

    Err(ConvertError::NoSupportedCandidate { rejections })
}

fn try_convert_npm_package(
    package: &RegistryPackage,
    server: &RegistryServerJson,
    registry_base_url: &str,
) -> Result<McpServerConfig, String> {
    if package.registry_type != "npm" {
        return Err(format!(
            "unsupported registryType `{}` (Phase 1 only npm)",
            package.registry_type
        ));
    }

    let transport = package
        .transport
        .as_ref()
        .map(|t| t.transport_type.as_str())
        .unwrap_or("");
    if transport != "stdio" {
        return Err(format!(
            "unsupported package transport `{transport}` (Phase 1 only stdio)"
        ));
    }

    if package.file_sha256.as_ref().is_some_and(|s| !s.is_empty()) {
        return Err("fileSha256 integrity is declared but cannot be verified".into());
    }

    match package.runtime_hint.as_deref() {
        None | Some("npx") => {}
        Some(other) => {
            return Err(format!(
                "unsupported runtimeHint `{other}` (Phase 1 only npx)"
            ));
        }
    }

    if !is_valid_npm_package_name(&package.identifier) {
        return Err(format!(
            "invalid npm package identifier `{}`",
            package.identifier
        ));
    }

    let version = package
        .version
        .as_deref()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| "npm package version is missing".to_string())?;
    if !is_exact_npm_version(version) {
        return Err(format!(
            "npm package version `{version}` is not an exact version"
        ));
    }

    if !package.package_arguments.is_empty() {
        return Err("packageArguments are not supported in Phase 1".into());
    }

    ensure_runtime_arguments_supported(&package.runtime_arguments)?;

    let npm_registry = package
        .registry_base_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_NPM_REGISTRY);

    let mut args = vec!["-y".to_string()];
    args.push(npm_registry_arg(&package.identifier, npm_registry));
    args.push(format!("{}@{version}", package.identifier));

    let (env, inputs) = map_environment_variables(&package.environment_variables)?;

    Ok(blank_config(
        Some("npx".into()),
        Some(args),
        env,
        None,
        None,
        McpRegistryProvenance {
            registry: registry_base_url.to_string(),
            name: server.name.clone(),
            version: server.version.clone(),
            install: McpRegistryInstallRef::Npm {
                registry_base_url: npm_registry.to_string(),
                identifier: package.identifier.clone(),
                version: version.to_string(),
            },
            inputs,
        },
    ))
}

fn try_convert_http_remote(
    remote: &RegistryRemote,
    server: &RegistryServerJson,
    registry_base_url: &str,
) -> Result<McpServerConfig, String> {
    if remote.remote_type != "streamable-http" {
        return Err(format!(
            "unsupported remote type `{}` (Phase 1 only streamable-http)",
            remote.remote_type
        ));
    }

    if remote.url.trim().is_empty() {
        return Err("remote url is empty".into());
    }
    // URL 模板：Phase 1 仅接受无 `{var}` 的固定地址，或后续可扩展；
    // 设计示例 URL 无变量。含换行则拒绝。
    if remote.url.contains('\n') || remote.url.contains('\r') {
        return Err("remote url contains newline".into());
    }
    if brace_vars_in(&remote.url).next().is_some() {
        return Err("URL template variables are not supported in Phase 1 convert".into());
    }

    let mut headers = HashMap::new();
    let mut inputs = Vec::new();

    for header in &remote.headers {
        let mapped = map_header(header, &mut inputs)?;
        if let Some((name, value)) = mapped {
            headers.insert(name, value);
        }
    }

    let headers = if headers.is_empty() {
        None
    } else {
        Some(headers)
    };

    Ok(blank_config(
        None,
        None,
        None,
        Some(remote.url.clone()),
        headers,
        McpRegistryProvenance {
            registry: registry_base_url.to_string(),
            name: server.name.clone(),
            version: server.version.clone(),
            install: McpRegistryInstallRef::StreamableHttp {
                url: remote.url.clone(),
            },
            inputs,
        },
    ))
}

fn map_header(
    header: &RegistryHeader,
    inputs: &mut Vec<McpRegistryInputDecl>,
) -> Result<Option<(String, String)>, String> {
    let raw_value = header.value.as_deref().unwrap_or("");
    let mapped_value = replace_brace_vars(raw_value);

    for var_name in brace_vars_in(raw_value) {
        let decl = header.variables.get(var_name);
        let required = decl
            .and_then(|d| d.is_required)
            .or(header.is_required)
            .unwrap_or(false);
        let secret = decl
            .and_then(|d| d.is_secret)
            .or(header.is_secret)
            .unwrap_or(false);
        // 秘密不得把明文默认值落盘；只保存引用。
        inputs.push(McpRegistryInputDecl {
            env: var_name.to_string(),
            target: format!("/headers/{}", header.name),
            required,
            secret,
        });
    }

    // 无可映射内容且非必需时省略整头，避免空 Authorization。
    if mapped_value.is_empty() && !header.is_required.unwrap_or(false) {
        return Ok(None);
    }

    Ok(Some((header.name.clone(), mapped_value)))
}

fn map_environment_variables(
    vars: &[RegistryEnvironmentVariable],
) -> Result<(Option<HashMap<String, String>>, Vec<McpRegistryInputDecl>), String> {
    if vars.is_empty() {
        return Ok((None, Vec::new()));
    }

    let mut env = HashMap::new();
    let mut inputs = Vec::new();
    for var in vars {
        if var.name.is_empty() {
            return Err("environmentVariables entry has empty name".into());
        }
        if !is_valid_env_name(&var.name) {
            return Err(format!("invalid environment variable name `{}`", var.name));
        }
        // 模板只存引用；秘密默认值禁止落盘。
        env.insert(var.name.clone(), format!("${{{}}}", var.name));
        inputs.push(McpRegistryInputDecl {
            env: var.name.clone(),
            target: format!("/env/{}", var.name),
            required: var.is_required.unwrap_or(false),
            secret: var.is_secret.unwrap_or(false),
        });
    }
    Ok((Some(env), inputs))
}

fn ensure_runtime_arguments_supported(
    args: &[crate::registry::types::RegistryArgument],
) -> Result<(), String> {
    for arg in args {
        let value = arg.value.as_deref().unwrap_or("");
        match value {
            "-y" | "--yes" => {}
            other if other.is_empty() => {
                return Err("empty runtimeArguments value is not supported".into());
            }
            other => {
                return Err(format!(
                    "unsupported runtimeArgument `{other}` (Phase 1 only -y/--yes)"
                ));
            }
        }
    }
    Ok(())
}

fn npm_registry_arg(identifier: &str, registry: &str) -> String {
    if let Some(scope) = scoped_npm_scope(identifier) {
        // npm scope registry 覆盖：`--@scope:registry=URL`（保留前导 @）。
        format!("--@{scope}:registry={registry}")
    } else {
        format!("--registry={registry}")
    }
}

fn scoped_npm_scope(identifier: &str) -> Option<&str> {
    let rest = identifier.strip_prefix('@')?;
    let (scope, _) = rest.split_once('/')?;
    if scope.is_empty() {
        None
    } else {
        Some(scope)
    }
}

/// 普通或 scoped npm 包名；拒绝 URL / Git / 路径 / 嵌入版本。
pub fn is_valid_npm_package_name(name: &str) -> bool {
    if name.is_empty() || name.len() > 214 {
        return false;
    }
    if name.contains("://")
        || name.starts_with("git+")
        || name.starts_with('.')
        || name.starts_with('/')
        || name.contains('\\')
        || name.contains(' ')
    {
        return false;
    }

    if let Some(rest) = name.strip_prefix('@') {
        let Some((scope, pkg)) = rest.split_once('/') else {
            return false;
        };
        if scope.is_empty() || pkg.is_empty() {
            return false;
        }
        if pkg.contains('@') || pkg.contains('/') {
            return false;
        }
        return is_valid_npm_name_segment(scope) && is_valid_npm_name_segment(pkg);
    }

    if name.contains('@') || name.contains('/') {
        return false;
    }
    is_valid_npm_name_segment(name)
}

fn is_valid_npm_name_segment(s: &str) -> bool {
    if s.is_empty() || s.starts_with('.') || s.starts_with('_') {
        return false;
    }
    s.bytes().all(|b| {
        matches!(
            b,
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.'
        )
    })
}

/// 精确 npm 版本：禁止缺省、范围、通配、dist-tag（含 `latest`）。
pub fn is_exact_npm_version(version: &str) -> bool {
    let v = version.trim();
    if v.is_empty() {
        return false;
    }
    let lower = v.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "latest" | "next" | "canary" | "stable" | "current"
    ) {
        return false;
    }
    if v.starts_with('^')
        || v.starts_with('~')
        || v.starts_with('>')
        || v.starts_with('<')
        || v.starts_with('=')
        || v.starts_with('*')
        || v.contains("||")
        || v.contains(' ')
        || v.contains('*')
    {
        return false;
    }
    // 拒绝 `1.x` / `1.2.x` 形态。
    for part in v.split(&['.', '-', '+'][..]) {
        if part.eq_ignore_ascii_case("x") {
            return false;
        }
    }
    // 必须以数字开头（SemVer 主版本）。
    v.chars().next().is_some_and(|c| c.is_ascii_digit())
}

fn is_valid_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// 结构化替换：仅匹配 `{IDENT}` → `${IDENT}`，不做全局字符串替换。
fn replace_brace_vars(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'{' {
            if let Some(end) = bytes[i + 1..].iter().position(|&b| b == b'}') {
                let name = &input[i + 1..i + 1 + end];
                if is_valid_env_name(name) {
                    out.push_str("${");
                    out.push_str(name);
                    out.push('}');
                    i += end + 2;
                    continue;
                }
            }
        }
        out.push(bytes[i] as char);
        i += 1;
    }
    out
}

fn brace_vars_in(input: &str) -> BraceVarIter<'_> {
    BraceVarIter { input, pos: 0 }
}

struct BraceVarIter<'a> {
    input: &'a str,
    pos: usize,
}

impl<'a> Iterator for BraceVarIter<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<Self::Item> {
        let bytes = self.input.as_bytes();
        while self.pos < bytes.len() {
            if bytes[self.pos] != b'{' {
                self.pos += 1;
                continue;
            }
            let start = self.pos + 1;
            if let Some(rel) = bytes[start..].iter().position(|&b| b == b'}') {
                let name = &self.input[start..start + rel];
                self.pos = start + rel + 1;
                if is_valid_env_name(name) {
                    return Some(name);
                }
            } else {
                return None;
            }
        }
        None
    }
}

fn blank_config(
    command: Option<String>,
    args: Option<Vec<String>>,
    env: Option<HashMap<String, String>>,
    url: Option<String>,
    headers: Option<HashMap<String, String>>,
    x_registry: McpRegistryProvenance,
) -> McpServerConfig {
    McpServerConfig {
        command,
        args,
        env,
        url,
        headers,
        oauth: None,
        disabled: None,
        dynamic: false,
        subscriptions: None,
        events: None,
        defer_loading: None,
        system_mcp: None,
        system_mcp_tools: None,
        system_mcp_timeout: None,
        source: None,
        workspace_path: None,
        x_registry: Some(x_registry),
    }
}
