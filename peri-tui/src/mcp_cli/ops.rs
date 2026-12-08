//! MCP CLI 业务操作：薄封装 config / registry / doctor。

use std::collections::BTreeMap;
use std::io::{self, Write};

use anyhow::{Context, Result, anyhow, bail};
use async_trait::async_trait;
use peri_acp_types::plugin::{
    ConfigSource, McpRegistryInstallRef, McpRegistryProvenance, McpServerConfig,
};
use peri_config::{
    GlobalMcpServerChange, McpRegistrySourceChange, McpRegistrySourceConfig,
    PERI_MARKET_REGISTRY_ALIAS, validate_global_mcp_instance_name,
};
use peri_mcp_core::registry::{
    ConvertError, InstallPlan, RegistryServerDetail, convert_server_detail,
};
use peri_middlewares::mcp::doctor::{
    DeepProbe, DeepProbeOutcome, DiagnosticReport, DiagnosticScope, DiagnosticStatus, ProcessEnv,
    diagnose_deep, diagnose_static,
};
use peri_middlewares::mcp::registry::{
    DEFAULT_PAGE_LIMIT, OFFICIAL_ALIAS, RegistryClient, ResolvedRegistrySource, enabled_sources,
    find_source_by_alias, resolve_registry_sources,
};
use serde_json::json;
use uuid::Uuid;

use super::commands::{McpCommand, RegistryCommand};
use super::context::{McpCliContext, open_authority};
use super::redact::{redact_json_value, redact_server_config};
use super::runtime::{DisconnectedRuntime, SessionRuntime, apply_remove, apply_upsert};

/// Doctor 退出码：0 无阻塞、1 有阻塞、2 未完成。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DoctorExit {
    Ok = 0,
    Blocking = 1,
    Incomplete = 2,
}

pub fn doctor_exit_code(report: &DiagnosticReport) -> DoctorExit {
    // 阻塞优先于「未检查」占位；exit 2 只表示检查本身未能完成（如 deep 无宿主）。
    if report.has_blocking() {
        return DoctorExit::Blocking;
    }
    if report.mode == peri_middlewares::mcp::doctor::DiagnosticMode::Deep && deep_incomplete(report)
    {
        return DoctorExit::Incomplete;
    }
    DoctorExit::Ok
}

fn deep_incomplete(report: &DiagnosticReport) -> bool {
    fn walk(node: &peri_middlewares::mcp::doctor::DiagnosticNode) -> bool {
        if node.id == "connection" && node.status == DiagnosticStatus::Unknown {
            return true;
        }
        node.children.iter().any(walk)
    }
    report.roots.iter().any(walk)
}

/// 运行 `peri mcp` 子命令。
pub async fn run(command: McpCommand) -> Result<i32> {
    run_with_runtime(command, &DisconnectedRuntime).await
}

pub async fn run_with_runtime(command: McpCommand, runtime: &dyn SessionRuntime) -> Result<i32> {
    match command {
        McpCommand::List => {
            cmd_list()?;
            Ok(0)
        }
        McpCommand::Registry { action } => {
            cmd_registry(action).await?;
            Ok(0)
        }
        McpCommand::Search {
            query,
            registry,
            limit,
            cursor,
        } => {
            cmd_search(
                query.as_deref(),
                registry.as_deref(),
                limit,
                cursor.as_deref(),
            )
            .await?;
            Ok(0)
        }
        McpCommand::Show {
            name,
            registry,
            version,
        } => {
            cmd_show(&name, registry.as_deref(), version.as_deref()).await?;
            Ok(0)
        }
        McpCommand::Install {
            name,
            registry,
            version,
            as_name,
            yes,
        } => {
            cmd_install(
                &name,
                registry.as_deref(),
                version.as_deref(),
                as_name.as_deref(),
                yes,
                runtime,
            )
            .await?;
            Ok(0)
        }
        McpCommand::Check { local } => {
            cmd_check(local.as_deref()).await?;
            Ok(0)
        }
        McpCommand::Update {
            local,
            version,
            all,
            yes,
        } => {
            cmd_update(local.as_deref(), version.as_deref(), all, yes, runtime).await?;
            Ok(0)
        }
        McpCommand::Uninstall { local, yes } => {
            cmd_uninstall(&local, yes, runtime).await?;
            Ok(0)
        }
        McpCommand::Doctor { local, deep, json } => {
            let code = cmd_doctor(local.as_deref(), deep, json).await?;
            Ok(code as i32)
        }
    }
}

