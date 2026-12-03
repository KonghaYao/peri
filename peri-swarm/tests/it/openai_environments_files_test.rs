use super::*;

#[tokio::test]
async fn inline_files_are_written_through_the_service_and_listed_back() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (sandbox_url, stub) = SandboxStub::start(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&sandbox_url));
    let env_id = harness.create_default_environment().await;

    let (status, value) = harness
        .create_file(
            &env_id,
            json!({
                "type": "inline",
                "path": "/workspace/a.txt",
                "data": "aGVsbG8=",
            }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(
        value,
        json!({
            "environment_id": env_id,
            "object": "agent.environment.file",
            "path": "/workspace/a.txt",
            "size_bytes": 5,
        })
    );
    assert_no_private_fields(&value);

    let (status, value) = harness
        .create_file(
            &env_id,
            json!({
                "type": "inline",
                "path": "/workspace/b.txt",
                "data": "d29ybGQ=",
            }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    let (status, value) = harness
        .create_file(
            &env_id,
            json!({
                "type": "inline",
                "path": "/workspace/notes/c.txt",
                "data": "",
            }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["size_bytes"], json!(0), "空文件也是合法写入");

    let writes = stub.file_writes.lock().clone();
    assert_eq!(writes.len(), 3);
    assert_eq!(writes[0].sandbox_id, SandboxStub::sandbox_id_for(&env_id));
    assert_eq!(writes[0].path, "a.txt");
    assert_eq!(
        writes[0].body, b"hello",
        "线协议传输原始字节，不是 base64 包装"
    );
    assert_eq!(
        writes[0].authorization,
        Some(format!("Bearer {OUTER_TOKEN}")),
        "文件面沿用外层 Bearer"
    );

    // 默认 desc + limit 20；这里显式 limit=2 验证排序与 has_more。
    let (status, page) = harness.list_files(&env_id, "?limit=2").await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let paths: Vec<&str> = page["data"]
        .as_array()
        .expect("data")
        .iter()
        .map(|entry| entry["path"].as_str().expect("path"))
        .collect();
    assert_eq!(
        paths,
        ["/workspace/notes/c.txt", "/workspace/b.txt"],
        "默认 order=desc: {page}"
    );
    assert_eq!(page["has_more"], json!(true));
    let next = page["next"].as_str().expect("next cursor").to_owned();

    let (status, page) = harness
        .list_files(&env_id, &format!("?limit=2&page={next}"))
        .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let paths: Vec<&str> = page["data"]
        .as_array()
        .expect("data")
        .iter()
        .map(|entry| entry["path"].as_str().expect("path"))
        .collect();
    assert_eq!(paths, ["/workspace/a.txt"], "第二页不重不漏: {page}");
    assert_eq!(page["has_more"], json!(false));
    assert_eq!(page["next"], Value::Null);

    let (status, page) = harness
        .list_files(&env_id, "?limit=10&order=asc&path=/workspace/notes")
        .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(
        page["data"],
        json!([{
            "environment_id": env_id,
            "object": "agent.environment.file",
            "path": "/workspace/notes/c.txt",
            "size_bytes": 0,
        }]),
        "path 过滤只返回该目录下的条目"
    );

    let lists = stub.file_lists.lock().clone();
    assert_eq!(lists.len(), 3);
    assert_eq!(lists[0].sandbox_id, SandboxStub::sandbox_id_for(&env_id));
    let first = &lists[0].query;
    assert!(first.contains(&("prefix".to_owned(), String::new())));
    assert!(first.contains(&("limit".to_owned(), "2".to_owned())));
    assert!(first.contains(&("order".to_owned(), "desc".to_owned())));
    assert!(
        !first.iter().any(|(key, _)| key == "cursor"),
        "首页不带游标: {first:?}"
    );
    let second = &lists[1].query;
    assert!(
        second.contains(&("cursor".to_owned(), next.clone())),
        "游标原样透传给服务: {second:?}"
    );
    let third = &lists[2].query;
    assert!(third.contains(&("prefix".to_owned(), "notes".to_owned())));
    assert!(third.contains(&("order".to_owned(), "asc".to_owned())));
    assert!(lists
        .iter()
        .all(|call| call.authorization == Some(format!("Bearer {OUTER_TOKEN}"))));
}

#[tokio::test]
async fn a_file_id_upload_is_a_422_that_names_the_contract_gap() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (sandbox_url, stub) = SandboxStub::start(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&sandbox_url));
    let env_id = harness.create_default_environment().await;

    let (status, value) = harness
        .create_file(
            &env_id,
            json!({
                "type": "file_id",
                "file_id": "file_123",
                "path": "/workspace/a.txt",
            }),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{value}");
    assert_eq!(value["error"]["code"], json!("unsupported_contract"));
    assert_eq!(value["error"]["details"]["field"], json!("type"));
    assert_eq!(
        value["error"]["details"]["resource"],
        json!("environments.files")
    );
    assert_eq!(
        value["error"]["details"]["reason"],
        json!("files_api_unavailable")
    );
    assert!(stub.file_writes.lock().is_empty());
}

#[tokio::test]
async fn invalid_file_paths_are_refused_before_the_service() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (sandbox_url, stub) = SandboxStub::start(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&sandbox_url));
    let env_id = harness.create_default_environment().await;

    for path in [
        "/workspace",
        "/workspace/../etc/passwd",
        "/workspace/a//b",
        "/workspace/a/./b",
        "/workspace/a\\b",
        "/workspace/.codex/x",
        "/workspace/.managed-agents/x",
        "/workspace/.managed-agents-1/x",
        "/workspace/outputs",
        "/etc/passwd",
    ] {
        let (status, value) = harness
            .create_file(
                &env_id,
                json!({ "type": "inline", "path": path, "data": "" }),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {value}");
        assert_eq!(value["error"]["code"], json!("invalid_request"), "{path}");
        assert_eq!(value["error"]["details"]["field"], json!("path"), "{path}");
    }
    assert!(stub.file_writes.lock().is_empty(), "非法路径不得到达桥");
    assert!(
        stub.files.lock().values().all(|entries| entries.is_empty()),
        "非法路径不会留下文件"
    );
}

#[tokio::test]
async fn an_unknown_environment_is_404_before_the_service_on_the_file_surface() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (sandbox_url, stub) = SandboxStub::start(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&sandbox_url));

    let (status, value) = harness
        .create_file(
            "env_missing",
            json!({ "type": "inline", "path": "/workspace/a.txt", "data": "" }),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
    assert_eq!(value["error"]["code"], json!("unknown_environment"));
    assert_eq!(value["error"]["details"]["received"], json!("env_missing"));

    let (status, value) = harness.list_files("env_missing", "").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
    assert_eq!(value["error"]["code"], json!("unknown_environment"));
    assert!(stub.file_writes.lock().is_empty());
    assert!(stub.file_lists.lock().is_empty());
}

#[tokio::test]
async fn a_lost_sandbox_environment_is_404_on_the_file_surface() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (sandbox_url, stub) = SandboxStub::start(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&sandbox_url));
    let env_id = harness.create_default_environment().await;
    stub.lose(&env_id);

    for (status, value) in [
        harness
            .create_file(
                &env_id,
                json!({ "type": "inline", "path": "/workspace/a.txt", "data": "" }),
            )
            .await,
        harness.list_files(&env_id, "").await,
    ] {
        assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
        assert_eq!(value["error"]["code"], json!("unknown_environment"));
        assert_eq!(value["error"]["details"]["field"], json!("environment_id"));
        assert_eq!(
            value["error"]["details"]["reason"],
            json!("sandbox_not_found")
        );
        assert_eq!(value["error"]["details"]["received"], json!(env_id));
    }
}

