//! `peri mcp` clap 子命令树（设计 §10.2）。

use clap::{Args, Subcommand};

#[derive(Debug, Subcommand)]
pub enum McpCommand {
    /// List local MCP instances (offline)
    List,
    /// Manage Registry sources
    Registry {
        #[command(subcommand)]
        action: RegistryCommand,
    },
    /// Search or browse a Registry
    Search {
        /// Search query (empty = browse latest)
        query: Option<String>,
        /// Registry alias (required when multiple sources are enabled)
        #[arg(long)]
        registry: Option<String>,
        #[arg(long)]
        limit: Option<u32>,
        #[arg(long)]
        cursor: Option<String>,
    },
    /// Show Registry entry detail and install plan
    Show {
        /// Catalog server name (e.g. org.example/search)
        name: String,
        #[arg(long)]
        registry: Option<String>,
        #[arg(long)]
        version: Option<String>,
    },
    /// Install one Registry entry into global .mcp.json
    Install {
        name: String,
        #[arg(long)]
        registry: Option<String>,
        #[arg(long)]
        version: Option<String>,
        /// Local instance name
        #[arg(long = "as")]
        as_name: Option<String>,
        /// Non-interactive confirm (conflicts must already be resolved)
        #[arg(long)]
        yes: bool,
    },
    /// Check managed instances against Registry (read-only)
    Check {
        /// Local instance name (omit = all managed)
        local: Option<String>,
    },
    /// Update a managed instance (or --all)
    Update {
        /// Local instance name
        local: Option<String>,
        #[arg(long)]
        version: Option<String>,
        /// Preview and update all managed instances
        #[arg(long)]
        all: bool,
        #[arg(long)]
        yes: bool,
    },
    /// Uninstall a global managed instance
    Uninstall {
        local: String,
        #[arg(long)]
        yes: bool,
    },
    /// Diagnose MCP dependencies
    Doctor {
        /// Limit to one local instance
        local: Option<String>,
        /// Active probe (requires target; may connect)
        #[arg(long)]
        deep: bool,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum RegistryCommand {
    /// List configured Registry sources
    List,
    /// Add an anonymous Registry source
    Add {
        alias: String,
        #[arg(name = "base-url")]
        base_url: String,
        #[arg(long)]
        yes: bool,
    },
    /// Enable a source
    Enable {
        alias: String,
        #[arg(long)]
        yes: bool,
    },
    /// Disable a source
    Disable {
        alias: String,
        #[arg(long)]
        yes: bool,
    },
    /// Remove a source (builtin official → persist disabled)
    Remove {
        alias: String,
        #[arg(long)]
        yes: bool,
    },
}

/// Shared top-level parser for unit tests (`peri mcp …`).
#[derive(Debug, clap::Parser)]
#[command(name = "peri")]
pub struct McpCliParser {
    #[command(subcommand)]
    pub command: McpTop,
}

#[derive(Debug, Subcommand)]
pub enum McpTop {
    Mcp {
        #[command(subcommand)]
        action: McpCommand,
    },
}

#[derive(Debug, Args)]
pub struct EmptyArgs;
