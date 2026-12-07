//! Doctor Phase 1 回归：静态零副作用、准入跳过、可选不阻塞、脱敏、混合来源。

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use peri_acp_types::plugin::{
    ConfigSource, McpRegistryInputDecl, McpRegistryInstallRef, McpRegistryProvenance,
    McpServerConfig,
};

use super::{
    admission_decision, analyze_dependencies, diagnose_deep, diagnose_static, extract_template_vars,
    ordinary_skip_reason, AdmissionDecision, DeepProbe, DeepProbeOutcome, DiagnosticMode,
    DiagnosticStatus, MapEnv, TemplateRefKind,
};

fn blank_config() -> McpServerConfig {
    McpServerConfig {
        command: None,
        args: None,
        env: None,
        url: None,
        headers: None,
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
        x_registry: None,
    }
}

fn global_npm_registry(secret_env: &str) -> McpServerConfig {
    let mut cfg = blank_config();
    cfg.command = Some("npx".into());
    cfg.args = Some(vec![
        "-y".into(),
        "@example/search-mcp@4.7.2".into(),
    ]);
    cfg.env = Some(HashMap::from([(
        secret_env.to_string(),
        format!("${{{secret_env}}}"),
    )]));
    cfg.source = Some(ConfigSource::Global(PathBuf::from("/tmp/peri-doctor-test")));
    cfg.x_registry = Some(McpRegistryProvenance {
        registry: "https://registry.example.org".into(),
        name: "org.example/search".into(),
        version: "2.1.0".into(),
        install: McpRegistryInstallRef::Npm {
            registry_base_url: "https://npm.example.org/".into(),
            identifier: "@example/search-mcp".into(),
            version: "4.7.2".into(),
        },
        inputs: vec![McpRegistryInputDecl {
            env: secret_env.into(),
            target: format!("/env/{secret_env}"),
            required: true,
            secret: true,
        }],
    });
    cfg
}

fn handwritten_http(optional_env: &str) -> McpServerConfig {
    let mut cfg = blank_config();
    cfg.url = Some("https://docs.example.org/mcp".into());
    cfg.headers = Some(HashMap::from([(
        "X-Optional".into(),
        format!("${{{optional_env}}}"),
    )]));
    cfg.source = Some(ConfigSource::Project(PathBuf::from("/tmp/project")));
    // 无 x-registry：手写模板推断为必需。
    cfg
}

fn handwritten_with_optional_registry_input(optional_env: &str) -> McpServerConfig {
    let mut cfg = handwritten_http(optional_env);
    cfg.x_registry = Some(McpRegistryProvenance {
        registry: "https://registry.example.org".into(),
        name: "org.example/docs".into(),
        version: "1.0.0".into(),
        install: McpRegistryInstallRef::StreamableHttp {
            url: "https://docs.example.org/mcp".into(),
        },
        inputs: vec![McpRegistryInputDecl {
            env: optional_env.into(),
            target: "/headers/X-Optional".into(),
            required: false,
            secret: false,
        }],
    });
    cfg
}

#[test]
fn extract_template_vars_does_not_expand() {
    let vars = extract_template_vars("Bearer ${SECRET_TOKEN} / ${OTHER}");
    assert_eq!(vars, vec!["SECRET_TOKEN".to_string(), "OTHER".to_string()]);
}

#[test]
fn registry_required_secret_missing_blocks_and_never_leaks_value() {
    let secret_name = "DOCTOR_TEST_SECRET_NEVER_LEAK_AA11";
    let secret_value = "super-secret-value-should-never-appear-zz99";
    let mut env = MapEnv::default();
    // 故意放入值：分析与报告都不得带回。
    env.entries
        .insert(secret_name.into(), secret_value.into());

    let cfg = global_npm_registry(secret_name);
    let analysis = analyze_dependencies(&cfg, &env);
    assert!(analysis.missing_required_host_envs().is_empty());

    // 缺失时
    let empty = MapEnv::default();
    let missing = analyze_dependencies(&cfg, &empty);
    assert_eq!(
        missing.missing_required_host_envs(),
        vec![secret_name.to_string()]
    );

    let mut servers = BTreeMap::new();
    servers.insert("search".into(), cfg);
    let report = diagnose_static(&servers, &empty);
    let json = report.to_json_string();
    assert!(
        !json.contains(secret_value),
        "secret value leaked into doctor JSON"
    );
    assert!(json.contains(secret_name));
    assert!(report.has_blocking());
}