fn cmd_list() -> Result<()> {
    let ctx = open_authority()?;
    let servers = &ctx.snapshot.mcp().mcp_servers;
    if servers.is_empty() {
        println!("No MCP instances in effective configuration.");
        println!("global: {}", ctx.global_path().display());
        return Ok(());
    }
    println!("{:<24} {:<10} {:<12} DETAIL", "NAME", "SCOPE", "SOURCE");
    println!("{}", "-".repeat(72));
    let mut names: Vec<_> = servers.keys().collect();
    names.sort();
    for name in names {
        let cfg = &servers[name];
        let scope = scope_label(cfg.source.as_ref());
        let (source, detail) = match &cfg.x_registry {
            Some(p) => (
                "registry",
                format!("{}@{} ({})", p.name, p.version, short_install(&p.install)),
            ),
            None => {
                let detail = if let Some(cmd) = &cfg.command {
                    format!("command={cmd}")
                } else if let Some(url) = &cfg.url {
                    format!("url={url}")
                } else {
                    "unknown".into()
                };
                ("manual", detail)
            }
        };
        println!("{name:<24} {scope:<10} {source:<12} {detail}");
    }
    Ok(())
}

fn scope_label(source: Option<&ConfigSource>) -> &'static str {
    match source {
        Some(ConfigSource::Global(_)) => "global",
        Some(ConfigSource::Project(_)) => "project",
        Some(ConfigSource::Plugin) => "plugin",
        Some(ConfigSource::Builtin { .. }) => "builtin",
        Some(ConfigSource::Acp) => "acp",
        Some(ConfigSource::WorkspaceRemote) => "remote",
        None => "unknown",
    }
}

fn short_install(install: &McpRegistryInstallRef) -> String {
    match install {
        McpRegistryInstallRef::Npm {
            identifier,
            version,
            ..
        } => format!("npm:{identifier}@{version}"),
        McpRegistryInstallRef::StreamableHttp { url } => format!("http:{url}"),
    }
}

async fn cmd_registry(action: RegistryCommand) -> Result<()> {
    match action {
        RegistryCommand::List => {
            let ctx = open_authority()?;
            let value = settings_fragment_for_sources(&ctx)?;
            let sources = resolve_registry_sources(&value).map_err(|e| anyhow!("{e}"))?;
            println!("{:<16} {:<8} URL", "ALIAS", "STATUS");
            println!("{}", "-".repeat(72));
            for s in sources {
                let status = if s.disabled { "disabled" } else { "enabled" };
                println!("{:<16} {status:<8} {}", s.alias, s.base_url);
            }
            Ok(())
        }
        RegistryCommand::Add {
            alias,
            base_url,
            yes,
        } => {
            let mut ctx = open_authority()?;
            let change = McpRegistrySourceChange::Upsert {
                alias: alias.clone(),
                entry: McpRegistrySourceConfig {
                    url: base_url.clone(),
                    disabled: false,
                },
            };
            let preview = ctx.preview_registries(&change)?;
            println!(
                "Add registry `{alias}` → {base_url}\nResult aliases: {}",
                preview.keys().cloned().collect::<Vec<_>>().join(", ")
            );
            if !confirm("Apply registry add?", yes)? {
                println!("Cancelled.");
                return Ok(());
            }
            ctx.apply_registries(&change)?;
            println!("Saved to {}", ctx.global_path().display());
            Ok(())
        }
        RegistryCommand::Enable { alias, yes } => {
            mutate_registry(McpRegistrySourceChange::Enable { alias }, "enable", yes).await
        }
        RegistryCommand::Disable { alias, yes } => {
            mutate_registry(McpRegistrySourceChange::Disable { alias }, "disable", yes).await
        }
        RegistryCommand::Remove { alias, yes } => {
            let mut ctx = open_authority()?;
            let linked = managed_instances_for_alias(&ctx, &alias)?;
            if !linked.is_empty() {
                println!(
                    "Note: installed instances keep running; linked locals: {}",
                    linked.join(", ")
                );
            }
            let change = McpRegistrySourceChange::Remove {
                alias: alias.clone(),
            };
            let _preview = ctx.preview_registries(&change)?;
            if !confirm(&format!("Remove registry `{alias}`?"), yes)? {
                println!("Cancelled.");
                return Ok(());
            }
            ctx.apply_registries(&change)?;
            println!("Saved to {}", ctx.global_path().display());
            Ok(())
        }
    }
}

