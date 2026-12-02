//! 真实网关、Rivet、PostgreSQL 与 ACP；Bun 使用真实路由和运行时，平台范围与 SRT 子进程使用替身。

use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use peri_swarm::bootstrap::{RIVET_ENDPOINT_ENV, RIVET_ENGINE_SPAWN_ENV, SETTINGS_JSON_ENV};
use peri_swarm::config::{BIND_ENV, BUN_BASE_URL_ENV, BUN_TOKEN_ENV};
use peri_swarm::domain::{SessionState, TurnStatus};
use peri_swarm::store::{SwarmSessionRow, SwarmStore, SwarmTurnRow};
use reqwest::{Client, Method, StatusCode};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Child;
use tokio::time::{sleep, timeout, Instant};

use super::*;

const SOCKET_ENV: &str = peri_sandbox_protocol::VAULT_SOCKET_ENV;
const CERT_FILE: &str = "PERI_SWARM_VAULT_TLS_CERT_FILE";
const TLS_KEY_FILE: &str = "PERI_SWARM_VAULT_TLS_KEY_FILE";
const TEST_RIVET: &str = "PERI_TEST_VAULT_RIVET_ENDPOINT";
const SESSIONS: &str = "/v1/agents/sessions";

#[tokio::test]
async fn binary_gateway_and_offline_drain_keep_vault_owner_boundaries() {
    let Some((session_dsn, state_dsn)) = required_env() else {
        return;
    };
    let Ok(rivet) = std::env::var(TEST_RIVET) else {
        eprintln!("跳过生产接线夹具：需要 {TEST_RIVET} 指向有默认测试 pool 的隔离 Rivet");
        return;
    };
    let rivet_url = url::Url::parse(&rivet).expect("隔离 Rivet 地址");
    assert_eq!(rivet_url.host_str(), Some("127.0.0.1"));
    let (_temp, home, _) = workspace();
    let bun = Bun::start(&home).await;
    let admin = connect(&state_dsn).await;
    let schema = format!("vault_gateway_it_{}", Uuid::new_v4().simple());
    let quoted = quote(&schema);
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE SCHEMA {quoted}")))
        .execute(&admin)
        .await
        .expect("建立隔离状态 schema");
    let mut dsn = url::Url::parse(&state_dsn).expect("隔离状态库地址");
    dsn.query_pairs_mut()
        .append_pair("options", &format!("-c search_path={schema}"));
    let store = SwarmStateStore::open(&state_store_config(dsn.as_str()))
        .await
        .expect("打开隔离状态库");
    let fixture = Fixture {
        home,
        bun,
        rivet,
        session_dsn,
        dsn,
        store,
        bearer: Zeroizing::new(Uuid::new_v4().to_string()),
        key: fresh_key(),
    };
    fixture.check_disabled().await;
    fixture.check_unconfirmed_boot().await;
    fixture.check_enabled_and_drain().await;
    fixture.store.close().await.expect("关闭隔离状态库");
    sqlx::query(sqlx::AssertSqlSafe(format!("DROP SCHEMA {quoted} CASCADE")))
        .execute(&admin)
        .await
        .expect("移除此用例的隔离 schema");
    admin.close().await;
}

struct Bun {
    _child: Child,
    root: PathBuf,
    base: String,
    bearer: Zeroizing<String>,
}

impl Bun {
    async fn start(home: &Path) -> Self {
        let root = home.join("bun");
        std::fs::create_dir(&root).expect("建立私桥目录");
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700))
            .expect("保护私桥目录");
        let bearer = Zeroizing::new(Uuid::new_v4().to_string());
        let mut child = Command::new("bun")
            .arg("run")
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../npm-packages/peri-sandbox/tests/vault/swarm-binary-fixture.bun.ts"
            ))
            .arg(&root)
            .env_clear()
            .env("HOME", home)
            .env("PATH", tool_path())
            .env(BUN_TOKEN_ENV, bearer.as_str())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .spawn()
            .expect("运行本地 Bun 对端");
        let mut lines = BufReader::new(child.stdout.take().expect("Bun 就绪管道")).lines();
        let base = timeout(Duration::from_secs(10), lines.next_line())
            .await
            .expect("Bun 夹具就绪超时")
            .expect("读取 Bun 就绪状态")
            .expect("Bun 未开始监听");
        let addr = url::Url::parse(&base).expect("读取本地 Bun 地址");
        assert_eq!(addr.host_str(), Some("127.0.0.1"));
        Self {
            _child: child,
            root,
            base,
            bearer,
        }
    }

    fn socket(&self) -> PathBuf {
        self.root.join("v.sock")
    }

    async fn counts(&self) -> Value {
        Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .expect("HTTP 夹具客户端")
            .get(format!("{}/__fixture_counts", self.base))
            .send()
            .await
            .expect("Bun 夹具统计")
            .json()
            .await
            .expect("Bun 夹具计数 JSON")
    }
}