#[test]
fn optional_missing_does_not_block_admission() {
    let optional = "DOCTOR_OPTIONAL_TOKEN_BB22";
    let cfg = handwritten_with_optional_registry_input(optional);
    let empty = MapEnv::default();
    assert_eq!(admission_decision(&cfg, &empty), AdmissionDecision::Allow);
    assert!(ordinary_skip_reason(&cfg, &empty).is_none());

    let mut servers = BTreeMap::new();
    servers.insert("docs".into(), cfg);
    let report = diagnose_static(&servers, &empty);
    assert!(!report.has_blocking());
    let warn = report.roots[0]
        .children
        .iter()
        .flat_map(|c| c.children.iter())
        .find(|n| n.id == format!("env.{optional}"))
        .expect("optional env node");
    assert_eq!(warn.status, DiagnosticStatus::Warn);
    assert!(!warn.blocking);
}

#[test]
fn handwritten_without_optionality_is_inferred_required() {
    let var = "DOCTOR_HANDWRITTEN_REQ_CC33";
    let cfg = handwritten_http(var);
    let empty = MapEnv::default();
    let analysis = analyze_dependencies(&cfg, &empty);
    let host = analysis
        .refs
        .iter()
        .find_map(|r| match &r.kind {
            TemplateRefKind::HostEnv {
                name,
                required,
                inferred,
                ..
            } if name == var => Some((*required, *inferred)),
            _ => None,
        })
        .expect("host env ref");
    assert_eq!(host, (true, true));
    assert!(matches!(
        admission_decision(&cfg, &empty),
        AdmissionDecision::Skip { .. }
    ));
}

#[test]
fn system_mcp_keeps_existing_contract() {
    let mut cfg = global_npm_registry("DOCTOR_SYS_DD44");
    cfg.system_mcp = Some(true);
    let empty = MapEnv::default();
    assert_eq!(
        admission_decision(&cfg, &empty),
        AdmissionDecision::SystemKeepExisting
    );
    assert!(ordinary_skip_reason(&cfg, &empty).is_none());
}

#[test]
fn mixed_global_and_handwritten_shapes_in_one_report() {
    let mut servers = BTreeMap::new();
    servers.insert(
        "search".into(),
        global_npm_registry("DOCTOR_MIX_SECRET_EE55"),
    );
    servers.insert(
        "docs".into(),
        handwritten_with_optional_registry_input("DOCTOR_MIX_OPT_FF66"),
    );
    let empty = MapEnv::default();
    let report = diagnose_static(&servers, &empty);
    assert_eq!(report.mode, DiagnosticMode::Static);
    assert_eq!(report.roots.len(), 2);
    assert!(report.has_blocking(), "registry required missing should block");
    let json = report.to_json_string();
    assert!(json.contains("search"));
    assert!(json.contains("docs"));
    assert!(json.contains("global") || json.contains("project"));
}