async fn mutate_registry(change: McpRegistrySourceChange, verb: &str, yes: bool) -> Result<()> {
    let mut ctx = open_authority()?;
    let alias = match &change {
        McpRegistrySourceChange::Enable { alias }
        | McpRegistrySourceChange::Disable { alias }
        | McpRegistrySourceChange::Remove { alias }
        | McpRegistrySourceChange::Upsert { alias, .. } => alias.clone(),
    };
    let _ = ctx.preview_registries(&change)?;
    if !confirm(&format!("{verb} registry `{alias}`?"), yes)? {
        println!("Cancelled.");
        return Ok(());
    }
    ctx.apply_registries(&change)?;
    println!("Saved to {}", ctx.global_path().display());
    Ok(())
}

fn settings_fragment_for_sources(ctx: &McpCliContext) -> Result<serde_json::Value> {
    let regs = ctx.snapshot.mcp_registries();
    Ok(json!({ "mcpRegistries": regs }))
}

// 先取 x_registry 再比对来源是两步语义，合并 let-chain 会把条件压成一行长表达式。
#[allow(clippy::collapsible_if)]
fn managed_instances_for_alias(ctx: &McpCliContext, alias: &str) -> Result<Vec<String>> {
    let value = settings_fragment_for_sources(ctx)?;
    let sources = resolve_registry_sources(&value).map_err(|e| anyhow!("{e}"))?;
    let Some(source) = find_source_by_alias(&sources, alias) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for (name, cfg) in &ctx.snapshot.mcp().mcp_servers {
        if let Some(p) = &cfg.x_registry {
            if p.registry == source.base_url {
                out.push(name.clone());
            }
        }
    }
    out.sort();
    Ok(out)
}

async fn cmd_search(
    query: Option<&str>,
    registry: Option<&str>,
    limit: Option<u32>,
    cursor: Option<&str>,
) -> Result<()> {
    let (source, client) = open_registry_client(registry).await?;
    let q = query.unwrap_or("").trim();
    // 内置目录（official / peri-market）服务端要求搜索至少 3 个字符。
    let requires_min_query =
        source.alias == OFFICIAL_ALIAS || source.alias == PERI_MARKET_REGISTRY_ALIAS;
    if requires_min_query && !q.is_empty() && q.chars().count() < 3 {
        bail!("registry search requires at least 3 Unicode characters");
    }
    let result = if let Some(cursor) = cursor {
        client
            .next_page(if q.is_empty() { None } else { Some(q) }, limit, cursor)
            .await
    } else if q.is_empty() {
        client.list_latest(limit).await
    } else {
        client.search(q, limit).await
    }
    .map_err(|e| anyhow!("registry search failed: {e}"))?;

    println!("registry: {} ({})", source.alias, source.base_url);
    if result.response.servers.is_empty() {
        println!("(no results)");
    } else {
        println!("{:<40} {:<12} STATUS", "NAME", "VERSION");
        println!("{}", "-".repeat(72));
        for item in &result.response.servers {
            let status = peri_mcp_core::registry::parse_lifecycle_status(item.meta.as_ref());
            println!(
                "{:<40} {:<12} {}",
                item.server.name,
                item.server.version,
                status.as_str()
            );
        }
    }
    if let Some(next) = result
        .response
        .metadata
        .next_cursor
        .as_ref()
        .filter(|c| !c.is_empty())
    {
        println!("nextCursor: {next}");
    }
    let _ = limit.unwrap_or(DEFAULT_PAGE_LIMIT);
    Ok(())
}

