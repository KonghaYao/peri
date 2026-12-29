//! MCP CLI 解析与 tempfile 安装/卸载回归（禁止写 ~/.peri）。

use super::*;
use crate::mcp_cli::context::{IsolatedConfigHome, open_authority};
use clap::Parser;
use peri_mcp_core::registry::convert_server_detail;
use serial_test::serial;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

fn fixture(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../peri-mcp-core/tests/fixtures/registry")
        .join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read fixture {name}: {e}"))
}

// 用例表把「argv → 判定闭包」成对存放，别名只会把这一处局部形状搬远。
#[allow(clippy::type_complexity)]
#[test]
fn parses_mcp_command_tree() {
    let cases: &[(&[&str], fn(&McpCommand) -> bool)] = &[
        (&["peri", "mcp", "list"], |c| matches!(c, McpCommand::List)),
        (&["peri", "mcp", "registry", "list"], |c| {
            matches!(
                c,
                McpCommand::Registry {
                    action: RegistryCommand::List
                }
            )
        }),
        (
            &[
                "peri",
                "mcp",
                "registry",
                "add",
                "team",
                "https://registry.example.org/catalog",
            ],
            |c| {
                matches!(
                    c,
                    McpCommand::Registry {
                        action: RegistryCommand::Add { alias, base_url, .. }
                    } if alias == "team" && base_url.contains("example.org")
                )
            },
        ),
        (
            &[
                "peri",
                "mcp",
                "search",
                "filesystem",
                "--registry",
                "official",
            ],
            |c| {
                matches!(
                    c,
                    McpCommand::Search {
                        query: Some(q),
                        registry: Some(r),
                        ..
                    } if q == "filesystem" && r == "official"
                )
            },
        ),
        (
            &[
                "peri",
                "mcp",
                "show",
                "org.example/search",
                "--registry",
                "official",
                "--version",
                "2.1.0",
            ],
            |c| {
                matches!(
                    c,
                    McpCommand::Show {
                        name,
                        version: Some(v),
                        ..
                    } if name == "org.example/search" && v == "2.1.0"
                )
            },
        ),
        (
            &[
                "peri",
                "mcp",
                "install",
                "org.example/search",
                "--registry",
                "official",
                "--as",
                "search",
                "--yes",
            ],
            |c| {
                matches!(
                    c,
                    McpCommand::Install {
                        as_name: Some(a),
                        yes: true,
                        ..
                    } if a == "search"
                )
            },
        ),
        (&["peri", "mcp", "check"], |c| {
            matches!(c, McpCommand::Check { local: None })
        }),
        (&["peri", "mcp", "update", "--all", "--yes"], |c| {
            matches!(
                c,
                McpCommand::Update {
                    all: true,
                    yes: true,
                    ..
                }
            )
        }),
        (&["peri", "mcp", "uninstall", "search", "--yes"], |c| {
            matches!(
                c,
                McpCommand::Uninstall { local, yes: true } if local == "search"
            )
        }),
        (
            &["peri", "mcp", "doctor", "search", "--deep", "--json"],
            |c| {
                matches!(
                    c,
                    McpCommand::Doctor {
                        local: Some(l),
                        deep: true,
                        json: true,
                    } if l == "search"
                )
            },
        ),
    ];

    for (argv, pred) in cases {
        let parsed =
            McpCliParser::try_parse_from(*argv).unwrap_or_else(|e| panic!("parse {:?}: {e}", argv));
        let McpTop::Mcp { action } = parsed.command;
        assert!(pred(&action), "predicate failed for {argv:?}");
    }
}

#[test]
fn convert_fixture_without_network() {
    let json = fixture("design_npm_detail.json");
    let detail: peri_mcp_core::registry::RegistryServerDetail =
        serde_json::from_str(&json).expect("fixture schema");
    let plan = convert_server_detail(&detail, "https://registry.example.org")
        .expect("npm fixture converts");
    assert_eq!(plan.suggested_instance_name, "search");
    assert_eq!(plan.config.command.as_deref(), Some("npx"));
    let redacted = super::redact::redact_server_config(&plan.config);
    assert!(!redacted.to_string().contains("super-secret"));
}

