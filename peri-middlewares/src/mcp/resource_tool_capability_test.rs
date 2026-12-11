//! `McpResourceTool` 能力继承与 denied scheme 测试。

use super::{empty_registry, make_connected_pool, resource_server, McpResourceTool};
use peri_acp_types::meta_harness::ExecutionProfile;
use peri_agent::tools::BaseTool as _;
use rmcp::RoleClient;
use std::sync::Arc;

/// 资源读取面与工具面共用能力表：Child / Workflow 不继承 kanban，Main 可在能力
/// 开启时读取；beta off / workspace 关闭时 Main 也被拒。
#[tokio::test]
async fn resource_reads_follow_capability_inheritance() {
    let (client_io, server_io) = tokio::io::duplex(8192);
    tokio::spawn(resource_server(
        server_io,
        vec![
            ("kanban://snapshot", "{\"ok\":true}"),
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

    let main_prefixes = crate::mcp::builtin::denied_resource_prefixes(
        std::iter::empty::<&str>(),
        ExecutionProfile::Main,
    );
    assert!(
        !main_prefixes.contains(&"kanban://"),
        "Main 能力开启时不得拒绝 kanban 资源"
    );
    let output = read(main_prefixes, "kanban://snapshot")
        .await
        .expect("Main 必须可读 kanban 资源");
    assert!(output.contains("ok"), "实际: {output:?}");

    for profile in [
        ExecutionProfile::Child,
        ExecutionProfile::Workflow {
            broker: false,
            permission_mode: false,
        },
    ] {
        let prefixes =
            crate::mcp::builtin::denied_resource_prefixes(std::iter::empty::<&str>(), profile);
        assert!(
            prefixes.contains(&"kanban://"),
            "{profile:?} 不得继承 kanban 资源"
        );
        let error = read(prefixes.clone(), "kanban://snapshot")
            .await
            .expect_err("继承面必须拒绝");
        assert!(
            error.to_string().contains("未对当前 Agent 开启"),
            "实际: {error}"
        );

        for uri in [
            "KANBAN://snapshot",
            "KANBAN:/snapshot",
            "kanban:snapshot",
            "kanban:/snapshot",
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
            " kanban://snapshot",
            "\tkanban://snapshot",
            "kanban://snapshot ",
            "kanban%3A//snapshot",
        ] {
            let error = read(prefixes.clone(), uri)
                .await
                .expect_err("畸形 URI 必须拒绝");
            assert!(error.to_string().contains("URI 无效"), "{uri}: {error}");
        }

        let skill = read(prefixes, "skill://demo/SKILL.md")
            .await
            .expect("Child 的其他资源不得被误伤");
        assert!(skill.contains("Demo"), "实际: {skill:?}");
    }

    for closed in [["kanban"], ["workspace"]] {
        let prefixes =
            crate::mcp::builtin::denied_resource_prefixes(closed, ExecutionProfile::Main);
        assert!(
            prefixes.contains(&"kanban://"),
            "{closed:?} 关闭后 Main 也不得读取"
        );
        assert!(read(prefixes, "kanban://snapshot").await.is_err());
    }
}