struct Fixture {
    home: PathBuf,
    bun: Bun,
    rivet: String,
    session_dsn: String,
    dsn: url::Url,
    store: SwarmStateStore,
    bearer: Zeroizing<String>,
    key: Zeroizing<String>,
}

impl Fixture {
    fn gateway(&self, addr: SocketAddr, enabled: bool) -> Command {
        let mut command = binary(&self.home);
        command
            .envs([
                (SESSION_STORE_ENV, self.session_dsn.as_str()),
                (STATE_STORE_ENV, self.dsn.as_str()),
                (
                    WORKSPACE_ROOT_ENV,
                    self.home.to_str().expect("隔离工作区地址"),
                ),
                (MACHINE_ID_ENV, MACHINE_ID),
                (API_KEY_ENV, self.bearer.as_str()),
                (RIVET_ENDPOINT_ENV, self.rivet.as_str()),
                (RIVET_ENGINE_SPAWN_ENV, "never"),
                (BUN_BASE_URL_ENV, self.bun.base.as_str()),
                (BUN_TOKEN_ENV, self.bun.bearer.as_str()),
                (ENABLED, if enabled { "true" } else { "false" }),
            ])
            .env(SOCKET_ENV, self.bun.socket())
            .env(BIND_ENV, addr.to_string());
        let settings = json!({"config": {
            "active_alias": "sonnet",
            "providers": [{"id": "fixture", "type": "openai", "apiKey": Uuid::new_v4().to_string(), "baseUrl": "http://127.0.0.1:1/v1"}],
            "profiles": {"sonnet": {"provider": "fixture", "model": "fixture-model"}},
        }});
        command.env(SETTINGS_JSON_ENV, settings.to_string());
        if enabled {
            command.env(KEY, self.key.as_str());
        }
        command
    }

    async fn check_disabled(&self) {
        let addr = standby_addr();
        let mut command = self.gateway(addr, false);
        command
            .env(CERT_FILE, "unreadable")
            .env(TLS_KEY_FILE, "unreadable");
        let server = Gateway::start(command, addr, None).await;
        let id = new_id();
        let ordinary = server
            .request(&self.bearer, Method::POST, SESSIONS, Some(hosted(&id)))
            .await;
        ordinary.expect(StatusCode::CREATED);
        assert!(ordinary.json["environment"]["id"]
            .as_str()
            .is_some_and(|id| id.starts_with("env_") && !id.starts_with("env_vlt_")));
        let rejected = server
            .request(
                &self.bearer,
                Method::POST,
                SESSIONS,
                Some(dedicated(&new_id(), &format!("vault_{}", Uuid::now_v7()))),
            )
            .await;
        rejected.expect(StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(rejected.json["error"]["code"], "vaults_disabled");
        let path = format!("{SESSIONS}/{id}");
        server
            .request(&self.bearer, Method::DELETE, &path, None)
            .await
            .expect(StatusCode::OK);
        let counts = self.bun.counts().await;
        assert_eq!(counts["ordinaryReserve"], 1);
        assert_eq!(
            counts["private"],
            Value::Null,
            "关闭态不能握手或调用任何私桥路由"
        );
        server.shutdown().await;
    }

    async fn check_unconfirmed_boot(&self) {
        let unavailable = self.bun.root.join("unconfirmed");
        std::fs::File::create(&unavailable).expect("锁存夹具范围");
        let addr = standby_addr();
        let mut command = self.gateway(addr, true);
        let _cert = add_tls(&mut command, &self.home).await;
        let rejected = outcome(&mut command).await;
        assert_eq!(rejected.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&rejected.stderr)
            .contains("私有 Vault 桥不可用或未确认上一运行周期停止"));
        assert!(
            tokio::net::TcpStream::connect(addr).await.is_err(),
            "未确认 boot 不得监听网关"
        );
        std::fs::remove_file(unavailable).expect("解除夹具范围锁存");
    }