async fn cmd_show(name: &str, registry: Option<&str>, version: Option<&str>) -> Result<()> {
    let (source, client) = open_registry_client(registry).await?;
    let detail = fetch_detail(&client, name, version).await?;
    let plan = match convert_server_detail(&detail, &source.base_url) {
        Ok(plan) => Some(plan),
        Err(ConvertError::Deleted) => {
            println!("status: deleted — new installs blocked");
            None
        }
        Err(ConvertError::NoSupportedCandidate { rejections }) => {
            println!("installable: no");
            for r in rejections {
                println!("  - {:?}: {}", r.kind, r.reason);
            }
            None
        }
    };

    println!("registry: {} ({})", source.alias, source.base_url);
    println!("name: {}", detail.server.name);
    println!("version: {}", detail.server.version);
    if let Some(title) = &detail.server.title {
        println!("title: {title}");
    }
    if let Some(desc) = &detail.server.description {
        println!("description: {desc}");
    }
    let lifecycle = peri_mcp_core::registry::parse_lifecycle_status(detail.meta.as_ref());
    println!("lifecycle: {}", lifecycle.as_str());

    if let Some(plan) = plan {
        println!("suggestedLocalName: {}", plan.suggested_instance_name);
        println!("lifecycle(plan): {}", plan.lifecycle.as_str());
        println!(
            "configPreview:\n{}",
            serde_json::to_string_pretty(&redact_server_config(&plan.config))?
        );
        if !plan.rejections.is_empty() {
            println!("skippedCandidates:");
            for r in &plan.rejections {
                println!("  - {:?}: {}", r.kind, r.reason);
            }
        }
    }
    Ok(())
}

// 安装前置校验按「来源 → 条目 → 指纹」逐层展开，合并会让失败原因难定位。
#[allow(clippy::collapsible_if)]
async fn cmd_install(
    name: &str,
    registry: Option<&str>,
    version: Option<&str>,
    as_name: Option<&str>,
    yes: bool,
    runtime: &dyn SessionRuntime,
) -> Result<()> {
    let (source, client) = open_registry_client(registry).await?;
    let detail = fetch_detail(&client, name, version).await?;
    // 预览与提交绑定同一份内容：精确版本回读。
    let requested_name = detail.server.name.clone();
    let exact = if detail.server.version.is_empty() {
        bail!("registry detail missing concrete version");
    } else if version.is_some() {
        detail
    } else {
        client
            .exact_detail(&detail.server.name, &detail.server.version)
            .await
            .map_err(|e| anyhow!("re-fetch exact version: {e}"))?
            .response
    };
    if exact.server.name != name && exact.server.name != requested_name {
        bail!("registry returned different name: {}", exact.server.name);
    }

    let plan = convert_server_detail(&exact, &source.base_url).map_err(|e| match e {
        ConvertError::Deleted => anyhow!("server is deleted; install blocked"),
        ConvertError::NoSupportedCandidate { rejections } => {
            let reasons = rejections
                .into_iter()
                .map(|r| format!("{:?}: {}", r.kind, r.reason))
                .collect::<Vec<_>>()
                .join("; ");
            anyhow!("no supported install candidate: {reasons}")
        }
    })?;

    if plan.lifecycle.is_deprecated() && !yes {
        if !confirm(
            &format!(
                "version {} is deprecated; install anyway?",
                exact.server.version
            ),
            false,
        )? {
            println!("Cancelled.");
            return Ok(());
        }
    } else if plan.lifecycle.is_deprecated() {
        println!(
            "warning: installing deprecated version {}",
            exact.server.version
        );
    }

    let local = as_name
        .unwrap_or(plan.suggested_instance_name.as_str())
        .trim();
    validate_local_name(local)?;

    let mut ctx = open_authority()?;
    if let Some(existing) = ctx.snapshot.mcp().mcp_servers.get(local) {
        bail!(
            "local name `{local}` already exists (scope={}); use --as <name> to resolve",
            scope_label(existing.source.as_ref())
        );
    }
    // 同来源条目已安装？
    for (existing_name, cfg) in &ctx.snapshot.mcp().mcp_servers {
        if let Some(p) = &cfg.x_registry {
            if p.registry == source.base_url && p.name == exact.server.name {
                bail!(
                    "catalog entry already installed as `{existing_name}`; manage/update that instance"
                );
            }
        }
    }

    let change = GlobalMcpServerChange::Install {
        name: local.to_string(),
        config: plan.config.clone(),
    };
    let preview = ctx.preview_server(&change)?;
    print_install_preview(local, &source, &plan, &exact, &preview)?;
    if !confirm("Install into global settings?", yes)? {
        println!("Cancelled.");
        return Ok(());
    }
    ctx.apply_server(&change)?;
    println!("persisted: {} → {}", local, ctx.global_path().display());

    let op_id = format!("cli-install-{}", Uuid::now_v7());
    let project_shadowed = ctx
        .snapshot
        .mcp()
        .mcp_servers
        .get(local)
        .and_then(|c| c.source.as_ref())
        .is_some_and(|s| matches!(s, ConfigSource::Project(_)));
    let report = apply_upsert(runtime, local, &op_id, &plan.config, project_shadowed).await;
    println!("{}", report.render());
    Ok(())
}