#[tokio::test]
#[serial]
async fn install_rejects_reserved_and_duplicate_local_names() {
    let _home = IsolatedConfigHome::enter();
    _home.write_settings(r#"{"config":{"active_alias":"sonnet"}}"#);
    let json = fixture("design_npm_detail.json");

    let reserved = install_from_detail_json(
        &json,
        "https://registry.example.org",
        Some("peri"),
        true,
        &DisconnectedRuntime,
    )
    .await
    .expect_err("builtin reserved name must fail");
    assert!(
        reserved
            .to_string()
            .to_ascii_lowercase()
            .contains("reserved")
            || reserved.to_string().contains("peri"),
        "unexpected error: {reserved}"
    );

    let first = install_from_detail_json(
        &json,
        "https://registry.example.org",
        Some("search"),
        true,
        &DisconnectedRuntime,
    )
    .await
    .expect("first install");
    assert_eq!(first, "search");

    let dup = install_from_detail_json(
        &json,
        "https://registry.example.org",
        Some("search"),
        true,
        &DisconnectedRuntime,
    )
    .await
    .expect_err("duplicate local name must fail");
    assert!(
        dup.to_string().contains("already exists"),
        "unexpected error: {dup}"
    );
}

#[tokio::test]
#[serial]
async fn tempfile_install_uninstall_roundtrip() {
    let _home = IsolatedConfigHome::enter();
    // 空 settings：首次写入应创建 sibling .mcp.json 的 mcpServers。
    _home.write_settings(r#"{"config":{"active_alias":"sonnet"}}"#);
    let mcp_path = _home.temp.path().join(".mcp.json");

    let json = fixture("design_npm_detail.json");
    let local = install_from_detail_json(
        &json,
        "https://registry.example.org",
        Some("search"),
        true,
        &DisconnectedRuntime,
    )
    .await
    .expect("fixture install");
    assert_eq!(local, "search");

    let mcp_file: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&mcp_path).unwrap()).unwrap();
    assert_eq!(
        mcp_file["mcpServers"]["search"]["x-registry"]["name"],
        "org.example/search"
    );
    assert_eq!(
        mcp_file["mcpServers"]["search"]["env"]["SEARCH_TOKEN"],
        "${SEARCH_TOKEN}"
    );
    let settings: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(_home.settings_path()).unwrap()).unwrap();
    assert!(settings.get("mcpServers").is_none());
    assert!(
        settings
            .get("config")
            .and_then(|c| c.get("mcpServers"))
            .is_none()
    );

    // list / doctor via command surface
    let code = run(McpCommand::List).await.expect("list");
    assert_eq!(code, 0);

    let doctor = run(McpCommand::Doctor {
        local: Some("search".into()),
        deep: false,
        json: true,
    })
    .await
    .expect("doctor");
    // 缺 SEARCH_TOKEN → blocking → exit 1
    assert_eq!(doctor, 1);

    uninstall_local("search", true, &DisconnectedRuntime)
        .await
        .expect("uninstall");
    let mcp_file: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&mcp_path).unwrap()).unwrap();
    assert!(
        mcp_file["mcpServers"]
            .as_object()
            .map(|o| !o.contains_key("search"))
            .unwrap_or(true)
    );
}

#[tokio::test]
#[serial]
async fn registry_add_list_disable_roundtrip() {
    let _home = IsolatedConfigHome::enter();
    _home.write_settings("{}");

    let code = run_with_runtime(
        McpCommand::Registry {
            action: RegistryCommand::Add {
                alias: "team".into(),
                base_url: "https://registry.example.org/catalog".into(),
                yes: true,
            },
        },
        &DisconnectedRuntime,
    )
    .await
    .expect("add");
    assert_eq!(code, 0);

    let code = run(McpCommand::Registry {
        action: RegistryCommand::List,
    })
    .await
    .expect("list");
    assert_eq!(code, 0);

    let code = run(McpCommand::Registry {
        action: RegistryCommand::Disable {
            alias: "team".into(),
            yes: true,
        },
    })
    .await
    .expect("disable");
    assert_eq!(code, 0);

    let settings: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(_home.settings_path()).unwrap()).unwrap();
    assert_eq!(
        settings["config"]["mcpRegistries"]["team"]["disabled"],
        true
    );
}

#[tokio::test]
#[serial]
async fn install_reports_deferred_runtime_without_host() {
    let _home = IsolatedConfigHome::enter();
    _home.write_settings("{}");
    let json = fixture("design_http_detail.json");
    let local = install_from_detail_json(
        &json,
        "https://registry.example.org",
        Some("docs"),
        true,
        &DisconnectedRuntime,
    )
    .await
    .expect("http install");
    assert_eq!(local, "docs");
}

struct RecordingRuntime {
    events: Arc<Mutex<Vec<String>>>,
}

#[async_trait::async_trait]
impl SessionRuntime for RecordingRuntime {
    fn is_connected(&self) -> bool {
        true
    }

    async fn reconcile_upsert(
        &self,
        local_name: &str,
        operation_id: &str,
        _config: &peri_acp_types::plugin::McpServerConfig,
        _project_shadowed: bool,
    ) -> Result<String, String> {
        self.events
            .lock()
            .unwrap()
            .push(format!("upsert:{local_name}:{operation_id}"));
        Ok("upserted".into())
    }

    async fn reconcile_remove(
        &self,
        local_name: &str,
        operation_id: &str,
    ) -> Result<String, String> {
        self.events
            .lock()
            .unwrap()
            .push(format!("remove:{local_name}:{operation_id}"));
        Ok("removed".into())
    }
}

#[tokio::test]
#[serial]
async fn connected_runtime_receives_reconcile() {
    let _home = IsolatedConfigHome::enter();
    _home.write_settings("{}");
    let events = Arc::new(Mutex::new(Vec::new()));
    let runtime = RecordingRuntime {
        events: events.clone(),
    };
    let json = fixture("design_npm_detail.json");
    let local = install_from_detail_json(
        &json,
        "https://registry.example.org",
        Some("search"),
        true,
        &runtime,
    )
    .await
    .expect("install with runtime");
    uninstall_local(&local, true, &runtime)
        .await
        .expect("uninstall with runtime");
    let log = events.lock().unwrap().clone();
    assert!(log.iter().any(|e| e.starts_with("upsert:search:")));
    assert!(log.iter().any(|e| e.starts_with("remove:search:")));
}