#[tokio::test]
async fn an_unreachable_sandbox_service_is_503_on_the_file_surface() {
    let harness = Harness::new(Some("http://127.0.0.1:9"));
    let env_id = format!("env_{}", Uuid::now_v7());
    harness
        .store
        .swarm_put_binding(peri_swarm::store::SwarmBindingRow {
            logical_env_id: env_id.clone(),
            logical_id: String::new(),
            sandbox_id: "sbx_0123456789abcdef0123456789abcdef".to_owned(),
            workspace_path: "/tmp/sandboxes/sbx_test/workspace".to_owned(),
            sandbox_root: "/tmp/sandboxes/sbx_test".to_owned(),
            settings_profile: None,
            token_file: None,
            last_run_id: None,
            last_used_at: "2026-11-28T00:00:00Z".to_owned(),
        })
        .await
        .expect("seed binding");

    for (status, value) in [
        harness
            .create_file(
                &env_id,
                json!({ "type": "inline", "path": "/workspace/a.txt", "data": "" }),
            )
            .await,
        harness.list_files(&env_id, "").await,
    ] {
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{value}");
        assert_eq!(value["error"]["code"], json!("sandbox_bridge_unavailable"));
        // 传输层分类取决于主机代理（拒连 vs 代理 5xx），只锁定「不可用」事实。
        assert!(
            matches!(
                value["error"]["details"]["reason"].as_str(),
                Some("unreachable" | "rejected" | "invalid_response")
            ),
            "{value}"
        );
    }
}

#[tokio::test]
async fn inline_data_above_four_mebibytes_is_413() {
    use base64::Engine as _;
    let root = tempfile::tempdir().expect("sandbox root");
    let (sandbox_url, stub) = SandboxStub::start(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&sandbox_url));
    let env_id = harness.create_default_environment().await;
    let oversized = base64::engine::general_purpose::STANDARD.encode(vec![
        0u8;
        peri_swarm::domain::MAX_ENVIRONMENT_FILE_BYTES
            + 1
    ]);

    let (status, value) = harness
        .create_file(
            &env_id,
            json!({ "type": "inline", "path": "/workspace/big.bin", "data": oversized }),
        )
        .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{value}");
    assert_eq!(value["error"]["code"], json!("request_too_large"));
    assert_eq!(value["error"]["details"]["field"], json!("data"));
    assert!(stub.file_writes.lock().is_empty());
}