fn print_install_preview(
    local: &str,
    source: &ResolvedRegistrySource,
    plan: &InstallPlan,
    detail: &RegistryServerDetail,
    preview: &peri_config::GlobalMcpServerPreview,
) -> Result<()> {
    println!("Install preview");
    println!("  local: {local}");
    println!("  registry: {} ({})", source.alias, source.base_url);
    println!(
        "  catalog: {}@{}",
        detail.server.name, detail.server.version
    );
    println!("  lifecycle: {}", plan.lifecycle.as_str());
    if preview.migrates_top_level_to_nested {
        println!("  note: will migrate top-level mcpServers → config.mcpServers");
    }
    if preview.top_level_shadowed {
        println!("  note: top-level mcpServers remains shadowed");
    }
    println!(
        "  config:\n{}",
        serde_json::to_string_pretty(&redact_server_config(&plan.config))?
    );
    Ok(())
}

// 检查结果按「条目 → 指纹 → 版本」逐层判定，嵌套分支对应当前 CLI 输出层级。
#[allow(clippy::collapsible_if)]
async fn cmd_check(local: Option<&str>) -> Result<()> {
    let ctx = open_authority()?;
    let targets = managed_targets(&ctx, local)?;
    if targets.is_empty() {
        println!("No managed (x-registry) instances to check.");
        return Ok(());
    }
    for (name, prov) in targets {
        let client = RegistryClient::new(&prov.registry)
            .map_err(|e| anyhow!("registry client for `{name}`: {e}"))?;
        match client.latest_detail(&prov.name).await {
            Ok(result) => {
                let remote = &result.response.server;
                let status = if remote.version == prov.version {
                    "same"
                } else {
                    "different"
                };
                println!(
                    "{name}: local={} remote={} → {status}",
                    prov.version, remote.version
                );
                if let (McpRegistryInstallRef::Npm { .. }, Ok(plan)) = (
                    &prov.install,
                    convert_server_detail(&result.response, &prov.registry),
                ) {
                    if let Some(local_cfg) = ctx.snapshot.mcp().mcp_servers.get(&name) {
                        if install_fingerprint(local_cfg) != install_fingerprint(&plan.config)
                            && remote.version == prov.version
                        {
                            println!(
                                "  note: same catalog version but install declaration differs"
                            );
                        }
                    }
                }
            }
            Err(e) => println!("{name}: cannot confirm — {e}"),
        }
    }
    Ok(())
}

async fn cmd_update(
    local: Option<&str>,
    version: Option<&str>,
    all: bool,
    yes: bool,
    runtime: &dyn SessionRuntime,
) -> Result<()> {
    if all && local.is_some() {
        bail!("pass either <local> or --all, not both");
    }
    if !all && local.is_none() {
        bail!("specify <local> or --all");
    }
    if all && version.is_some() {
        bail!("--version cannot combine with --all");
    }

    let ctx = open_authority()?;
    let targets = if all {
        managed_targets(&ctx, None)?
    } else {
        managed_targets(&ctx, local)?
    };
    if targets.is_empty() {
        println!("Nothing to update.");
        return Ok(());
    }

    for (name, prov) in targets {
        if let Err(e) = update_one(&name, &prov, version, yes, runtime).await {
            eprintln!("update `{name}` failed: {e}");
            if !all {
                return Err(e);
            }
        }
    }
    Ok(())
}