#[test]
fn static_diagnose_has_no_side_effects_on_settings_or_env() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let settings = tmp.path().join("settings.json");
    std::fs::write(&settings, r#"{"config":{"mcpServers":{}}}"#).unwrap();
    let before = std::fs::read(&settings).unwrap();
    let marker = format!("DOCTOR_SIDE_EFFECT_{}", uuid::Uuid::new_v4());
    assert!(std::env::var(&marker).is_err());

    let mut servers = BTreeMap::new();
    let mut cfg = global_npm_registry("DOCTOR_SIDE_SECRET_GG77");
    cfg.source = Some(ConfigSource::Global(settings.clone()));
    servers.insert("search".into(), cfg);

    let env = MapEnv::default();
    let _report = diagnose_static(&servers, &env);

    assert_eq!(std::fs::read(&settings).unwrap(), before);
    assert!(std::env::var(&marker).is_err());
    // 静态路径不得把 MapEnv 写回进程环境。
    assert!(std::env::var("DOCTOR_SIDE_SECRET_GG77").is_err());
}

struct CountingProbe {
    calls: AtomicUsize,
    spawned: AtomicBool,
}

#[async_trait]
impl DeepProbe for CountingProbe {
    async fn probe(
        &self,
        _name: &str,
        _config: &McpServerConfig,
    ) -> DeepProbeOutcome {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.spawned.store(true, Ordering::SeqCst);
        DeepProbeOutcome::ProbedOk { tool_count: 0 }
    }
}

#[tokio::test]
async fn deep_skips_connect_when_required_missing_and_marks_deep() {
    let probe = CountingProbe {
        calls: AtomicUsize::new(0),
        spawned: AtomicBool::new(false),
    };
    let mut servers = BTreeMap::new();
    servers.insert(
        "search".into(),
        global_npm_registry("DOCTOR_DEEP_SECRET_HH88"),
    );
    let empty = MapEnv::default();
    let report = diagnose_deep(&servers, &["search".into()], &empty, &probe).await;
    assert_eq!(report.mode, DiagnosticMode::Deep);
    assert_eq!(probe.calls.load(Ordering::SeqCst), 0);
    assert!(!probe.spawned.load(Ordering::SeqCst));
    let connection = report.roots[0]
        .children
        .iter()
        .find(|c| c.id == "connection")
        .expect("connection node");
    assert_eq!(connection.mode, DiagnosticMode::Deep);
    assert_eq!(connection.status, DiagnosticStatus::Skip);
}

#[tokio::test]
async fn deep_does_not_auto_start_disabled() {
    let probe = CountingProbe {
        calls: AtomicUsize::new(0),
        spawned: AtomicBool::new(false),
    };
    let mut cfg = handwritten_with_optional_registry_input("DOCTOR_DEEP_OPT_II99");
    cfg.disabled = Some(true);
    let mut servers = BTreeMap::new();
    servers.insert("docs".into(), cfg);
    let report = diagnose_deep(&servers, &["docs".into()], &MapEnv::default(), &probe).await;
    assert_eq!(probe.calls.load(Ordering::SeqCst), 0);
    let connection = report.roots[0]
        .children
        .iter()
        .find(|c| c.id == "connection")
        .unwrap();
    assert_eq!(connection.status, DiagnosticStatus::Skip);
}

#[tokio::test]
async fn deep_probes_when_deps_ok() {
    let probe = CountingProbe {
        calls: AtomicUsize::new(0),
        spawned: AtomicBool::new(false),
    };
    let optional = "DOCTOR_DEEP_OK_JJ00";
    let env = MapEnv::default();
    // 可选缺失也不阻塞；无其它必需项。
    let cfg = handwritten_with_optional_registry_input(optional);
    let mut servers = BTreeMap::new();
    servers.insert("docs".into(), cfg);
    let report = diagnose_deep(&servers, &["docs".into()], &env, &probe).await;
    assert_eq!(probe.calls.load(Ordering::SeqCst), 1);
    let connection = report.roots[0]
        .children
        .iter()
        .find(|c| c.id == "connection")
        .unwrap();
    assert_eq!(connection.status, DiagnosticStatus::Pass);
    assert!(connection.message.contains("reclaimed") || connection.message.contains("connected"));
}

