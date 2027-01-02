pub mod admission;
pub mod config;
pub mod installer;
pub mod loader;
pub mod marketplace;
pub mod types;

pub use admission::PluginSourceAdmission;
pub use config::{
    installed_plugins_path, known_marketplaces_path, load_installed_plugins,
    load_known_marketplaces, load_plugin_manifest, load_plugin_settings, marketplaces_cache_dir,
    plugin_cache_dir, plugin_home, plugin_settings_path, plugins_dir, save_installed_plugins,
    save_known_marketplaces, save_plugin_settings_enabled_plugins, user_home, PluginConfigError,
    PluginSettings,
};
pub use installer::{
    check_updates, cleanup_orphaned_plugins, find_plugin_in_marketplaces, install_plugin,
    remove_from_enabled_plugins, uninstall_plugin, update_enabled_plugins, update_plugin,
    InstallerError, PluginUpdateInfo,
};
pub use loader::{
    load_enabled_plugins, load_enabled_plugins_aggregated,
    load_enabled_plugins_aggregated_readonly, plugin_route_entries, CommandEntry, CommandProvider,
    CommandSource, LoadedPlugin, LoaderError, PluginCommandHandler, PluginCommandProvider,
    PluginLoadResult,
};
pub use marketplace::{
    parse_marketplace_input, AvailablePlugin, MarketplaceEntry, MarketplaceError,
    MarketplaceManager, MarketplaceRefreshEvent, MarketplaceStatus,
};
pub use types::{
    InstallScope, InstalledPlugin, InstalledPlugins, KnownMarketplace, MarketplaceManifest,
    MarketplacePlugin, MarketplaceSource, McpServerEntry, PluginAgent, PluginAuthor, PluginCommand,
    PluginCommandEntry, PluginManifest, PluginOption, PluginOrigin,
};