async fn update_one(
    local: &str,
    prov: &McpRegistryProvenance,
    version: Option<&str>,
    yes: bool,
    runtime: &dyn SessionRuntime,
) -> Result<()> {
    let client =
        RegistryClient::new(&prov.registry).map_err(|e| anyhow!("registry client: {e}"))?;
    let detail = fetch_detail(&client, &prov.name, version).await?;
    let exact = client
        .exact_detail(&detail.server.name, &detail.server.version)
        .await
        .map_err(|e| anyhow!("{e}"))?
        .response;
    let plan =
        convert_server_detail(&exact, &prov.registry).map_err(|e| anyhow!("convert: {e}"))?;

    // 安装方式必须匹配原选择。
    if std::mem::discriminant(&plan.config.x_registry.as_ref().unwrap().install)
        != std::mem::discriminant(&prov.install)
    {
        bail!("install method changed upstream; reinstall explicitly after review");
    }

    let mut ctx = open_authority()?;
    let Some(existing) = ctx.snapshot.mcp().mcp_servers.get(local).cloned() else {
        bail!("local instance `{local}` not found");
    };
    if existing.x_registry.is_none() {
        bail!("`{local}` is not a managed registry install");
    }

    let merged = merge_update(&existing, &plan.config)?;
    let change = GlobalMcpServerChange::Update {
        name: local.to_string(),
        config: merged.clone(),
    };
    let preview = ctx.preview_server(&change)?;
    println!("Update preview for `{local}`");
    println!("  {} → {}", prov.version, exact.server.version);
    if preview.migrates_top_level_to_nested {
        println!("  note: will migrate top-level mcpServers → nested");
    }
    println!(
        "  config:\n{}",
        serde_json::to_string_pretty(&redact_server_config(&merged))?
    );
    if !confirm(&format!("Apply update to `{local}`?"), yes)? {
        println!("Skipped `{local}`.");
        return Ok(());
    }
    ctx.apply_server(&change)?;
    println!("persisted: {local}");
    let op_id = format!("cli-update-{}", Uuid::now_v7());
    let report = apply_upsert(runtime, local, &op_id, &merged, false).await;
    println!("{}", report.render());
    Ok(())
}

async fn cmd_uninstall(local: &str, yes: bool, runtime: &dyn SessionRuntime) -> Result<()> {
    let mut ctx = open_authority()?;
    let Some(existing) = ctx.snapshot.mcp().mcp_servers.get(local).cloned() else {
        bail!("local instance `{local}` not found");
    };
    match existing.source {
        Some(ConfigSource::Global(_)) | None => {}
        Some(other) => bail!(
            "`{local}` is not a global managed entry (scope={}); Market uninstall only removes global",
            scope_label(Some(&other))
        ),
    }
    println!("Uninstall preview");
    println!("  local: {local}");
    println!("  scope: global");
    println!(
        "  config:\n{}",
        serde_json::to_string_pretty(&redact_server_config(&existing))?
    );
    println!("  retained: user env vars, npm cache, OAuth credentials for other servers");
    if !confirm(&format!("Uninstall `{local}` from global settings?"), yes)? {
        println!("Cancelled.");
        return Ok(());
    }
    let change = GlobalMcpServerChange::Uninstall {
        name: local.to_string(),
    };
    let _ = ctx.preview_server(&change)?;
    ctx.apply_server(&change)?;
    println!("persisted removal: {local}");
    let op_id = format!("cli-uninstall-{}", Uuid::now_v7());
    let report = apply_remove(runtime, local, &op_id).await;
    println!("{}", report.render());
    Ok(())
}

async fn cmd_doctor(local: Option<&str>, deep: bool, json: bool) -> Result<DoctorExit> {
    if deep && local.is_none() {
        bail!("--deep requires a local instance name");
    }
    let ctx = open_authority()?;
    let servers = ctx.snapshot.mcp().mcp_servers.clone();
    let filtered: BTreeMap<String, McpServerConfig> = if let Some(name) = local {
        let Some(cfg) = servers.get(name) else {
            bail!("local instance `{name}` not found");
        };
        BTreeMap::from([(name.to_string(), cfg.clone())])
    } else {
        servers.into_iter().collect()
    };

    let report = if deep {
        let targets: Vec<String> = filtered.keys().cloned().collect();
        diagnose_deep(&filtered, &targets, &ProcessEnv, &UnavailableDeepProbe).await
    } else {
        diagnose_static(&filtered, &ProcessEnv)
    };

    if json {
        let value = redact_json_value(&report.to_json_value());
        println!("{}", serde_json::to_string_pretty(&value)?);
    } else {
        print_doctor_text(&report);
    }
    Ok(doctor_exit_code(&report))
}

