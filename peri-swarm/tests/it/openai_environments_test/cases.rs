use super::*;

#[tokio::test]
async fn create_environment_returns_the_official_shape_and_persists_the_identity() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (bun_url, stub) = start_bun_stub(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&bun_url));

    let (status, value) = harness
        .create_environment(json!({ "environment": { "type": "openai_hosted" } }))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{value}");
    let environment = &value;
    let env_id = environment["id"].as_str().expect("environment id");
    assert_eq!(environment["object"], json!("agent.environment"));
    assert_eq!(environment["type"], json!("openai_hosted"));
    assert_eq!(environment["status"], json!("pending"));
    assert_eq!(environment["files"], json!([]));
    assert_eq!(environment["plugins"], json!([]));
    assert_eq!(environment["skills"], json!([]));
    assert!(environment.get("error").is_none(), "{environment}");
    assert_no_private_fields(&value);

    let suffix = env_id.strip_prefix("env_").expect("env_ prefix");
    Uuid::parse_str(suffix).expect("environment id is a UUID");

    let reserves = stub.reserves.lock().clone();
    assert_eq!(reserves.len(), 1, "{reserves:?}");
    assert_eq!(reserves[0].body["logicalEnvId"], json!(env_id));
    assert_eq!(reserves[0].body["lazy"], json!(true));
    assert_eq!(
        reserves[0].authorization,
        Some(format!("Bearer {OUTER_TOKEN}"))
    );

    let binding = harness
        .store
        .swarm_get_binding(env_id)
        .await
        .expect("get binding")
        .expect("binding row");
    assert_eq!(binding.logical_id, "");
    assert_eq!(binding.sandbox_id, BunStub::sandbox_id_for(env_id));
    assert_eq!(
        binding.workspace_path,
        root.path()
            .join(&binding.sandbox_id)
            .join("workspace")
            .to_string_lossy()
            .into_owned()
    );
    assert_eq!(
        binding.sandbox_root,
        PathBuf::from(&binding.workspace_path)
            .parent()
            .expect("parent")
            .to_string_lossy()
            .into_owned()
    );
    assert!(!binding.last_used_at.is_empty());
}

#[tokio::test]
async fn a_committed_binding_survives_a_lost_write_acknowledgement() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (bun_url, stub) = start_bun_stub(root.path().to_path_buf()).await;
    let store = Arc::new(BindingFaultStore {
        inner: MemorySwarmStore::new(),
        store_then_fail: true,
    });
    let harness = Harness::with_store(Some(&bun_url), store.clone());

    let (status, value) = harness
        .create_environment(json!({ "environment": { "type": "openai_hosted" } }))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{value}");
    let env_id = value["id"].as_str().expect("environment id");
    assert!(
        store
            .inner
            .swarm_get_binding(env_id)
            .await
            .expect("get binding")
            .is_some(),
        "the row committed before the error"
    );
    assert!(
        stub.deletes.lock().is_empty(),
        "a committed binding must keep its reservation"
    );
}

#[tokio::test]
async fn a_binding_that_never_committed_releases_the_reservation() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (bun_url, stub) = start_bun_stub(root.path().to_path_buf()).await;
    let store = Arc::new(BindingFaultStore {
        inner: MemorySwarmStore::new(),
        store_then_fail: false,
    });
    let harness = Harness::with_store(Some(&bun_url), store.clone());

    let (status, value) = harness
        .create_environment(json!({ "environment": { "type": "openai_hosted" } }))
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{value}");
    assert_eq!(value["error"]["code"], json!("upstream_unavailable"));

    let deletes = stub.deletes.lock().clone();
    assert_eq!(deletes.len(), 1, "{deletes:?}");
    assert!(
        deletes[0].starts_with("/v1/sandboxes/env_"),
        "{}",
        deletes[0]
    );
    assert!(deletes[0].ends_with("?deleteData=true"), "{}", deletes[0]);
    assert!(
        store
            .inner
            .swarm_list_bindings(None, ItemOrder::Asc, 10)
            .await
            .expect("list bindings")
            .is_empty(),
        "nothing was stored"
    );
}

#[tokio::test]
async fn empty_official_collections_are_no_ops() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (bun_url, stub) = start_bun_stub(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&bun_url));

    let (status, value) = harness
        .create_environment(json!({
            "environment": {
                "type": "openai_hosted",
                "files": [],
                "setup_commands": [],
                "packages": [],
                "network": {},
                "env": {},
                "skills": [],
                "plugins": [],
                "vault_ids": [],
                "capability_directories": [],
                "desktop": {},
                "environment_template_id": null,
                "container_size": null
            }
        }))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{value}");
    assert_eq!(stub.reserves.lock().len(), 1);
}

