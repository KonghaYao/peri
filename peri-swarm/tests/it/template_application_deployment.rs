//! 调度方验收入口：只用隔离测试库和临时目录，默认不执行。

#[cfg(unix)]
mod isolated {
    use super::super::*;
    use peri_swarm::objects::{OpenDalTemplateObjectStore, TemplateObjectConfig};
    use peri_swarm::store::SwarmStateStore;
    use std::path::Path as FsPath;
    use std::process::Stdio;
    use std::time::{Duration, Instant};
    use tokio::io::{AsyncBufReadExt, BufReader};
    use tokio::process::{Child, Command};

    use crate::state_store_support::{
        assert_distinct_locators, assert_swarm_schema, close, connect, deployment, environment,
        open, peri_schema, required_env_strict, state_store_config,
    };

    struct IsolatedBridge(Child, BunSandboxClient);

    impl IsolatedBridge {
        async fn start(path: &FsPath, provider: &FsPath) -> Self {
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
            let mut child = command.spawn().expect("launch isolated Bun bridge");
            let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
            let line = tokio::time::timeout(Duration::from_secs(10), lines.next_line())
                .await
                .expect("isolated bridge startup timeout")
                .unwrap()
                .expect("isolated bridge did not listen");
            let port: u16 = line.parse().expect("isolated bridge did not report a port");
            tokio::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });
            Self(
                child,
                BunSandboxClient::new(SandboxClientConfig {
                    base_url: Url::parse(&format!("http://127.0.0.1:{port}")).unwrap(),
                    token: Some(REQUEST_FIXTURE_AUTH.into()),
                }),
            )
        }

        async fn stop(&mut self) {
            // 关闭本测试独占的控制管道，由 Bun 停止自己管理的实例后退出。
            drop(self.0.stdin.take());
            let status = tokio::time::timeout(Duration::from_secs(30), self.0.wait())
                .await
                .expect("isolated stop timeout")
                .unwrap();
            assert!(status.success(), "isolated Bun did not stop cleanly");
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
        use std::os::unix::fs::PermissionsExt;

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
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let cwd = root.join("gateway");
        std::fs::create_dir(&cwd).unwrap();
        let sandbox_root = root.join("bridge");
        let mut bridge = IsolatedBridge::start(&sandbox_root, &peri).await;
        let state = Arc::new(MemorySwarmStore::new());
        let service = Arc::new(AcpSwarmService::new(
            state.clone(),
            ActorServiceConfig {
                sandbox: Some(bridge.1.clone()),
                session_store_path: Some(root.join("threads.db")),
                settings_json: Some(crate::openai_environments_test::settings_json(
                    "http://127.0.0.1:9/v1",
                )),
                ..ActorServiceConfig::default()
            },
        ));
        let router = build_router(
            AppState::new(service.clone(), workspace_config(&cwd))
                .with_registry_and_template_objects(state.clone(), Some(local_objects(&cwd))),
        );
        let bytes = vec![255_u8; MAX_FILE_BYTES - 7];
        let mut files = vec![
            inline("/workspace/hello.txt", "aGVsbG8="),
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

        let url = bridge
            .1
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
        assert!(read.status().is_success());
        assert!(read.text().await.unwrap().contains("hello"));
        let bash = call(
            2,
            "tools/call",
            json!({"name":"Bash","arguments":{"command":"od -An -tx1 a.bin"}}),
        )
        .await
        .unwrap();
        assert!(bash.status().is_success());
        assert!(bash.text().await.unwrap().contains("00 ff"));

        bridge.stop().await;
        let mut restarted = IsolatedBridge::start(&sandbox_root, &peri).await;
        let restored = Arc::new(AcpSwarmService::new(
            state.clone(),
            ActorServiceConfig {
                sandbox: Some(restarted.1.clone()),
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
        restarted.stop().await;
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
        let (status, _) = send(&router, Method::POST, "/v1/agents/sessions", Some(json!({"logicalId":"template-two-postgres", "cwd":root, "environment":{"type":"openai_hosted","environment_id":id}}))).await;
        assert_eq!(status, StatusCode::CREATED);
        let row = state
            .swarm_get_session("template-two-postgres")
            .await
            .unwrap()
            .unwrap();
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