fn print_doctor_text(report: &DiagnosticReport) {
    println!("mode: {:?}", report.mode);
    println!("observedAt: {}", report.observed_at);
    if report.roots.is_empty() {
        println!("(no instances)");
        return;
    }
    for root in &report.roots {
        print_node(root, 0);
    }
}

fn print_node(node: &peri_middlewares::mcp::doctor::DiagnosticNode, depth: usize) {
    let indent = "  ".repeat(depth);
    let block = if node.blocking { " BLOCKING" } else { "" };
    // scope/transport 已从 message 拆成结构化字段，文本输出在这里补回。
    let scope = node.scope.map(|scope| match scope {
        DiagnosticScope::Global => "global",
        DiagnosticScope::Project => "project",
        DiagnosticScope::Plugin => "plugin",
        DiagnosticScope::Builtin => "builtin",
        DiagnosticScope::Acp => "acp",
        DiagnosticScope::WorkspaceRemote => "workspace-remote",
        DiagnosticScope::Unknown => "unknown-scope",
    });
    let mut meta = Vec::new();
    if let Some(scope) = scope {
        meta.push(scope.to_string());
    }
    if let Some(transport) = &node.transport {
        meta.push(transport.clone());
    }
    let meta = if meta.is_empty() {
        String::new()
    } else {
        format!(" ({})", meta.join(" · "))
    };
    println!(
        "{indent}- [{}] {}{}{meta} — {}",
        format!("{:?}", node.status).to_lowercase(),
        node.message,
        block,
        node.id
    );
    if let Some(rem) = &node.remediation {
        println!("{indent}  fix: {rem}");
    }
    for child in &node.children {
        print_node(child, depth + 1);
    }
}

struct UnavailableDeepProbe;

#[async_trait]
impl DeepProbe for UnavailableDeepProbe {
    async fn probe(&self, _name: &str, _config: &McpServerConfig) -> DeepProbeOutcome {
        DeepProbeOutcome::Unknown {
            message: "no connected session host; deep probe not executed".into(),
        }
    }
}