    async fn start_enabled(&self) -> Gateway {
        let addr = standby_addr();
        let mut command = self.gateway(addr, true);
        let cert = add_tls(&mut command, &self.home).await;
        Gateway::start(command, addr, Some(&cert)).await
    }

    async fn check_enabled_and_drain(&self) {
        let server = self.start_enabled().await;
        server.reject_plaintext().await;
        let vault = server
            .request(&self.bearer, Method::POST, "/v1/vaults", Some(json!({})))
            .await;
        vault.expect(StatusCode::CREATED);
        let vault_id = vault.json["id"].as_str().expect("Vault 公开 ID");
        let id = new_id();
        let path = format!("{SESSIONS}/{id}");
        let created = server
            .request(
                &self.bearer,
                Method::POST,
                SESSIONS,
                Some(dedicated(&id, vault_id)),
            )
            .await;
        let after_create = self.bun.counts().await;
        assert_eq!(
            created.status,
            StatusCode::CREATED,
            "专用创建错误码：{}；路由计数：{after_create}",
            created.json["error"]["code"].as_str().unwrap_or("-")
        );
        assert!(created.json["environment"]["id"]
            .as_str()
            .is_some_and(|id| id.starts_with("env_vlt_")));
        assert_eq!(after_create["reserve"], 1);
        assert_eq!(after_create["prepare"], 1);
        assert_eq!(after_create["start"], 1);
        assert_eq!(after_create["providerStart"], 1);
        assert!(after_create["workspaceToolsList"]
            .as_u64()
            .is_some_and(|n| n > 0));
        assert!(after_create["workspaceResourcesList"]
            .as_u64()
            .is_some_and(|n| n > 0));
        let patched = server
            .request(
                &self.bearer,
                Method::POST,
                &path,
                Some(json!({"vault_ids": []})),
            )
            .await;
        patched.expect(StatusCode::OK);
        assert_eq!(patched.json["vault_ids"], json!([]));
        assert_eq!(self.generation(&id).await, Some(2));
        assert_eq!(self.bun.counts().await["fence"], 1);
        server
            .request(&self.bearer, Method::DELETE, &path, None)
            .await
            .expect(StatusCode::OK);
        assert_eq!(self.generation(&id).await, None);
        let after_delete = self.bun.counts().await;
        assert_eq!(after_delete["close"], 1);
        assert_eq!(after_delete["start"], 1, "更新或删除不得启动新 run");
        assert_eq!(
            after_delete["ordinaryReserve"], 1,
            "专用生命周期不得触达普通桥"
        );
        self.check_drain(server, vault_id).await;
    }

    async fn check_drain(&self, server: Gateway, vault_id: &str) {
        let id = new_id();
        let path = format!("{SESSIONS}/{id}");
        let create = || Some(dedicated(&id, vault_id));
        server
            .request(&self.bearer, Method::POST, SESSIONS, create())
            .await
            .expect(StatusCode::CREATED);
        let original = self.row(&id).await;
        self.store
            .swarm_upsert_turn(SwarmTurnRow {
                logical_id: id.clone(),
                turn_id: "interrupted".to_owned(),
                status: TurnStatus::InProgress,
                created_at: 1,
                started_at: Some(1),
                completed_at: None,
                error: None,
                usage: None,
                subagent_id: None,
            })
            .await
            .expect("记录旧 owner 的未结 turn");
        let calls = self.bun.counts().await;
        let locked = outcome(&mut self.drain(&id)).await;
        assert_eq!(locked.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&locked.stderr).contains("无法锁定私有目录"));
        assert_eq!(self.bun.counts().await, calls);
        server.shutdown().await;

