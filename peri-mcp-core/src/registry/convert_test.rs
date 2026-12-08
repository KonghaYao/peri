use super::*;
use serde_json::Value;
use std::path::PathBuf;

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/registry")
        .join(name)
}

fn load_detail(name: &str) -> RegistryServerDetail {
    let text = std::fs::read_to_string(fixture(name)).expect(name);
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("parse {name}: {e}"))
}

fn load_expected_config(name: &str) -> peri_acp_types::plugin::McpServerConfig {
    let text = std::fs::read_to_string(fixture(name)).expect(name);
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("parse {name}: {e}"))
}

fn config_value(config: &peri_acp_types::plugin::McpServerConfig) -> Value {
    serde_json::to_value(config).expect("serialize McpServerConfig")
}

#[test]
fn design_npm_matches_expected_config() {
    let detail = load_detail("design_npm_detail.json");
    let plan = convert_server_detail(&detail, "https://registry.example.org")
        .expect("npm design fixture must convert");
    assert_eq!(plan.suggested_instance_name, "search");
    assert_eq!(plan.lifecycle, RegistryLifecycleStatus::Active);
    // 两边都经 McpServerConfig 序列化，避免 expected fixture 省略 null 可选字段。
    let expected = load_expected_config("expected_npm_config.json");
    assert_eq!(config_value(&plan.config), config_value(&expected));
    assert_eq!(plan.config.x_registry, expected.x_registry);
}

#[test]
fn design_http_matches_expected_config() {
    let detail = load_detail("design_http_detail.json");
    let plan = convert_server_detail(&detail, "https://registry.example.org")
        .expect("http design fixture must convert");
    assert_eq!(plan.suggested_instance_name, "docs");
    assert_eq!(plan.lifecycle, RegistryLifecycleStatus::Unspecified);
    let expected = load_expected_config("expected_http_config.json");
    assert_eq!(config_value(&plan.config), config_value(&expected));
    assert_eq!(plan.config.x_registry, expected.x_registry);
}