#[tokio::test]
async fn populated_official_fields_are_refused_with_the_field_path() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (bun_url, stub) = start_bun_stub(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&bun_url));

    let fields = [
        ("files", json!(["a.txt"])),
        ("setup_commands", json!(["npm install"])),
        ("packages", json!(["ripgrep"])),
        ("network", json!({ "allow": ["example.com"] })),
        ("env", json!({ "KEY": "value" })),
        ("skills", json!([{ "name": "skill" }])),
        ("plugins", json!([{ "name": "plugin" }])),
        ("vault_ids", json!(["vault_1"])),
        ("capability_directories", json!(["/caps"])),
        ("desktop", json!({ "width": 1280 })),
        ("container_size", json!("large")),
    ];
    for (field, value) in fields {
        let (status, body) = harness
            .create_environment(json!({
                "environment": { "type": "openai_hosted", field: value }
            }))
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{field}: {body}");
        assert_eq!(
            body["error"]["code"],
            json!("unsupported_environment_field")
        );
        assert_eq!(
            body["error"]["details"]["param"],
            json!(format!("environment.{field}"))
        );
    }
    assert_eq!(stub.reserves.lock().len(), 0, "no reservation leaked");

    let (status, body) = harness
        .create_environment(json!({
            "environment": { "type": "openai_hosted", "unknown": true }
        }))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], json!("unknown_field"));
    assert_eq!(body["error"]["details"]["field"], json!("environment"));

    let (status, body) = harness
        .create_environment(json!({
            "environment": { "type": "openai_hosted" },
            "extra": true
        }))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], json!("unknown_field"));
}

#[tokio::test]
async fn a_self_hosted_environment_is_refused() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (bun_url, stub) = start_bun_stub(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&bun_url));

    let (status, value) = harness
        .create_environment(json!({ "environment": { "type": "self_hosted" } }))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{value}");
    assert_eq!(value["error"]["code"], json!("unsupported_environment"));
    assert_eq!(value["error"]["details"]["received"], json!("self_hosted"));
    assert_eq!(stub.reserves.lock().len(), 0);
}

#[tokio::test]
async fn an_unknown_environment_is_404() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (bun_url, _stub) = start_bun_stub(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&bun_url));

    let (status, value) = harness
        .request(Method::GET, "/v1/agents/environments/env_missing", None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
    assert_eq!(value["error"]["code"], json!("unknown_environment"));
    assert_eq!(value["error"]["details"]["received"], json!("env_missing"));
}