        let new_owner = self.start_enabled().await;
        let before = self.bun.counts().await;
        for reply in [
            new_owner
                .request(&self.bearer, Method::POST, SESSIONS, create())
                .await,
            new_owner
                .request(
                    &self.bearer,
                    Method::POST,
                    &path,
                    Some(json!({"vault_ids": []})),
                )
                .await,
            new_owner
                .request(&self.bearer, Method::DELETE, &path, None)
                .await,
        ] {
            reply.expect(StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(reply.json["error"]["code"], "vault_runtime_unavailable");
        }
        assert_eq!(
            self.bun.counts().await,
            before,
            "后继不能用 Bun 代替旧 ACP 停止证明"
        );
        assert_eq!(
            self.row(&id).await.state,
            SessionState::VaultStopUnconfirmed
        );
        assert_eq!(self.generation(&id).await, Some(1));
        new_owner.shutdown().await;

        let unavailable = self.bun.root.join("unconfirmed");
        std::fs::File::create(&unavailable).expect("锁存夹具范围");
        let rejected = outcome(&mut self.drain(&id)).await;
        assert_eq!(rejected.status.code(), Some(1));
        assert_eq!(
            self.row(&id).await.state,
            SessionState::VaultStopUnconfirmed
        );
        assert!(self
            .store
            .swarm_has_open_turn(&id)
            .await
            .expect("读取未结 turn"));
        std::fs::remove_file(unavailable).expect("解除夹具范围锁存");
        let drained = outcome(&mut self.drain(&id)).await;
        assert_eq!(drained.status.code(), Some(0));
        assert!(String::from_utf8_lossy(&drained.stderr).contains("Vault 会话排空已确认"));
        assert!(!self
            .store
            .swarm_has_open_turn(&id)
            .await
            .expect("回读未结 turn"));
        let terminal = self
            .store
            .swarm_get_turn(&id, "interrupted")
            .await
            .unwrap()
            .expect("读取终态 turn");
        assert_eq!(terminal.status, TurnStatus::Failed);
        assert!(terminal.completed_at.is_some());
        assert_eq!(self.row(&id).await.state, SessionState::VaultCreating);

        let recovered = self.start_enabled().await;
        recovered
            .request(&self.bearer, Method::POST, SESSIONS, create())
            .await
            .expect(StatusCode::OK);
        let after = self.row(&id).await;
        assert_eq!(after.state, SessionState::Idle);
        assert_eq!(after.root_session_id, original.root_session_id);
        assert_eq!(after.environment, original.environment);
        assert_eq!(after.cwd, original.cwd);
        assert_eq!(self.generation(&id).await, Some(1));
        assert_eq!(self.bun.counts().await["start"], 3);
        recovered
            .request(&self.bearer, Method::DELETE, &path, None)
            .await
            .expect(StatusCode::OK);
        recovered.shutdown().await;
    }

    fn drain(&self, id: &str) -> Command {
        let mut command = binary(&self.home);
        command
            .args(["vault-drain", id])
            .env(STATE_STORE_ENV, self.dsn.as_str())
            .env(SOCKET_ENV, self.bun.socket())
            .env(BUN_TOKEN_ENV, self.bun.bearer.as_str());
        command
    }

    async fn generation(&self, id: &str) -> Option<i64> {
        self.store
            .swarm_vaults()
            .unwrap()
            .get_mount(id)
            .await
            .unwrap()
            .map(|mount| mount.generation)
    }

    async fn row(&self, id: &str) -> SwarmSessionRow {
        self.store
            .swarm_get_session(id)
            .await
            .unwrap()
            .expect("读取挂载会话")
    }
}

fn new_id() -> String {
    format!("vault-gate-{}", Uuid::new_v4().simple())
}

fn hosted(id: &str) -> Value {
    json!({"logicalId": id, "environment": {"type": "openai_hosted"}})
}

fn dedicated(id: &str, vault_id: &str) -> Value {
    let mut body = hosted(id);
    body["vault_ids"] = json!([vault_id]);
    body
}

fn tool_path() -> std::ffi::OsString {
    std::env::var_os("PATH").expect("夹具依赖 Bun 和 OpenSSL 的 PATH")
}

fn standby_addr() -> SocketAddr {
    TcpListener::bind("127.0.0.1:0")
        .expect("选取本地测试端口")
        .local_addr()
        .unwrap()
}

