//! `McpResourceTool` 能力继承与 denied scheme 测试。

use super::{empty_registry, make_connected_pool, resource_server, McpResourceTool};
use peri_acp_types::meta_harness::ExecutionProfile;
use peri_agent::tools::BaseTool as _;
use rmcp::RoleClient;
use std::sync::Arc;

/// 仅主会话可读 Board 通知。关闭能力或依赖后，资源和工具遵守同一策略。
#[tokio::test]
async fn resource_reads_follow_capability_inheritance() {
    let (client_io, server_io) = tokio::io::duplex(8192);
    tokio::spawn(resource_server(
        server_io,
        vec![
            ("board://changes", "{\"ok\":true}"),
            ("skill://demo/SKILL.md", "# Demo\n"),
        ],
    ));
    let running = rmcp::service::serve_directly::<RoleClient, _, _, _, _>(
        (),
        client_io,
        None::<rmcp::model::ServerPeerInfo>,
    );
    let pool = make_connected_pool(running.peer().clone());

    let read = |prefixes: Vec<&'static str>, uri: &'static str| {
        let tool = McpResourceTool::new(Arc::clone(&pool), empty_registry())
            .with_denied_resource_prefixes(prefixes);
        async move {
            tool.invoke(
                serde_json::json!({"server_name": "srv", "uri": uri}),
                peri_agent::tools::ToolContext::new(&[], "."),
            )
            .await
        }
    };

    for profile in [
        ExecutionProfile::Main,
        ExecutionProfile::Child,
        ExecutionProfile::Workflow {
            broker: false,
            permission_mode: false,
        },
    ] {
        let open =
            crate::mcp::builtin::denied_resource_prefixes(std::iter::empty::<&str>(), profile);
        let output = read(open, "board://changes").await;
        if !matches!(profile, ExecutionProfile::Main) {
            assert!(output
                .unwrap_err()
                .to_string()
                .contains("未对当前 Agent 开启"));
        } else {
            assert!(output.expect("Board notification signal").contains("ok"));
        }
        for key in ["board", "BoardMiddleware", "workspace"] {
            let closed = crate::mcp::builtin::denied_resource_prefixes([key], profile);
            for uri in ["board://changes", "board://other"] {
                let error = read(closed.clone(), uri)
                    .await
                    .expect_err("关闭后各层都必须拒绝读取");
                assert!(
                    error.to_string().contains("未对当前 Agent 开启"),
                    "{profile:?}, {key}, {uri}: {error}"
                );
            }
        }

        let prefixes = crate::mcp::builtin::denied_resource_prefixes(["board"], profile);
        for uri in [
            "BOARD://changes",
            "BOARD:/changes",
            "board:changes",
            "board:/changes",
        ] {
            let error = read(prefixes.clone(), uri)
                .await
                .expect_err("scheme 变体不得绕过能力门");
            assert!(
                error.to_string().contains("未对当前 Agent 开启"),
                "{uri}: {error}"
            );
        }
        for uri in [
            " board://changes",
            "\tboard://changes",
            "board://changes ",
            "board%3A//changes",
        ] {
            let error = read(prefixes.clone(), uri)
                .await
                .expect_err("畸形 URI 必须拒绝");
            assert!(error.to_string().contains("URI 无效"), "{uri}: {error}");
        }

        let skill = read(prefixes, "skill://demo/SKILL.md")
            .await
            .expect("关闭看板不得影响其他资源");
        assert!(skill.contains("Demo"), "实际: {skill:?}");
    }
}