#[test]
fn plugin_placeholders_are_not_host_required() {
    let mut cfg = blank_config();
    cfg.command = Some("${CLAUDE_PLUGIN_ROOT}/bin/tool".into());
    cfg.args = Some(vec!["--data".into(), "${CLAUDE_PLUGIN_DATA}".into()]);
    cfg.env = Some(HashMap::from([(
        "KEY".into(),
        "${user_config.apiKey}".into(),
    )]));
    let analysis = analyze_dependencies(&cfg, &MapEnv::default());
    assert!(analysis.missing_required_host_envs().is_empty());
    assert!(analysis
        .refs
        .iter()
        .any(|r| matches!(r.kind, TemplateRefKind::PluginRoot)));
    assert!(analysis
        .refs
        .iter()
        .any(|r| matches!(r.kind, TemplateRefKind::PluginData)));
    assert!(analysis
        .refs
        .iter()
        .any(|r| matches!(r.kind, TemplateRefKind::UserConfig { .. })));
}

#[test]
fn http_url_structure_rejects_empty_and_bad_scheme() {
    let mut cfg = blank_config();
    cfg.url = Some(String::new());
    let analysis = analyze_dependencies(&cfg, &MapEnv::default());
    assert!(!analysis.http.as_ref().unwrap().url_ok);

    cfg.url = Some("ftp://${HOST}/mcp".into());
    let analysis = analyze_dependencies(&cfg, &MapEnv::default());
    assert!(!analysis.http.as_ref().unwrap().url_ok);

    cfg.url = Some("https://${HOST}/mcp".into());
    let analysis = analyze_dependencies(&cfg, &MapEnv::default());
    assert!(analysis.http.as_ref().unwrap().url_ok);
}

/// 证明静态路径不经 DeepProbe / 不调用业务工具端口。
struct ForbiddenProbe;

#[async_trait]
impl DeepProbe for ForbiddenProbe {
    async fn probe(
        &self,
        _name: &str,
        _config: &McpServerConfig,
    ) -> DeepProbeOutcome {
        panic!("static diagnose must not invoke deep probe");
    }
}

#[test]
fn static_path_does_not_need_probe() {
    let _guard = Arc::new(ForbiddenProbe);
    let mut servers = BTreeMap::new();
    servers.insert(
        "docs".into(),
        handwritten_with_optional_registry_input("DOCTOR_STATIC_ONLY_KK11"),
    );
    let report = diagnose_static(&servers, &MapEnv::default());
    assert_eq!(report.mode, DiagnosticMode::Static);
}

#[test]
fn static_root_keeps_scope_transport_and_conclusion_separate() {
    let secret = "DOCTOR_SPLIT_TOKEN_B7E1";
    let mut env = MapEnv::default();
    env.entries.insert(secret.to_string(), "present".into());
    let mut servers = BTreeMap::new();
    servers.insert("search".into(), global_npm_registry(secret));

    let report = diagnose_static(&servers, &env);
    let root = &report.roots[0];
    assert_eq!(root.scope, Some(super::DiagnosticScope::Global));
    assert_eq!(root.transport.as_deref(), Some("stdio"));
    assert_eq!(root.message, "dependencies ok (static)");
}

#[test]
fn builtin_inproc_instance_passes_without_external_transport() {
    let mut cfg = blank_config();
    cfg.system_mcp = Some(true);
    cfg.source = Some(ConfigSource::Builtin {
        instance: "peri".into(),
    });
    let mut servers = BTreeMap::new();
    servers.insert("peri".into(), cfg);

    let report = diagnose_static(&servers, &MapEnv::default());
    let root = &report.roots[0];
    assert_eq!(root.scope, Some(super::DiagnosticScope::Builtin));
    assert_eq!(root.transport.as_deref(), Some("inproc"));
    assert_eq!(root.status, DiagnosticStatus::Pass);
    let connection = root
        .children
        .iter()
        .find(|node| node.id == "connection")
        .expect("connection node");
    assert_eq!(connection.status, DiagnosticStatus::Pass);
    assert_eq!(connection.message, "in-process server assembled by the host");
}