// OpenSSL 不落盘或返回私钥：一次性 PEM 只从匿名管道送到子进程 stdin。
async fn add_tls(command: &mut Command, home: &Path) -> PathBuf {
    let cert = home.join(format!("cert-{}.pem", Uuid::new_v4().simple()));
    let mut openssl = Command::new("openssl")
        .args([
            "req",
            "-x509",
            "-newkey",
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:P-256",
            "-nodes",
            "-days",
            "1",
            "-subj",
            "/CN=peri-swarm",
            "-addext",
            "subjectAltName=DNS:peri-swarm",
            "-addext",
            "basicConstraints=critical,CA:FALSE",
            "-addext",
            "keyUsage=critical,digitalSignature",
            "-addext",
            "extendedKeyUsage=serverAuth",
            "-keyout",
            "/dev/stdout",
            "-out",
        ])
        .arg(&cert)
        .env_clear()
        .env("HOME", home)
        .env("PATH", tool_path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .expect("生成临时 TLS 证书");
    let pipe: Stdio = openssl
        .stdout
        .take()
        .expect("TLS 匿名管道")
        .try_into()
        .expect("传递 TLS 匿名管道");
    assert!(openssl.wait().await.expect("等待 TLS 证书").success());
    command
        .env(CERT_FILE, &cert)
        .env(TLS_KEY_FILE, "/dev/stdin")
        .stdin(pipe);
    cert
}

struct Gateway {
    child: Child,
    addr: SocketAddr,
    base: String,
    client: Client,
}

impl Gateway {
    async fn start(mut command: Command, addr: SocketAddr, cert: Option<&Path>) -> Self {
        let builder = Client::builder()
            .http1_only()
            .no_proxy()
            .timeout(Duration::from_secs(60));
        let (base, builder) = if let Some(cert) = cert {
            let public = std::fs::read(cert).expect("读取临时公有证书");
            let ca = reqwest::Certificate::from_pem(&public).expect("装载 TLS 信任锚");
            (
                format!("https://peri-swarm:{}", addr.port()),
                builder.resolve("peri-swarm", addr).add_root_certificate(ca),
            )
        } else {
            (format!("http://{addr}"), builder)
        };
        let client = builder.build().expect("网关验证客户端");
        let mut child = command
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("启动真实网关");
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            assert!(
                child.try_wait().expect("查询网关进程").is_none(),
                "网关监听前退出"
            );
            match client
                .get(format!("{base}/healthz"))
                .timeout(Duration::from_millis(600))
                .send()
                .await
            {
                Ok(response) if response.status() == StatusCode::OK => break,
                Err(error) if Instant::now() >= deadline => panic!("网关未按配置就绪：{error}"),
                _ => assert!(Instant::now() < deadline, "网关未按配置就绪"),
            }
            sleep(Duration::from_millis(50)).await;
        }
        Self {
            child,
            addr,
            base,
            client,
        }
    }

    async fn request(
        &self,
        bearer: &str,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Reply {
        let mut request = self
            .client
            .request(method, format!("{}{path}", self.base))
            .bearer_auth(bearer)
            .header("OpenAI-Beta", "agents=v1");
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.expect("调用真实网关");
        Reply {
            status: response.status(),
            json: response.json().await.expect("网关 JSON"),
        }
    }

    async fn reject_plaintext(&self) {
        for forwarded in ["", "X-Forwarded-Proto: https\r\n"] {
            let mut socket = tokio::net::TcpStream::connect(self.addr)
                .await
                .expect("连接 TLS 端口");
            let request = format!("POST /v1/vaults HTTP/1.1\r\nHost: peri-swarm\r\n{forwarded}Content-Length: 2\r\nConnection: close\r\n\r\n{{}}");
            socket
                .write_all(request.as_bytes())
                .await
                .expect("尝试明文请求");
            let mut reply = [0; 256];
            let bytes = timeout(Duration::from_secs(6), socket.read(&mut reply))
                .await
                .expect("TLS 拒绝超时");
            match bytes {
                Ok(n) => assert!(
                    !reply[..n].starts_with(b"HTTP/"),
                    "明文请求不能进入现有 HTTP router"
                ),
                Err(error) => assert_eq!(error.kind(), std::io::ErrorKind::ConnectionReset),
            }
        }
    }

    async fn shutdown(mut self) {
        let pid = self.child.id().expect("测试网关子进程");
        // SAFETY: 只给当前未回收的测试子进程发送其正常退出信号。
        assert_eq!(unsafe { libc::kill(pid as libc::pid_t, libc::SIGINT) }, 0);
        assert!(timeout(Duration::from_secs(45), self.child.wait())
            .await
            .expect("关闭测试网关超时")
            .expect("回收测试网关进程")
            .success());
    }
}

struct Reply {
    status: StatusCode,
    json: Value,
}

impl Reply {
    fn expect(&self, status: StatusCode) {
        assert_eq!(
            self.status,
            status,
            "网关错误码：{}",
            self.json["error"]["code"].as_str().unwrap_or("-")
        );
    }
}
