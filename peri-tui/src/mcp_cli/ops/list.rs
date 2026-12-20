//! Effective MCP instances and their configuration origins.

use super::open_authority;
use anyhow::Result;
use peri_acp_types::plugin::{ConfigSource, McpRegistryInstallRef};

pub(super) fn cmd_list() -> Result<()> {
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

pub(super) fn scope_label(source: Option<&ConfigSource>) -> &'static str {
    match source {
        Some(ConfigSource::Global(_)) => "global",
        Some(ConfigSource::Project(_)) => "project",
        Some(ConfigSource::Plugin) => "plugin",
        Some(ConfigSource::Builtin { .. }) => "builtin",
        Some(ConfigSource::BoardStdio) => "board_stdio",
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
