//! 调度方验收入口：只用隔离测试库和临时目录，默认不执行。

#[cfg(unix)]
mod isolated {
    use super::super::*;
    use futures::FutureExt as _;
    use peri_swarm::objects::{OpenDalTemplateObjectStore, TemplateObjectConfig};
    use peri_swarm::store::SwarmStateStore;
    use std::panic::{resume_unwind, AssertUnwindSafe};
    use std::path::Path as FsPath;
    use std::process::{ExitStatus, Stdio};
    use std::time::{Duration, Instant};
    use tokio::io::{AsyncBufReadExt, BufReader};
    use tokio::process::{Child, Command};

    use crate::state_store_support::{
        assert_distinct_locators, assert_swarm_schema, close, connect, deployment, environment,
        open, peri_schema, required_env_strict, state_store_config,
    };

    struct IsolatedBridge(Child);

    impl IsolatedBridge {
        fn start(path: &FsPath, provider: &FsPath) -> Self {
            let repo = FsPath::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
            let pkg = repo.join("npm-packages/peri-sandbox");
            let home = path.parent().unwrap();
            let mut command = Command::new("bun");
            command
                .current_dir(pkg)
                .args([
                    "--no-env-file",
                    "tests/integration/template-seed-bridge.bun.ts",
                ])
                .env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap_or_default())
                .env("HOME", home)
                .env("PERI_PATH", provider)
                .env("PERI_SWARM_BUN_TOKEN", REQUEST_FIXTURE_AUTH)
                .env("PERI_TEST_TEMPLATE_REAL_SANDBOX", "1")
                .env("PERI_TEST_SEED_ROOT", path)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true);
            // systemd 的用户环境由调度方选择；不继承其它环境变量或凭据。
            for name in [
                "PERI_SANDBOX_PROVIDER",
                "XDG_RUNTIME_DIR",
                "DBUS_SESSION_BUS_ADDRESS",
            ] {
                if let Some(value) = std::env::var_os(name) {
                    command.env(name, value);
                }
            }
            Self(command.spawn().expect("launch isolated Bun bridge"))
        }

        async fn client(&mut self) -> BunSandboxClient {
            let mut lines = BufReader::new(self.0.stdout.take().unwrap()).lines();
            let line = tokio::time::timeout(Duration::from_secs(10), lines.next_line())
                .await
                .expect("isolated bridge startup timeout")
                .unwrap()
                .expect("isolated bridge did not listen");
            let port: u16 = line.parse().expect("isolated bridge did not report a port");
            tokio::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });
            BunSandboxClient::new(SandboxClientConfig {
                base_url: Url::parse(&format!("http://127.0.0.1:{port}")).unwrap(),
                token: Some(REQUEST_FIXTURE_AUTH.into()),
            })
        }

        async fn stop(&mut self) -> Result<ExitStatus, &'static str> {
            // 关闭本测试独占的控制管道，由 Bun 停止自己管理的实例后退出。
            drop(self.0.stdin.take());
            tokio::time::timeout(Duration::from_secs(30), self.0.wait())
                .await
                .map_err(|_| "isolated stop timeout")?
                .map_err(|_| "could not wait for isolated Bun")
        }

        async fn run<T, F, Fut>(temp: &mut TempDir, path: &FsPath, provider: &FsPath, test: F) -> T
        where
            F: FnOnce(BunSandboxClient) -> Fut,
            Fut: std::future::Future<Output = T>,
        {
            let mut bridge = Self::start(path, provider);
            let outcome = AssertUnwindSafe(async {
                let client = bridge.client().await;
                test(client).await
            })
            .catch_unwind()
            .await;
            let stopped = bridge.stop().await;
            if !stopped.as_ref().is_ok_and(ExitStatus::success) {
                // 停止未得到确认时，不在可能仍运行的实例下删除工作区。
                temp.disable_cleanup(true);
            }
            match outcome {
                Ok(value) => {
                    assert!(
                        stopped.expect("stop isolated Bun").success(),
                        "isolated Bun did not stop cleanly"
                    );
                    value
                }
                Err(panic) => {
                    if !stopped.is_ok_and(|status| status.success()) {
                        eprintln!("isolated Bun cleanup did not complete cleanly after test panic");
                    }
                    resume_unwind(panic)
                }
            }
        }
    }

    fn workspace_config(path: &FsPath) -> Arc<SwarmConfig> {
        Arc::new(
            SwarmConfig::from_env_map(|name| match name {
                API_KEY_ENV => Some(REQUEST_FIXTURE_AUTH.into()),
                WORKSPACE_ROOT_ENV => Some(path.to_string_lossy().into_owned()),
                _ => None,
            })
            .unwrap(),
        )
    }

    fn local_objects(path: &FsPath) -> Arc<OpenDalTemplateObjectStore> {
        let config = TemplateObjectConfig::from_env_map(path, |_| None).unwrap();
        Arc::new(OpenDalTemplateObjectStore::open(&config).unwrap())
    }

    fn mcp_tool_text(body: &str, sse: bool, request_id: u8) -> Result<String, &'static str> {
        let messages = if sse {
            let mut messages = Vec::new();
            let mut event = Vec::new();
            for line in body.lines().chain(std::iter::once("")) {
                if let Some(data) = line.strip_prefix("data:") {
                    event.push(data.strip_prefix(' ').unwrap_or(data));
                } else if line.is_empty() && !event.is_empty() {
                    messages.push(event.join("\n"));
                    event.clear();
                }
            }
            messages
        } else {
            vec![body.to_owned()]
        };
        let mut result = None;
        for message in messages {
            let value: Value = serde_json::from_str(&message).map_err(|_| "invalid MCP JSON")?;
            if value["jsonrpc"] != "2.0" || value.get("error").is_some() {
                return Err("MCP JSON-RPC error or invalid envelope");
            }
            if value.get("id").is_none() && value["method"].is_string() {
                continue; // SSE 上可能先收到通知。
            }
            if value["id"].as_u64() != Some(u64::from(request_id)) || result.is_some() {
                return Err("unexpected MCP response id");
            }
            let tool = &value["result"];
            if !matches!(tool.get("isError"), None | Some(Value::Bool(false))) {
                return Err("MCP tool error");
            }
            let content = tool["content"]
                .as_array()
                .ok_or("missing MCP tool content")?;
            result = Some(
                content
                    .iter()
                    .filter(|block| block["type"] == "text")
                    .filter_map(|block| block["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
        }
        result.ok_or("missing MCP tool response")
    }

    async fn successful_mcp_text(response: reqwest::Response, request_id: u8) -> String {
        assert!(
            response.status().is_success(),
            "MCP HTTP failure: {}",
            response.status()
        );
        let sse = response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.split(';').next() == Some("text/event-stream"));
        mcp_tool_text(&response.text().await.unwrap(), sse, request_id)
            .expect("expected a successful MCP tool response")
    }

    #[test]
    fn mcp_tool_text_requires_success_even_when_errors_contain_expected_text() {
        let success =
            r#"{"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"text","text":"fixture"}]}}"#;
        assert_eq!(mcp_tool_text(success, false, 1), Ok("fixture".into()));
        let sse = format!(
            "event: message\r\ndata: {{\r\ndata: {}\r\n\r\n",
            &success[1..]
        );
        assert_eq!(mcp_tool_text(&sse, true, 1), Ok("fixture".into()));
        for body in [
            r#"{"jsonrpc":"2.0","id":1,"error":{"message":"fixture"}}"#,
            r#"{"jsonrpc":"2.0","id":1,"result":{"isError":true,"content":[{"type":"text","text":"fixture"}]}}"#,
        ] {
            assert!(mcp_tool_text(body, false, 1).is_err());
            assert!(mcp_tool_text(&format!("data: {body}\n\n"), true, 1).is_err());
        }
        assert!(mcp_tool_text(success, false, 2).is_err());
    }

    async fn create_and_apply(router: &Router, files: Vec<Value>) -> (String, Value) {
        let (status, template) = send(
            router,
            Method::POST,
            TEMPLATE,
            Some(json!({"files": files})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let id = template["id"].as_str().unwrap().to_owned();
        let (status, info) = send(router, Method::POST, ENVIRONMENT, Some(selection(&id))).await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(info["status"], "pending");
        (id, info)
    }

    #[tokio::test]
    #[ignore = "requires a real Bun/SRT provider and PERI_PATH to a local peri binary"]
    async fn template_application_real_sandbox() {
        assert_eq!(
            std::env::var("PERI_TEST_TEMPLATE_REAL_SANDBOX")
                .ok()
                .as_deref(),
            Some("1")
        );
        let peri = PathBuf::from(
            std::env::var_os("PERI_PATH").expect("set PERI_PATH to the isolated provider binary"),
        )
        .canonicalize()
        .unwrap();
        let mut temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let cwd = root.join("gateway");
        std::fs::create_dir(&cwd).unwrap();
        let sandbox_root = root.join("bridge");
        let (state, id, workspace) =
            IsolatedBridge::run(&mut temp, &sandbox_root, &peri, |client| {
                verify_cold_start(&root, &cwd, client)
            })
            .await;
        IsolatedBridge::run(&mut temp, &sandbox_root, &peri, |client| async {
            let restored = Arc::new(AcpSwarmService::new(
                state.clone(),
                ActorServiceConfig {
                    sandbox: Some(client),
                    session_store_path: Some(root.join("threads.db")),
                    settings_json: Some(crate::openai_environments_test::settings_json(
                        "http://127.0.0.1:9/v1",
                    )),
                    ..ActorServiceConfig::default()
                },
            ));
            let restored_router = build_router(
                AppState::new(restored.clone(), workspace_config(&cwd)).with_registry(state.clone()),
            );
            let (status, _) = send(&restored_router, Method::POST, "/v1/agents/sessions", Some(json!({"logicalId":"template-restart","cwd":cwd,"environment":{"type":"openai_hosted","environment_id":id}}))).await;
            assert_eq!(status, StatusCode::CREATED);
            assert_eq!(std::fs::read(workspace.join("a.bin")).unwrap(), [0, 255]);
            restored.shutdown_all().await;
        })
        .await;
    }

    async fn verify_cold_start(
        root: &FsPath,
        cwd: &FsPath,
        client: BunSandboxClient,
    ) -> (Arc<MemorySwarmStore>, String, PathBuf) {
        use std::os::unix::fs::PermissionsExt;

        let state = Arc::new(MemorySwarmStore::new());
        let service = Arc::new(AcpSwarmService::new(
            state.clone(),
            ActorServiceConfig {
                sandbox: Some(client.clone()),
                session_store_path: Some(root.join("threads.db")),
                settings_json: Some(crate::openai_environments_test::settings_json(
                    "http://127.0.0.1:9/v1",
                )),
                ..ActorServiceConfig::default()
            },
        ));
        let router = build_router(
            AppState::new(service.clone(), workspace_config(cwd))
                .with_registry_and_template_objects(state.clone(), Some(local_objects(cwd))),
        );
        const SEEDED_TEXT: &str = "D1 seeded file contents";
        let bytes = vec![255_u8; MAX_FILE_BYTES - SEEDED_TEXT.len() - 2];
        let mut files = vec![
            inline("/workspace/hello.txt", &STANDARD.encode(SEEDED_TEXT)),
            inline("/workspace/a.bin", "AP8="),
            inline("/workspace/max.bin", &STANDARD.encode(&bytes)),
        ];
        files.extend((0..47).map(|index| inline(&format!("/workspace/empty/{index}"), "")));
        let start = Instant::now();
        let (template, info) = create_and_apply(&router, files).await;
        eprintln!(
            "D1 模板创建与冷态安置耗时 {} ms",
            start.elapsed().as_millis()
        );
        let id = info["id"].as_str().unwrap();
        let binding = state.swarm_get_binding(id).await.unwrap().unwrap();
        let workspace = PathBuf::from(&binding.workspace_path);
        assert!(!PathBuf::from(&binding.sandbox_root).join("home").exists());
        assert_eq!(std::fs::read(workspace.join("a.bin")).unwrap(), [0, 255]);
        assert_eq!(
            std::fs::metadata(workspace.join("max.bin"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert!(std::fs::read(workspace.join("max.bin")).unwrap() == bytes);
        assert_eq!(
            send(&router, Method::DELETE, &template_url(&template), None)
                .await
                .0,
            StatusCode::OK
        );

        let url = client
            .config()
            .base_url
            .join(&format!("sandboxes/{id}/mcp"))
            .unwrap();
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(90))
            .build()
            .unwrap();
        let call = |request_id: u8, method: &'static str, params: Value| {
            http.post(url.clone())
                .bearer_auth(REQUEST_FIXTURE_AUTH)
                .header("accept", "application/json, text/event-stream")
                .json(&json!({"jsonrpc":"2.0","id":request_id,"method":method,"params":params}))
                .send()
        };
        let read = call(
            1,
            "tools/call",
            json!({"name":"Read","arguments":{"file_path":"hello.txt"}}),
        )
        .await
        .unwrap();
        assert!(successful_mcp_text(read, 1).await.contains(SEEDED_TEXT));
        let bash = call(
            2,
            "tools/call",
            json!({"name":"Bash","arguments":{"command":"od -An -tx1 a.bin"}}),
        )
        .await
        .unwrap();
        assert!(successful_mcp_text(bash, 2).await.contains("00 ff"));
        service.shutdown_all().await;
        (state, id.to_owned(), workspace)
    }

    #[tokio::test]
    #[ignore = "requires two isolated PostgreSQL databases; the seed bridge is a fixture"]
    async fn template_application_two_postgres() {
        let (session_dsn, state_dsn) = required_env_strict();
        assert_distinct_locators(&session_dsn, &state_dsn);
        let h = Harness::new(false).await;
        let home = h._root.path().canonicalize().unwrap();
        let root = home.join("gateway");
        std::fs::create_dir(&root).unwrap();
        let machine = uuid::Uuid::now_v7();
        let session_deployment = deployment(&session_dsn);
        let remote = environment(&machine, &root);
        let resources = open(&session_deployment, &remote).await;
        let state_config = state_store_config(&state_dsn);
        let state = Arc::new(SwarmStateStore::open(&state_config).await.unwrap());
        let service = Arc::new(AcpSwarmService::new_with_session_resources(
            state.clone(),
            ActorServiceConfig {
                sandbox: Some(h.client.clone()),
                session_store: Some(session_deployment),
                machine_id: Some(machine),
                workspace_root: Some(root.clone()),
                settings_json: Some(crate::openai_environments_test::settings_json(
                    "http://127.0.0.1:9/v1",
                )),
                ..ActorServiceConfig::default()
            },
            Some(resources.session_resources()),
        ));
        let router = build_router(
            AppState::new(service.clone(), workspace_config(&root))
                .with_registry_and_template_objects(state.clone(), Some(local_objects(&root))),
        );
        let (template, info) =
            create_and_apply(&router, vec![inline("/workspace/b.bin", "AAH/")]).await;
        let id = info["id"].as_str().unwrap();
        let logical_id = format!("template-two-postgres-{machine}");
        let (status, _) = send(&router, Method::POST, "/v1/agents/sessions", Some(json!({"logicalId":logical_id, "cwd":root, "environment":{"type":"openai_hosted","environment_id":id}}))).await;
        assert_eq!(status, StatusCode::CREATED);
        let row = state.swarm_get_session(&logical_id).await.unwrap().unwrap();
        let canonical = resources.session_resources();
        assert_eq!(
            canonical
                .load_session_meta(&row.root_session_id)
                .await
                .unwrap()
                .id,
            row.root_session_id
        );
        canonical
            .load_session_history(&row.root_session_id)
            .await
            .unwrap();
        drop(canonical);
        let pg = connect(&session_dsn).await;
        assert!(peri_schema(&pg)
            .await
            .objects
            .iter()
            .all(|(_, relation)| !relation.starts_with("swarm_")));
        pg.close().await;
        let pg = connect(&state_dsn).await;
        assert_swarm_schema(&pg).await;
        pg.close().await;
        service.shutdown_all().await;
        drop(router);
        drop(service);
        close(resources).await;
        state.close().await.unwrap();
        let reopened = SwarmStateStore::open(&state_config).await.unwrap();
        assert_eq!(
            reopened
                .get_template(&template)
                .await
                .unwrap()
                .unwrap()
                .artifact
                .manifest[0]
                .size_bytes,
            3
        );
        assert_eq!(
            reopened
                .get_application(id)
                .await
                .unwrap()
                .unwrap()
                .environment_template_id,
            template
        );
        reopened.close().await.unwrap();
    }
}