#[test]
fn reject_npm_latest_tag() {
    let detail = load_detail("reject_npm_latest_tag.json");
    let err = convert_server_detail(&detail, "https://registry.example.org")
        .expect_err("latest tag must be rejected");
    match err {
        ConvertError::NoSupportedCandidate { rejections } => {
            assert!(
                rejections.iter().any(|r| r.reason.contains("exact")),
                "expected exact-version rejection, got {rejections:?}"
            );
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

#[test]
fn reject_sse_only() {
    let detail = load_detail("reject_sse_only.json");
    let err = convert_server_detail(&detail, "https://registry.example.org")
        .expect_err("sse-only must be rejected");
    match err {
        ConvertError::NoSupportedCandidate { rejections } => {
            assert!(
                rejections
                    .iter()
                    .any(|r| r.reason.contains("streamable-http") || r.reason.contains("sse")),
                "expected sse rejection, got {rejections:?}"
            );
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

#[test]
fn deleted_blocks_install() {
    let detail = load_detail("lifecycle_deleted.json");
    let err = convert_server_detail(&detail, "https://registry.example.org")
        .expect_err("deleted must block install");
    assert_eq!(err, ConvertError::Deleted);
}

#[test]
fn deprecated_converts_but_flagged() {
    let detail = load_detail("lifecycle_deprecated.json");
    let plan = convert_server_detail(&detail, "https://registry.example.org")
        .expect("deprecated remains convertible");
    assert!(plan.lifecycle.is_deprecated());
    assert_eq!(plan.lifecycle, RegistryLifecycleStatus::Deprecated);
    assert_eq!(plan.suggested_instance_name, "old");
    let install = plan.config.x_registry.as_ref().unwrap();
    assert_eq!(install.version, "0.9.0");
}

#[test]
fn mixed_candidates_pick_npm_first() {
    let detail = load_detail("design_mixed_candidates.json");
    let plan = convert_server_detail(&detail, "https://registry.example.org")
        .expect("mixed fixture must pick npm");
    assert_eq!(plan.suggested_instance_name, "mixed");
    let x = plan.config.x_registry.as_ref().expect("x-registry");
    match &x.install {
        peri_acp_types::plugin::McpRegistryInstallRef::Npm {
            identifier,
            version,
            ..
        } => {
            assert_eq!(identifier, "@ex/ok");
            assert_eq!(version, "1.2.3");
        }
        other => panic!("expected npm install, got {other:?}"),
    }
    assert_eq!(plan.config.command.as_deref(), Some("npx"));
    let args = plan.config.args.as_ref().expect("args");
    assert_eq!(args[0], "-y");
    assert!(args.iter().any(|a| a == "@ex/ok@1.2.3"));
    // 第一个 pypi 包应记入拒绝原因；HTTP 候选因 npm 已胜出而不再尝试。
    assert!(
        plan.rejections
            .iter()
            .any(|r| matches!(r.kind, CandidateKind::Package { index: 0 })),
        "pypi candidate should be recorded: {:?}",
        plan.rejections
    );
}

#[test]
fn real_npm_detail_converts() {
    let detail = load_detail("detail_npm.json");
    let plan = convert_server_detail(&detail, "https://registry.modelcontextprotocol.io")
        .expect("captured npm detail");
    assert_eq!(plan.suggested_instance_name, "remote-filesystem");
    assert_eq!(plan.config.command.as_deref(), Some("npx"));
    let args = plan.config.args.as_ref().unwrap();
    assert!(args.contains(&"-y".to_string()));
    assert!(args
        .iter()
        .any(|a| a == "remote-filesystem-mcp-server@0.1.5"));
    assert!(args
        .iter()
        .any(|a| a.starts_with("--registry=https://registry.npmjs.org")));
    let env = plan.config.env.as_ref().unwrap();
    assert_eq!(
        env.get("GCS_BUCKET").map(String::as_str),
        Some("${GCS_BUCKET}")
    );
    let inputs = &plan.config.x_registry.as_ref().unwrap().inputs;
    assert!(inputs.iter().any(|i| i.env == "GCS_BUCKET" && i.required));
}

#[test]
fn real_http_detail_converts() {
    let detail = load_detail("detail_http.json");
    let plan = convert_server_detail(&detail, "https://registry.modelcontextprotocol.io")
        .expect("captured http detail");
    assert_eq!(plan.suggested_instance_name, "air-conditioners");
    assert_eq!(
        plan.config.url.as_deref(),
        Some("https://compare.ac/api/mcp")
    );
    match &plan.config.x_registry.as_ref().unwrap().install {
        peri_acp_types::plugin::McpRegistryInstallRef::StreamableHttp { url } => {
            assert_eq!(url, "https://compare.ac/api/mcp");
        }
        other => panic!("expected streamable-http, got {other:?}"),
    }
}

#[test]
fn suggested_name_uses_last_segment() {
    assert_eq!(suggested_instance_name("org.example/search"), "search");
    assert_eq!(suggested_instance_name("plain"), "plain");
}

#[test]
fn exact_npm_version_rejects_shell_metacharacters_and_non_semver() {
    assert!(is_exact_npm_version("1.2.3"));
    assert!(is_exact_npm_version("0.1.5"));
    assert!(is_exact_npm_version("1.0.0-alpha.1"));
    assert!(is_exact_npm_version("1.0.0+build.3"));
    assert!(!is_exact_npm_version("1.0.0;id"));
    assert!(!is_exact_npm_version("1.0.0$(id)"));
    assert!(!is_exact_npm_version("1.0.0`id`"));
    assert!(!is_exact_npm_version("1.0.0|id"));
    assert!(!is_exact_npm_version("1.0.0&id"));
    assert!(!is_exact_npm_version("latest"));
    assert!(!is_exact_npm_version("^1.2.3"));
    assert!(!is_exact_npm_version("1.2"));
    assert!(!is_exact_npm_version("01.2.3"));
}

#[test]
fn npm_registry_url_must_be_https_allowlisted() {
    assert_eq!(
        normalize_npm_registry_url("https://registry.npmjs.org/").unwrap(),
        "https://registry.npmjs.org"
    );
    assert!(normalize_npm_registry_url("http://registry.npmjs.org")
        .unwrap_err()
        .contains("https"));
    assert!(
        normalize_npm_registry_url("https://user:pass@registry.npmjs.org")
            .unwrap_err()
            .contains("userinfo")
    );
    // 路径中的 `;` / `$()` 不得进入 `--registry=` argv。
    assert!(normalize_npm_registry_url("https://registry.npmjs.org/;curl%20evil").is_err());
    assert!(normalize_npm_registry_url("https://registry.npmjs.org/$(id)").is_err());
}

#[test]
fn convert_rejects_malicious_npm_version_before_argv() {
    let mut detail = load_detail("design_npm_detail.json");
    detail.server.packages[0].version = Some("1.0.0;id".into());
    let err = convert_server_detail(&detail, "https://registry.example.org")
        .expect_err("shell-injected version must not convert");
    match err {
        ConvertError::NoSupportedCandidate { rejections } => {
            assert!(
                rejections
                    .iter()
                    .any(|r| r.reason.contains("exact") || r.reason.contains("shell-unsafe")),
                "{rejections:?}"
            );
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn convert_rejects_malicious_npm_registry_base_url() {
    let mut detail = load_detail("design_npm_detail.json");
    detail.server.packages[0].registry_base_url = Some("https://npm.example.org/;curl$()".into());
    let err = convert_server_detail(&detail, "https://registry.example.org")
        .expect_err("malicious registryBaseUrl must not convert");
    match err {
        ConvertError::NoSupportedCandidate { rejections } => {
            assert!(
                rejections
                    .iter()
                    .any(|r| r.reason.contains("registryBaseUrl")
                        || r.reason.contains("shell-unsafe")
                        || r.reason.contains("invalid")),
                "{rejections:?}"
            );
            // 确认未产生可安装配置（整次转换失败）。
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn convert_rejects_shell_meta_in_package_identifier() {
    let mut detail = load_detail("design_npm_detail.json");
    detail.server.packages[0].identifier = "@example/search-mcp;id".into();
    let err = convert_server_detail(&detail, "https://registry.example.org")
        .expect_err("malicious identifier must not convert");
    match err {
        ConvertError::NoSupportedCandidate { rejections } => {
            assert!(
                rejections
                    .iter()
                    .any(|r| r.reason.contains("invalid npm package")
                        || r.reason.contains("shell-unsafe")),
                "{rejections:?}"
            );
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn convert_rejects_public_http_remote() {
    let mut detail = load_detail("design_http_detail.json");
    detail.server.remotes[0].url = "http://docs.example.org/mcp".into();
    let err = convert_server_detail(&detail, "https://registry.example.org")
        .expect_err("public http remote must be rejected");
    match err {
        ConvertError::NoSupportedCandidate { rejections } => {
            assert!(
                rejections.iter().any(|r| r.reason.contains("https")),
                "{rejections:?}"
            );
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn streamable_http_url_allows_true_loopback_only() {
    assert!(normalize_streamable_http_url("http://127.0.0.1:8080/mcp").is_ok());
    assert!(normalize_streamable_http_url("http://[::1]/mcp").is_ok());
    assert!(normalize_streamable_http_url("http://localhost/mcp").is_ok());

    for url in [
        "http://[2606:4700:4700::1111]/mcp",
        "http://[2001:db8::1]/mcp",
        "http://[fe80::1]/mcp",
    ] {
        let err = normalize_streamable_http_url(url).expect_err(url);
        assert!(
            err.contains("https"),
            "{url} should require https, got {err}"
        );
    }
}