#[test]
#[serial]
fn peri_home_overrides_default_config_path() {
    let temp = tempfile::tempdir().unwrap();
    let previous = std::env::var_os("PERI_HOME");
    let previous_path = crate::config::config_path();
    crate::config::set_global_config_path(None);
    // SAFETY: serial test
    unsafe {
        std::env::set_var("PERI_HOME", temp.path());
    }
    let resolved = resolve_global_settings_path();
    assert_eq!(resolved, temp.path().join("settings.json"));
    crate::config::set_global_config_path(Some(previous_path));
    unsafe {
        match previous {
            Some(v) => std::env::set_var("PERI_HOME", v),
            None => std::env::remove_var("PERI_HOME"),
        }
    }
}

struct ConfigPathRestore {
    previous_path: PathBuf,
    previous_peri_home: Option<std::ffi::OsString>,
}

impl ConfigPathRestore {
    fn enter() -> Self {
        Self {
            previous_path: crate::config::config_path(),
            previous_peri_home: std::env::var_os("PERI_HOME"),
        }
    }
}

impl Drop for ConfigPathRestore {
    fn drop(&mut self) {
        crate::config::set_global_config_path(Some(self.previous_path.clone()));
        // SAFETY: serial tests in this module.
        unsafe {
            match &self.previous_peri_home {
                Some(v) => std::env::set_var("PERI_HOME", v),
                None => std::env::remove_var("PERI_HOME"),
            }
        }
    }
}

#[test]
#[serial]
fn config_file_and_peri_home_derive_sibling_mcp_path() {
    let _restore = ConfigPathRestore::enter();
    let temp = tempfile::tempdir().unwrap();

    // --config-file (set_global_config_path) 决定 settings 路径，MCP 路径取同目录 .mcp.json。
    let custom_dir = temp.path().join("custom");
    let custom_settings = custom_dir.join("settings.json");
    crate::config::set_global_config_path(Some(custom_settings.clone()));
    // SAFETY: serial test.
    unsafe {
        std::env::set_var("PERI_HOME", temp.path().join("unused-home"));
    }
    assert_eq!(resolve_global_settings_path(), custom_settings);
    let ctx = open_authority().expect("open authority for --config-file");
    assert_eq!(ctx.global_mcp_path(), custom_dir.join(".mcp.json"));
    assert!(
        custom_dir.is_dir(),
        "open_authority creates the parent directory for sibling .mcp.json"
    );
    drop(ctx);

    // 无 --config-file 时 PERI_HOME 决定 settings 路径，MCP 路径仍取 sibling .mcp.json。
    crate::config::set_global_config_path(None);
    let peri_home = temp.path().join("home");
    std::fs::create_dir_all(&peri_home).unwrap();
    // SAFETY: serial test.
    unsafe {
        std::env::set_var("PERI_HOME", &peri_home);
    }
    assert_eq!(
        resolve_global_settings_path(),
        peri_home.join("settings.json")
    );
    let ctx = open_authority().expect("open authority for PERI_HOME");
    assert_eq!(ctx.global_mcp_path(), peri_home.join(".mcp.json"));
}

#[tokio::test]
#[serial]
async fn legacy_settings_mcp_fields_do_not_affect_list() {
    let _home = IsolatedConfigHome::enter();
    _home.write_settings(
        r#"{
            "mcpServers": {"legacy-top": {"command": "legacy-top-bin"}},
            "mcpCache": false,
            "config": {
                "mcpServers": {"legacy-nested": {"command": "legacy-nested-bin"}},
                "mcpCache": false
            }
        }"#,
    );
    let mcp_path = _home.temp.path().join(".mcp.json");
    std::fs::write(
        &mcp_path,
        r#"{"mcpServers":{"from-file":{"command":"file-bin"}}}"#,
    )
    .unwrap();

    let ctx = open_authority().expect("open authority");
    let servers = &ctx.snapshot.mcp().mcp_servers;
    assert!(servers.contains_key("from-file"));
    assert!(!servers.contains_key("legacy-top"));
    assert!(!servers.contains_key("legacy-nested"));
    assert_eq!(
        servers["from-file"].source,
        Some(peri_acp_types::plugin::ConfigSource::Global(mcp_path))
    );
    assert_eq!(ctx.snapshot.mcp().mcp_cache, None);

    let code = run(McpCommand::List).await.expect("list");
    assert_eq!(code, 0);
}

#[test]
#[ignore = "live official registry; opt-in only"]
fn live_official_search_filesystem() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let client = peri_middlewares::mcp::registry::RegistryClient::official().unwrap();
        let result = client
            .search("filesystem", Some(5))
            .await
            .expect("live search");
        assert!(!result.response.servers.is_empty());
    });
}
