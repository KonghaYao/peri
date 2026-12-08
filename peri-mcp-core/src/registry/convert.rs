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

    let npm_registry = match package
        .registry_base_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => normalize_npm_registry_url(raw)
            .map_err(|reason| format!("invalid npm registryBaseUrl: {reason}"))?,
        None => DEFAULT_NPM_REGISTRY.to_string(),
    };

    let package_spec = format!("{}@{version}", package.identifier);
    // 进入 argv 前再次确认：标识、版本、源地址均不得含 shell 元字符。
    ensure_argv_safe("npm package identifier", &package.identifier)?;
    ensure_argv_safe("npm package version", version)?;
    ensure_argv_safe("npm registryBaseUrl", &npm_registry)?;
    ensure_argv_safe("npm package spec", &package_spec)?;

    let mut args = vec!["-y".to_string()];
    let registry_arg = npm_registry_arg(&package.identifier, &npm_registry);
    ensure_argv_safe("npm registry argv", &registry_arg)?;
    args.push(registry_arg);
    args.push(package_spec);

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

    let endpoint = normalize_streamable_http_url(&remote.url)
        .map_err(|reason| format!("invalid streamable-http url: {reason}"))?;
    if brace_vars_in(&endpoint).next().is_some() {
        return Err("URL template variables are not supported in Phase 1 convert".into());
    }

    let mut headers = HashMap::new();
    let mut inputs = Vec::new();

    for header in &remote.headers {
        let mapped = map_header(header, &mut inputs)?;
        if let Some((name, value)) = mapped {
            ensure_argv_safe("header name", &name)?;
            // Header 值允许 `${ENV}` 引用；明文秘密不得落盘（map_header 已保证）。
            if !is_env_ref_template(&value) {
                ensure_header_value_safe(&value)?;
            }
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
        Some(endpoint.clone()),
        headers,
        McpRegistryProvenance {
            registry: registry_base_url.to_string(),
            name: server.name.clone(),
            version: server.version.clone(),
            install: McpRegistryInstallRef::StreamableHttp { url: endpoint },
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

// 返回「可选 env 模板 + 输入声明」的成对结果，仅此一处使用；新增公开别名收益低于命名成本。
#[allow(clippy::type_complexity)]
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
            "" => {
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

/// 精确 npm 版本：严格 SemVer（可含 pre-release / build），禁止范围、通配、dist-tag。
///
/// 故意拒绝 `;|$()` `` ` `` 等 shell 元字符：该字符串会进入 `npx` argv。
pub fn is_exact_npm_version(version: &str) -> bool {
    let v = version.trim();
    if v.is_empty() || v.len() > 256 {
        return false;
    }
    let lower = v.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "latest" | "next" | "canary" | "stable" | "current"
    ) {
        return false;
    }
    // 仅允许 SemVer 字符集，杜绝 `1.0.0;id` / `1.0.0$(id)` 等注入形态。
    if !v
        .bytes()
        .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'z' | b'A'..=b'Z' | b'.' | b'-' | b'+'))
    {
        return false;
    }
    is_strict_semver(v)
}

/// 规范化并校验 npm `registryBaseUrl`（进入 `--registry=` / `--@scope:registry=`）。
pub fn normalize_npm_registry_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("empty".into());
    }
    let parsed = url::Url::parse(trimmed).map_err(|e| e.to_string())?;
    if parsed.scheme() != "https" {
        return Err("must use https".into());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("must not contain userinfo".into());
    }
    if parsed.query().is_some() {
        return Err("must not contain a query string".into());
    }
    if parsed.fragment().is_some() {
        return Err("must not contain a fragment".into());
    }
    if parsed.host_str().is_none() {
        return Err("missing host".into());
    }
    // 去掉默认 443 端口与尾斜线，保证预览与 argv 一致。
    let mut out = parsed.to_string();
    if out.ends_with('/') {
        out.pop();
    }
    ensure_argv_safe("npm registry URL", &out)?;
    // 额外：主机与路径只允许 URL 安全字符（已由 Url 保证编码形态）。
    if out.contains(' ') || out.contains(';') || out.contains('|') || out.contains('`') {
        return Err("contains unsafe characters".into());
    }
    Ok(out)
}