#[tokio::test]
async fn retrieve_projects_the_bridge_state() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (bun_url, stub) = start_bun_stub(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&bun_url));

    let reserved = harness.create_default_environment().await;
    let ready = harness.create_default_environment().await;
    let stopped = harness.create_default_environment().await;
    let failed = harness.create_default_environment().await;
    stub.set_state(&ready, "ready", None);
    stub.set_state(&stopped, "stopped", None);
    stub.set_state(
        &failed,
        "failed",
        Some(json!({
            "code": "start_failed",
            "message": "EACCES: permission denied, mkdir '/var/lib/peri-sandbox/s/sbx_secret/workspace'"
        })),
    );

    let (status, value) = harness
        .request(
            Method::GET,
            &format!("/v1/agents/environments/{reserved}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["status"], json!("pending"));
    assert!(value.get("error").is_none(), "{value}");

    let (status, value) = harness
        .request(
            Method::GET,
            &format!("/v1/agents/environments/{ready}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["status"], json!("ready"));
    assert_no_private_fields(&value);

    let (status, value) = harness
        .request(
            Method::GET,
            &format!("/v1/agents/environments/{stopped}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["status"], json!("suspended"));

    let (status, value) = harness
        .request(
            Method::GET,
            &format!("/v1/agents/environments/{failed}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["status"], json!("failed"));
    assert_eq!(value["error"]["code"], json!("start_failed"));
    // The bridge message carries a workspace path; the public projection keeps
    // the code and replaces the text with a fixed reason.
    assert_eq!(
        value["error"]["message"],
        json!("sandbox provider reported a failure")
    );
    assert!(
        !value.to_string().contains("/var/lib/peri-sandbox"),
        "{value}"
    );

    let observes = stub.observes.lock().clone();
    assert!(observes.len() >= 4);
    assert!(observes
        .iter()
        .all(|call| call.authorization == Some(format!("Bearer {OUTER_TOKEN}"))));
    for call in &observes {
        let (prefix, observed_id) = call.path.rsplit_once('/').expect("observation path");
        assert_eq!(prefix, "/v1/sandboxes");
        assert!(
            [
                reserved.as_str(),
                ready.as_str(),
                stopped.as_str(),
                failed.as_str()
            ]
            .contains(&observed_id),
            "unexpected observation {observed_id}"
        );
    }
}

#[tokio::test]
async fn list_paginates_in_the_requested_order() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (bun_url, _stub) = start_bun_stub(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&bun_url));

    let mut created = Vec::new();
    for _ in 0..3 {
        created.push(harness.create_default_environment().await);
    }
    created.sort();

    let (status, value) = harness
        .request(
            Method::GET,
            "/v1/agents/environments?limit=2&order=asc",
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["object"], json!("list"));
    let ids: Vec<&str> = value["data"]
        .as_array()
        .expect("data")
        .iter()
        .map(|item| item["id"].as_str().expect("id"))
        .collect();
    assert_eq!(ids, created[..2]);
    assert_eq!(value["first_id"], json!(created[0]));
    assert_eq!(value["last_id"], json!(created[1]));
    assert_eq!(value["has_more"], json!(true));
    assert_no_private_fields(&value);

    let (status, value) = harness
        .request(
            Method::GET,
            &format!(
                "/v1/agents/environments?limit=2&order=asc&after={}",
                created[1]
            ),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    let ids: Vec<&str> = value["data"]
        .as_array()
        .expect("data")
        .iter()
        .map(|item| item["id"].as_str().expect("id"))
        .collect();
    assert_eq!(ids, created[2..]);
    assert_eq!(value["has_more"], json!(false));

    let mut descending = created.clone();
    descending.reverse();
    let (status, value) = harness
        .request(
            Method::GET,
            "/v1/agents/environments?limit=2&order=desc",
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    let ids: Vec<&str> = value["data"]
        .as_array()
        .expect("data")
        .iter()
        .map(|item| item["id"].as_str().expect("id"))
        .collect();
    assert_eq!(ids, descending[..2]);
}

#[tokio::test]
async fn list_accepts_the_official_hosting_filter_and_rejects_a_bad_window() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (bun_url, _stub) = start_bun_stub(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&bun_url));

    let (status, value) = harness
        .request(
            Method::GET,
            "/v1/agents/environments?type=openai_hosted",
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["object"], json!("list"));

    let (status, value) = harness
        .request(
            Method::GET,
            "/v1/agents/environments?type=self_hosted",
            None,
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{value}");
    assert_eq!(value["error"]["code"], json!("unsupported_environment"));

    for query in ["limit=0", "limit=101", "order=sideways", "cursor=abc"] {
        let (status, value) = harness
            .request(
                Method::GET,
                &format!("/v1/agents/environments?{query}"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}: {value}");
        assert_eq!(value["error"]["code"], json!("invalid_query"), "{query}");
    }
}

#[tokio::test]
async fn a_prewarmed_environment_attaches_to_a_session() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (bun_url, stub) = start_bun_stub(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&bun_url));

    let env_id = harness.create_default_environment().await;
    let (status, value) = harness
        .create_session(
            "agent-attach",
            json!({
                "environment": {
                    "type": "openai_hosted",
                    "environment_id": env_id
                }
            }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{value}");
    assert_eq!(value["environment"]["id"], json!(env_id));

    let binding = harness
        .store
        .swarm_get_binding(&env_id)
        .await
        .expect("get binding")
        .expect("binding row");
    assert_eq!(binding.logical_id, "agent-attach");
    assert_eq!(stub.reserves.lock().len(), 2, "create + attach reserve");
}

#[tokio::test]
async fn a_lost_bridge_environment_is_failed_with_sandbox_not_found() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (bun_url, stub) = start_bun_stub(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&bun_url));

    let env_id = harness.create_default_environment().await;
    stub.lose(&env_id);

    let (status, value) = harness
        .request(
            Method::GET,
            &format!("/v1/agents/environments/{env_id}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["status"], json!("failed"));
    assert_eq!(value["error"]["code"], json!("sandbox_not_found"));

    let (status, value) = harness
        .request(Method::GET, "/v1/agents/environments?limit=10", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["data"][0]["status"], json!("failed"));
    assert_eq!(
        value["data"][0]["error"]["code"],
        json!("sandbox_not_found")
    );
}

#[tokio::test]
async fn an_unreachable_bridge_is_503_for_retrieve_list_and_delete() {
    let harness = Harness::new(Some("http://127.0.0.1:9"));
    let env_id = format!("env_{}", Uuid::now_v7());
    let binding = peri_swarm::store::SwarmBindingRow {
        logical_env_id: env_id.clone(),
        logical_id: String::new(),
        sandbox_id: "sbx_0123456789abcdef0123456789abcdef".to_owned(),
        workspace_path: "/tmp/sandboxes/sbx_test/workspace".to_owned(),
        sandbox_root: "/tmp/sandboxes/sbx_test".to_owned(),
        settings_profile: None,
        token_file: None,
        last_run_id: None,
        last_used_at: "2026-11-28T00:00:00Z".to_owned(),
    };
    harness
        .store
        .swarm_put_binding(binding)
        .await
        .expect("seed binding");

    let (status, value) = harness
        .request(
            Method::GET,
            &format!("/v1/agents/environments/{env_id}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{value}");
    assert_eq!(value["error"]["code"], json!("sandbox_bridge_unavailable"));

    let (status, value) = harness
        .request(Method::GET, "/v1/agents/environments?limit=10", None)
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{value}");
    assert_eq!(value["error"]["code"], json!("sandbox_bridge_unavailable"));

    let (status, value) = harness
        .request(
            Method::DELETE,
            &format!("/v1/agents/environments/{env_id}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{value}");
    assert_eq!(value["error"]["code"], "sandbox_bridge_unavailable");
    assert!(harness
        .store
        .swarm_get_binding(&env_id)
        .await
        .unwrap()
        .is_some());
}

#[tokio::test]
async fn a_reserved_environment_that_has_run_projects_as_suspended() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (bun_url, stub) = start_bun_stub(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&bun_url));

    let never_started = harness.create_default_environment().await;
    let reclaimed = harness.create_default_environment().await;
    // 桥的空闲回收只重置 reservation 的 state，`lastRunId` 保留。
    stub.set_state(&reclaimed, "reserved", None);
    stub.set_run_id(&reclaimed, Some("run_018f"));

    let (status, value) = harness
        .request(
            Method::GET,
            &format!("/v1/agents/environments/{never_started}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["status"], json!("pending"));

    let (status, value) = harness
        .request(
            Method::GET,
            &format!("/v1/agents/environments/{reclaimed}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(
        value["status"],
        json!("suspended"),
        "reserved + runId 是「启动过且已回收」，不是「未启动」: {value}"
    );
    assert!(
        value.get("error").is_none(),
        "回收不是失败，不能伪造 error: {value}"
    );
    assert_no_private_fields(&value);
}

#[tokio::test]
async fn inline_files_are_written_through_the_bridge_and_listed_back() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (bun_url, stub) = start_bun_stub(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&bun_url));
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
    assert_eq!(writes[0].logical_env_id, env_id);
    assert_eq!(writes[0].body["path"], json!("/workspace/a.txt"));
    assert_eq!(
        writes[0].body["data"],
        json!("aGVsbG8="),
        "线协议保持调用方的标准 base64 原文"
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
    assert_eq!(lists[0].logical_env_id, env_id);
    let first = &lists[0].query;
    assert!(first.contains(&("path".to_owned(), "/workspace".to_owned())));
    assert!(first.contains(&("limit".to_owned(), "2".to_owned())));
    assert!(first.contains(&("order".to_owned(), "desc".to_owned())));
    assert!(!first.iter().any(|(key, _)| key == "page"), "{first:?}");
    let second = &lists[1].query;
    assert!(
        second.contains(&("page".to_owned(), next.clone())),
        "page 原样透传给桥: {second:?}"
    );
    let third = &lists[2].query;
    assert!(third.contains(&("path".to_owned(), "/workspace/notes".to_owned())));
    assert!(third.contains(&("order".to_owned(), "asc".to_owned())));
    assert!(lists
        .iter()
        .all(|call| call.authorization == Some(format!("Bearer {OUTER_TOKEN}"))));
}

#[tokio::test]
async fn a_file_id_upload_is_a_422_that_names_the_contract_gap() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (bun_url, stub) = start_bun_stub(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&bun_url));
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
async fn invalid_file_paths_are_refused_before_the_bridge() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (bun_url, stub) = start_bun_stub(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&bun_url));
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
async fn an_unknown_environment_is_404_before_the_bridge_on_the_file_surface() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (bun_url, stub) = start_bun_stub(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&bun_url));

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
async fn a_lost_bridge_environment_is_404_on_the_file_surface() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (bun_url, stub) = start_bun_stub(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&bun_url));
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
async fn an_unreachable_bridge_is_503_on_the_file_surface() {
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
    let (bun_url, stub) = start_bun_stub(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&bun_url));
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
