//! 工具调用面的失败投影证据（handler 侧接线：唯一共享助手 `invoke_tool_call`）：
//! 未知工具按协议错误收口（`-32602`，不落到任何已注册工具）；工具执行错误以
//! `is_error` 结果返回，文本为固定规则 + allowlist 恢复原因（不透传路径形状串或输入值）。
//!
//! 从 `peri-middlewares` 的 host wire 证据下沉（2026-09-30）：同一断言主体（工具语义 +
//! 共享投影）不依赖 host 装配，本包直接经 handler 的工具表验证。

use crate::workspace::WorkspaceMcpServer;
use rmcp::model::CallToolRequestParams;
use rmcp::model::CallToolResponse;
use rmcp::model::ErrorCode;
use rmcp::model::{CallToolResult, ContentBlock};
use serde_json::{json, Value};

/// `tools/call` 请求（`arguments` 必须是 JSON object；缺省 = 空对象）。
fn request(name: &str, arguments: Value) -> CallToolRequestParams {
    CallToolRequestParams::new(name.to_string())
        .with_arguments(arguments.as_object().cloned().unwrap_or_default())
}

/// 断言响应是 `Complete` 并取出结果（工具级失败**不是**协议 `Err`）。
fn complete(response: CallToolResponse) -> CallToolResult {
    match response {
        CallToolResponse::Complete(result) => result,
        other => panic!("expected Complete result, got: {other:?}"),
    }
}

fn first_text(result: &CallToolResult) -> Option<String> {
    result.content.iter().find_map(|block| match block {
        ContentBlock::Text(text) => Some(text.text.clone()),
        _ => None,
    })
}

fn server_in(dir: &tempfile::TempDir) -> WorkspaceMcpServer {
    WorkspaceMcpServer::new(dir.path().to_string_lossy().to_string(), None)
}

async fn call(server: &WorkspaceMcpServer, name: &str, args: Value) -> CallToolResult {
    complete(
        peri_mcp_common::invoke_tool_call(server.tools(), &server.cwd, &request(name, args))
            .await
            .expect("工具级错误应作为 MCP 结果返回"),
    )
}

fn assert_outside_workspace(result: &CallToolResult, root: &std::path::Path) {
    assert_eq!(result.is_error, Some(true), "{result:?}");
    let text = first_text(result).unwrap();
    assert!(
        text.contains("path is outside the workspace root"),
        "{text}"
    );
    assert!(text.contains(root.to_str().unwrap()), "{text}");
    assert!(
        text.contains("use a relative path such as \"hello.txt\""),
        "{text}"
    );
}

#[tokio::test]
async fn confined_write_only_creates_paths_inside_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path().canonicalize().unwrap();
    let root = parent.join("workspace");
    std::fs::create_dir(&root).unwrap();
    let cwd = root.to_str().unwrap();
    let confined = WorkspaceMcpServer::standalone_with_policy(cwd, true);
    let inside = root.join("subdir/hello.txt");
    let outside = parent.join("not-created/nested/hello.txt");
    let args = |path: &std::path::Path| json!({"file_path": path, "content": "hello\n"});

    let result = call(&confined, "Write", args(&inside)).await;
    assert_ne!(result.is_error, Some(true), "{result:?}");
    assert_eq!(std::fs::read_to_string(inside).unwrap(), "hello\n");

    let result = call(&confined, "Write", args(&outside)).await;
    assert_outside_workspace(&result, &root);
    assert!(!outside.exists());
    assert!(!parent.join("not-created").exists());
    assert!(super::workspace_mcp_server::rewind_snapshot_target(
        &request("Write", args(&outside)),
        cwd,
        true
    )
    .is_none());

    let result = call(
        &confined,
        "Write",
        json!({"file_path": "../escape/hello.txt", "content": "hello\n"}),
    )
    .await;
    assert_outside_workspace(&result, &root);
    assert!(!parent.join("escape").exists());

    let default = WorkspaceMcpServer::standalone(cwd);
    let result = call(&default, "Write", args(&outside)).await;
    assert_ne!(result.is_error, Some(true), "{result:?}");
    assert_eq!(std::fs::read_to_string(outside).unwrap(), "hello\n");
}

#[tokio::test]
async fn confined_file_tools_reject_out_of_workspace_paths() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path().canonicalize().unwrap();
    let root = parent.join("workspace");
    std::fs::create_dir(&root).unwrap();
    let file = parent.join("outside.txt");
    std::fs::write(&file, "unchanged").unwrap();
    let png = parent.join("outside.png");
    image::RgbImage::new(1, 1).save(&png).unwrap();
    std::fs::copy(&png, root.join("inside.png")).unwrap();
    let server = WorkspaceMcpServer::standalone_with_policy(root.to_str().unwrap(), true);
    let folder = parent.join("not-created");

    for (name, args) in [
        ("Read", json!({"file_path": file})),
        ("Read", json!({"file_path": png})),
        (
            "Edit",
            json!({"file_path": file, "old_string": "unchanged", "new_string": "edited"}),
        ),
        ("Glob", json!({"path": parent, "pattern": "*.txt"})),
        ("Grep", json!({"path": file, "pattern": "unchanged"})),
        ("Grep", json!({"path": "../", "pattern": "unchanged"})),
        (
            "folder_operations",
            json!({"folder_path": folder, "operation": "create"}),
        ),
    ] {
        assert_outside_workspace(&call(&server, name, args).await, &root);
    }
    assert_eq!(std::fs::read_to_string(file).unwrap(), "unchanged");
    assert!(!folder.exists());

    let image = call(&server, "Read", json!({"file_path": "inside.png"})).await;
    assert_ne!(image.is_error, Some(true), "{image:?}");
    assert!(image
        .content
        .iter()
        .any(|block| matches!(block, ContentBlock::Image(_))));
}

