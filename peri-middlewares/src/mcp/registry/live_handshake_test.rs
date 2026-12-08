//! H01 live Streamable HTTP handshake（官方 Registry → convert → 真端点发现）。
//!
//! 默认 `#[ignore]`；显式跑：
//! `PERI_REGISTRY_LIVE=1 ./scripts/cargo-rmcp-patched.sh test -p peri-middlewares --lib \
//!   mcp::registry::live_handshake_test -- --ignored --nocapture`
//!
//! 只做 initialize + tools/list + resources/list；不调用会改远程状态的业务工具。
//! 证据只记录名称 / 版本 / 计数，不记录 header、env 或凭据。

use super::*;
use peri_acp_types::plugin::McpRegistryInstallRef;
use peri_mcp_core::registry::{convert_server_detail, RegistryServerDetail};
use std::path::PathBuf;
use std::time::Duration;

const CATALOG_NAME: &str = "ac.tandem/docs-mcp";
const EXPECTED_URL: &str = "https://tandem.ac/mcp";
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);

fn live_enabled() -> bool {
    matches!(
        std::env::var("PERI_REGISTRY_LIVE").as_deref(),
        Ok("1") | Ok("true") | Ok("TRUE")
    )
}

fn fixture_detail(name: &str) -> RegistryServerDetail {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../peri-mcp-core/tests/fixtures/registry")
        .join(name);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {name}: {e}"));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("parse {name}: {e}"))
}

async fn load_docs_mcp_detail() -> (RegistryServerDetail, &'static str) {
    match RegistryClient::official() {
        Ok(client) => match client.latest_detail(CATALOG_NAME).await {
            Ok(result) => (result.response, "live-registry"),
            Err(err) => {
                eprintln!(
                    "live registry detail failed ({err}); falling back to fixture detail_docs_mcp.json"
                );
                (fixture_detail("detail_docs_mcp.json"), "fixture")
            }
        },
        Err(err) => {
            eprintln!(
                "official registry client failed ({err}); falling back to fixture detail_docs_mcp.json"
            );
            (fixture_detail("detail_docs_mcp.json"), "fixture")
        }
    }
}

// 内联超时/握手失败分支只用 panic 消息；`ClientInitializeError` 由 rmcp 定义，测试里无法瘦身。
#[allow(clippy::result_large_err)]
#[tokio::test]
#[ignore = "live Streamable HTTP handshake; set PERI_REGISTRY_LIVE=1 and pass --ignored"]
async fn live_streamable_http_docs_mcp_handshake() {
    if !live_enabled() {
        eprintln!("skip: PERI_REGISTRY_LIVE is not 1");
        return;
    }

    let (detail, detail_source) = load_docs_mcp_detail().await;
    let catalog_name = detail.server.name.clone();
    let catalog_version = detail.server.version.clone();
    assert_eq!(
        catalog_name, CATALOG_NAME,
        "detail must be the tandem docs entry"
    );

    let plan = convert_server_detail(&detail, OFFICIAL_BASE_URL)
        .unwrap_or_else(|e| panic!("convert must succeed for {CATALOG_NAME}: {e}"));
    let url = plan
        .config
        .url
        .as_deref()
        .unwrap_or_else(|| panic!("HTTP install plan must carry url"));
    assert_eq!(url, EXPECTED_URL, "convert URL must match declared remote");
    match &plan
        .config
        .x_registry
        .as_ref()
        .expect("x-registry provenance")
        .install
    {
        McpRegistryInstallRef::StreamableHttp { url: install_url } => {
            assert_eq!(install_url, EXPECTED_URL);
        }
        other => panic!("expected StreamableHttp install ref, got {other:?}"),
    }

    let headers = plan.config.headers.clone().unwrap_or_default();
    // docs-mcp 公开条目无 auth header；若将来出现模板，本用例仍不展开真实密钥。
    assert!(
        headers.is_empty(),
        "H01 docs-mcp fixture/live entry must not require auth headers for anonymous handshake"
    );

    let transport = crate::mcp::client::build_http_transport(url, &headers);
    let mut service = crate::mcp::client::serve_client_auto(
        transport,
        &crate::mcp::apps::McpCapabilityProfile::disabled(),
        HANDSHAKE_TIMEOUT,
    )
    .await
    .unwrap_or_else(|_| panic!("handshake timed out after {}s", HANDSHAKE_TIMEOUT.as_secs()))
    .unwrap_or_else(|e| panic!("handshake failed: {e}"));

    let peer = service.peer();
    let info = peer
        .peer_info()
        .unwrap_or_else(|| panic!("peer_info missing after successful handshake"));
    let protocol = info.protocol_version.to_string();
    let server_info = info
        .server_info
        .as_ref()
        .unwrap_or_else(|| panic!("serverInfo missing after successful handshake"));
    let runtime_name = server_info.name.clone();
    let runtime_version = server_info.version.clone();

    let tools = peer
        .list_tools(None)
        .await
        .unwrap_or_else(|e| panic!("tools/list failed: {e}"));
    let tool_count = tools.tools.len();
    let tool_names: Vec<String> = tools.tools.iter().map(|t| t.name.to_string()).collect();

    let resources = peer.list_resources(None).await;
    let (resource_count, resource_ok) = match resources {
        Ok(listed) => (listed.resources.len(), true),
        Err(err) => {
            // 能力发现：部分远端可不声明 resources；记录失败但不当作握手失败。
            eprintln!("resources/list not available: {err}");
            (0, false)
        }
    };

    // 证据：无 secrets。固定端点与运行时版本分列。
    eprintln!(
        "H01 ok detail_source={detail_source} catalog={catalog_name}@{catalog_version} \
         endpoint={EXPECTED_URL} protocol={protocol} runtime={runtime_name}@{runtime_version} \
         tools={tool_count} resources_ok={resource_ok} resources={resource_count} \
         tool_names={tool_names:?}"
    );

    assert!(
        tool_count > 0 || resource_ok,
        "capability discovery must surface tools and/or resources"
    );

    let _ = service.close_with_timeout(Duration::from_secs(5)).await;
}