async fn open_registry_client(
    registry: Option<&str>,
) -> Result<(ResolvedRegistrySource, RegistryClient)> {
    let ctx = open_authority()?;
    let value = settings_fragment_for_sources(&ctx)?;
    let sources = resolve_registry_sources(&value).map_err(|e| anyhow!("{e}"))?;
    let enabled = enabled_sources(&sources);
    let source = match registry {
        Some(alias) => find_source_by_alias(&sources, alias)
            .cloned()
            .ok_or_else(|| anyhow!("unknown registry alias `{alias}`"))?,
        None => {
            if enabled.len() == 1 {
                (*enabled[0]).clone()
            } else if enabled.is_empty() {
                bail!("no enabled registries; add or enable a source first");
            } else {
                bail!(
                    "multiple registries enabled; pass --registry <alias> ({})",
                    enabled
                        .iter()
                        .map(|s| s.alias.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
        }
    };
    if source.disabled {
        bail!("registry `{}` is disabled", source.alias);
    }
    let client =
        RegistryClient::new(&source.base_url).map_err(|e| anyhow!("registry client: {e}"))?;
    Ok((source, client))
}

async fn fetch_detail(
    client: &RegistryClient,
    name: &str,
    version: Option<&str>,
) -> Result<RegistryServerDetail> {
    let result = match version {
        Some(v) => client.exact_detail(name, v).await,
        None => client.latest_detail(name).await,
    }
    .map_err(|e| anyhow!("fetch detail: {e}"))?;
    Ok(result.response)
}

fn managed_targets(
    ctx: &McpCliContext,
    local: Option<&str>,
) -> Result<Vec<(String, McpRegistryProvenance)>> {
    let mut out = Vec::new();
    if let Some(name) = local {
        let Some(cfg) = ctx.snapshot.mcp().mcp_servers.get(name) else {
            bail!("local instance `{name}` not found");
        };
        let Some(prov) = cfg.x_registry.clone() else {
            bail!("`{name}` has no x-registry metadata");
        };
        out.push((name.to_string(), prov));
        return Ok(out);
    }
    for (name, cfg) in &ctx.snapshot.mcp().mcp_servers {
        if let Some(prov) = &cfg.x_registry {
            out.push((name.clone(), prov.clone()));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

fn validate_local_name(name: &str) -> Result<()> {
    validate_global_mcp_instance_name(name).map_err(|e| anyhow!("{e}"))
}

fn merge_update(existing: &McpServerConfig, incoming: &McpServerConfig) -> Result<McpServerConfig> {
    let mut merged = incoming.clone();
    // 保留本地策略字段（设计 §7.3）。
    merged.disabled = existing.disabled;
    merged.dynamic = existing.dynamic;
    merged.defer_loading = existing.defer_loading;
    merged.subscriptions = existing.subscriptions.clone();
    merged.events = existing.events.clone();
    merged.source = existing.source.clone();
    merged.workspace_path = existing.workspace_path.clone();

    // env：保留本地新增键；覆盖模板键。
    let mut env = existing.env.clone().unwrap_or_default();
    if let Some(new_env) = &incoming.env {
        for (k, v) in new_env {
            env.insert(k.clone(), v.clone());
        }
    }
    merged.env = if env.is_empty() { None } else { Some(env) };

    let mut headers = existing.headers.clone().unwrap_or_default();
    if let Some(new_headers) = &incoming.headers {
        // 大小写不敏感替换
        for (k, v) in new_headers {
            if let Some((old_key, _)) = headers
                .iter()
                .find(|(ek, _)| ek.eq_ignore_ascii_case(k))
                .map(|(ek, ev)| (ek.clone(), ev.clone()))
            {
                headers.remove(&old_key);
            }
            headers.insert(k.clone(), v.clone());
        }
    }
    merged.headers = if headers.is_empty() {
        None
    } else {
        Some(headers)
    };
    Ok(merged)
}

fn install_fingerprint(config: &McpServerConfig) -> String {
    let redacted = redact_server_config(config);
    redacted
        .get("x-registry")
        .and_then(|v| v.get("install"))
        .map(|v| v.to_string())
        .unwrap_or_default()
}

fn confirm(prompt: &str, yes: bool) -> Result<bool> {
    if yes {
        return Ok(true);
    }
    if !atty_stderr() {
        bail!("non-interactive terminal requires --yes after conflicts are resolved");
    }
    eprint!("{prompt} [y/N] ");
    let _ = io::stderr().flush();
    let mut line = String::new();
    io::stdin()
        .read_line(&mut line)
        .context("read confirmation")?;
    let answer = line.trim().to_ascii_lowercase();
    Ok(answer == "y" || answer == "yes")
}

fn atty_stderr() -> bool {
    // 管道/CI 通常无 TTY；此时要求 --yes，避免卡在确认提示。
    std::io::IsTerminal::is_terminal(&io::stderr())
}

/// 测试/编程入口：从 fixture JSON 转换并安装（不访问网络）。
pub async fn install_from_detail_json(
    detail_json: &str,
    registry_base_url: &str,
    local_name: Option<&str>,
    yes: bool,
    runtime: &dyn SessionRuntime,
) -> Result<String> {
    let detail: RegistryServerDetail =
        serde_json::from_str(detail_json).context("parse registry detail fixture")?;
    let plan = convert_server_detail(&detail, registry_base_url)
        .map_err(|e| anyhow!("convert fixture: {e}"))?;
    let local = local_name
        .unwrap_or(plan.suggested_instance_name.as_str())
        .to_string();
    validate_local_name(&local)?;
    let mut ctx = open_authority()?;
    if ctx.snapshot.mcp().mcp_servers.contains_key(&local) {
        bail!("local name `{local}` already exists");
    }
    let change = GlobalMcpServerChange::Install {
        name: local.clone(),
        config: plan.config.clone(),
    };
    let preview = ctx.preview_server(&change)?;
    let _ = redact_json_value(&preview.document);
    if !confirm("Install fixture into global settings?", yes)? {
        bail!("cancelled");
    }
    ctx.apply_server(&change)?;
    let op_id = format!("cli-fixture-install-{}", Uuid::now_v7());
    let report = apply_upsert(runtime, &local, &op_id, &plan.config, false).await;
    let _ = report;
    Ok(local)
}

pub async fn uninstall_local(local: &str, yes: bool, runtime: &dyn SessionRuntime) -> Result<()> {
    cmd_uninstall(local, yes, runtime).await
}