#[cfg(unix)]
#[tokio::test]
async fn confined_write_rejects_symlink_escapes_before_creating_parent() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path().canonicalize().unwrap();
    let root = parent.join("workspace");
    let outside = parent.join("outside");
    std::fs::create_dir(&root).unwrap();
    std::fs::create_dir(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();
    let server = WorkspaceMcpServer::standalone_with_policy(root.to_str().unwrap(), true);

    let search = call(&server, "Grep", json!({"path":"link","pattern":"secret"})).await;
    assert_outside_workspace(&search, &root);
    let result = call(
        &server,
        "Write",
        json!({"file_path": "link/missing/nested/hello.txt", "content": "hello\n"}),
    )
    .await;
    assert_outside_workspace(&result, &root);
    assert!(!outside.join("missing").exists());
}

#[tokio::test]
async fn unknown_tool_is_invalid_params() {
    let dir = tempfile::tempdir().expect("临时目录夹具必须可创建");
    let server = server_in(&dir);

    let error = peri_mcp_common::invoke_tool_call(
        server.tools(),
        &server.cwd,
        &request("NoSuchTool", json!({})),
    )
    .await
    .expect_err("未知工具名必须按协议错误收口");

    assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
    assert!(
        error.message.contains("unknown tool: NoSuchTool"),
        "错误文本必须含未知工具名；实际：{}",
        error.message
    );
}

/// [回归测试] PDF pages 曾返回成功占位，MCP 必须投影为工具执行失败。
#[tokio::test]
async fn read_pdf_pages_is_reported_as_tool_error() {
    let dir = tempfile::tempdir().unwrap();
    let server = server_in(&dir);
    let result = complete(
        peri_mcp_common::invoke_tool_call(
            server.tools(),
            &server.cwd,
            &request("Read", json!({"file_path": "missing.pdf", "pages": "1-5"})),
        )
        .await
        .expect("工具执行失败仍应返回协议结果"),
    );
    assert_eq!(result.is_error, Some(true));
    let text = first_text(&result).expect("工具错误必须提供文本");
    assert!(text.contains("tool `Read` failed to execute"));
    assert!(text.contains("pages") && text.contains("not supported"));
}

#[tokio::test]
async fn tool_failures_preserve_diagnostic_error_result() {
    let dir = tempfile::tempdir().expect("临时目录夹具必须可创建");
    let server = server_in(&dir);

    let missing = complete(
        peri_mcp_common::invoke_tool_call(server.tools(), &server.cwd, &request("Read", json!({})))
            .await
            .expect("工具级失败仍走协议成功（is_error 承载语义）"),
    );
    assert_eq!(missing.is_error, Some(true));
    let missing_text = first_text(&missing).expect("错误结果必须有文本块");
    assert!(
        missing_text.contains("tool `Read` failed to execute"),
        "固定规则文本必须含工具名：{missing_text}"
    );
    assert!(
        missing_text.contains("file_path") && missing_text.contains("required"),
        "缺参恢复原因必须点明参数与 required：{missing_text}"
    );

    const LEAK_PATH: &str = "/tmp/secret-marker/private.txt";
    let leaky = complete(
        peri_mcp_common::invoke_tool_call(
            server.tools(),
            &server.cwd,
            &request("Read", json!({ "file_path": LEAK_PATH })),
        )
        .await
        .expect("工具级失败仍走协议成功"),
    );
    assert_eq!(leaky.is_error, Some(true));
    let leaky_text = first_text(&leaky).expect("错误结果必须有文本块");
    assert_ne!(leaky_text, missing_text, "不同失败必须给出不同的安全原因");
    assert!(
        leaky_text.contains("File not found"),
        "不存在路径必须给固定原因：{leaky_text}"
    );
    assert!(
        leaky_text.contains(LEAK_PATH),
        "模型面文本必须保留实际路径：{leaky_text}"
    );

    let bash = complete(
        peri_mcp_common::invoke_tool_call(server.tools(), &server.cwd, &request("Bash", json!({})))
            .await
            .expect("工具级失败仍走协议成功"),
    );
    assert_eq!(bash.is_error, Some(true));
    let bash_text = first_text(&bash).expect("错误结果必须有文本块");
    assert!(
        bash_text.contains("tool `Bash` failed to execute"),
        "固定规则文本必须含工具名：{bash_text}"
    );
}

/// Read 的图片必须经 MCP content 原样到达宿主；文本仍保留路径与 mime 供
/// 不支持图片块的客户端降级显示。
#[tokio::test]
async fn read_png_returns_mcp_image_content() {
    use base64::Engine as _;

    let dir = tempfile::tempdir().expect("临时目录夹具必须可创建");
    let path = dir.path().join("pixel.png");
    image::RgbImage::new(1, 1).save(&path).unwrap();
    let server = server_in(&dir);

    let result = complete(
        peri_mcp_common::invoke_tool_call(
            server.tools(),
            &server.cwd,
            &request("Read", json!({"file_path": "pixel.png"})),
        )
        .await
        .expect("图片读取必须返回协议结果"),
    );

    let image = result
        .content
        .iter()
        .find_map(|block| match block {
            ContentBlock::Image(image) => Some(image),
            _ => None,
        })
        .expect("Read 必须返回 MCP image content");
    assert_eq!(image.mime_type, "image/png");
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(&image.data)
        .expect("图片块必须是标准 base64");
    assert_eq!(
        decoded,
        std::fs::read(&path).unwrap(),
        "图片字节不得被重新编码或截断"
    );
    let text = first_text(&result).expect("图片结果仍需文本块");
    assert!(text.contains("image/png"), "文本必须标注 mime：{text}");
}