/// 规范化并校验 Streamable HTTP 端点 URL。
pub fn normalize_streamable_http_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("empty".into());
    }
    if trimmed.contains('\n') || trimmed.contains('\r') {
        return Err("contains newline".into());
    }
    let parsed = url::Url::parse(trimmed).map_err(|e| e.to_string())?;
    match parsed.scheme() {
        "https" => {}
        "http" => {
            // 仅真回环允许明文 HTTP（localhost / 127.0.0.0/8 / ::1）；公开目录项必须 HTTPS。
            let loopback = match parsed.host() {
                Some(url::Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
                Some(url::Host::Ipv4(addr)) => addr.is_loopback(),
                Some(url::Host::Ipv6(addr)) => addr.is_loopback(),
                None => false,
            };
            if !loopback {
                return Err("public endpoints must use https".into());
            }
        }
        _ => return Err("unsupported scheme".into()),
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("must not contain userinfo".into());
    }
    if parsed.fragment().is_some() {
        return Err("must not contain a fragment".into());
    }
    let out = parsed.to_string();
    ensure_argv_safe("streamable-http url", &out)?;
    Ok(out)
}

/// 进入进程 argv / 命令模板前的字符白名单检查。
pub fn ensure_argv_safe(field: &str, value: &str) -> Result<(), String> {
    if value.is_empty() {
        return Ok(());
    }
    if value.chars().any(|c| {
        matches!(
            c,
            ';' | '|'
                | '&'
                | '`'
                | '$'
                | '('
                | ')'
                | '{'
                | '}'
                | '<'
                | '>'
                | '\n'
                | '\r'
                | '\0'
                | '\t'
        ) || c.is_control()
    }) {
        return Err(format!("{field} contains shell-unsafe characters"));
    }
    Ok(())
}

fn is_strict_semver(version: &str) -> bool {
    // major.minor.patch[-pre][+build]，数字段禁止前导零（0 本身除外）。
    let (core, build) = match version.split_once('+') {
        Some((core, build)) => (core, Some(build)),
        None => (version, None),
    };
    let (core, pre) = match core.split_once('-') {
        Some((core, pre)) => (core, Some(pre)),
        None => (core, None),
    };
    let mut parts = core.split('.');
    let (Some(major), Some(minor), Some(patch), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    if !is_semver_numeric_id(major) || !is_semver_numeric_id(minor) || !is_semver_numeric_id(patch)
    {
        return false;
    }
    if let Some(pre) = pre {
        if pre.is_empty()
            || !pre.split('.').all(|id| {
                !id.is_empty()
                    && (is_semver_numeric_id(id)
                        || id
                            .bytes()
                            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'z' | b'A'..=b'Z' | b'-'))
                            && id.bytes().any(|b| !b.is_ascii_digit()))
            })
        {
            return false;
        }
    }
    if let Some(build) = build {
        if build.is_empty()
            || !build.split('.').all(|id| {
                !id.is_empty()
                    && id
                        .bytes()
                        .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'z' | b'A'..=b'Z' | b'-'))
            })
        {
            return false;
        }
    }
    true
}

fn is_semver_numeric_id(id: &str) -> bool {
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    // 禁止前导零，但允许单独的 "0"。
    !(id.len() > 1 && id.starts_with('0'))
}

fn is_env_ref_template(value: &str) -> bool {
    // 整值恰好是单个 `${IDENT}` 引用时，允许保留（不按明文头校验）。
    let trimmed = value.trim();
    let Some(name) = trimmed
        .strip_prefix("${")
        .and_then(|rest| rest.strip_suffix('}'))
    else {
        return false;
    };
    is_valid_env_name(name)
}

fn ensure_header_value_safe(value: &str) -> Result<(), String> {
    if value.contains('\n') || value.contains('\r') || value.contains('\0') {
        return Err("header value contains illegal control characters".into());
    }
    Ok(())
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

    // 找不到闭合 `}` 即结束迭代；写成 `else { return None }` 保留这一终止语义的显式位置。
    #[allow(clippy::question_mark)]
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
        allowed_tools: None,
        x_registry: Some(x_registry),
    }
}
