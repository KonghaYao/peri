//! 真实磁盘 spool 的恢复与生命周期断言（契约 §5.2、§8 的 `tests/spool_recovery.rs` 行）。
//!
//! 在真实文件系统与进程上验证以下场景。
//! 1. `crash_while_sending_resumes_identical_bytes`：子进程在请求在途时被 `SIGKILL`，磁盘上留下
//!    `sending` 对象；重启补发同一份正文，且磁盘正文与线包正文逐字节相同（事件不丢、允许重复）；
//! 2. `half_written_residue_is_never_sent`：tmp 半写残留不可见、启动即清扫、绝不被发送；
//! 3. `expired_retry_wait_terminates_without_send`：`retry_wait` 到期按原 TTL 终结，不发送、按
//!    终态清理。
//!
//! 「崩溃」一律由**真实子进程**执行：`std::env::current_exe()` 重新执行本测试二进制，随后用
//! `Child::kill`（`SIGKILL`）终止；不用单进程对象重建冒充崩溃，也不凭 PID 文件判断存活。服务端是
//! 本文件内的本地 TCP fixture：真实读请求字节、真实回 503/200、真实保持连接；不依赖公网或真实
//! Langfuse。崩溃恢复和过期清理各起一个子进程，按磁盘对象及请求字节推进。
//! 过期清理需跨越真实 TTL，故自然耗时约数秒。

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use langfuse_client::client::ExportConfig;
use langfuse_client::config::{BatcherConfig, TelemetryConfig};
use langfuse_client::spool;
use langfuse_client::spool::native::NativeSpool;
use langfuse_client::spool::ObjectId;
use langfuse_client::spool::ObjectMeta;
use langfuse_client::spool::RouteFingerprint;
use langfuse_client::spool::SpoolError;
use langfuse_client::spool::SpoolState;
use langfuse_client::spool::SpoolStore;
use langfuse_client::spool::SpoolUsage;
use langfuse_client::types::{GenerationBody, TraceBody};
use langfuse_client::{Batcher, IngestionEvent, LangfuseClient, ShutdownReport};
use sha2::{Digest, Sha256};

const PK: &str = "pk-spool-recovery";
const SK: &str = "sk-spool-recovery";
/// 端口配额：用例正文都很小，8 MiB 足够且不依赖宿主机可用空间。
const QUOTA_BYTES: u64 = 8 * 1024 * 1024;
/// 正文落盘阈值：1 字节即越界，强制正文以磁盘对象供给（恢复路径只处理文件正文）。
const FILE_BACKED_BYTES: usize = 1;
/// 等待真实事件的统一上限；到点即失败，不用固定 sleep 赌时序。
const WAIT: Duration = Duration::from_secs(20);
/// 子进程侧自保上限：父进程忘记放行也不会留下悬挂进程。
const CHILD_WAIT: Duration = Duration::from_secs(30);

// 子进程协议：同一测试二进制以这些环境变量重新执行自身，扮演 [`child_helper`]。
const CHILD_HELPER: &str = "spool_recovery::child_helper";
const CHILD_ROOT: &str = "PERI_SPOOL_RECOVERY_ROOT";
const CHILD_URL: &str = "PERI_SPOOL_RECOVERY_URL";
const CHILD_RELEASE: &str = "PERI_SPOOL_RECOVERY_RELEASE";
const CHILD_TTL_MS: &str = "PERI_SPOOL_RECOVERY_TTL_MS";

// ─── 事件 fixture ───────────────────────────────────────────────────

fn trace_event(id: &str) -> IngestionEvent {
    IngestionEvent::TraceCreate {
        id: id.into(),
        timestamp: "2026-01-01T00:00:00Z".into(),
        body: TraceBody {
            id: Some(format!("trace-{id}")),
            name: Some(id.into()),
            ..Default::default()
        },
        metadata: None,
    }
}

fn generation_event(id: &str) -> IngestionEvent {
    IngestionEvent::GenerationCreate {
        id: id.into(),
        timestamp: "2026-01-01T00:00:00Z".into(),
        body: GenerationBody {
            id: Some(format!("gen-{id}")),
            trace_id: Some("019a0000-0000-7000-8000-000000000001".into()),
            name: Some(id.into()),
            start_time: Some("2026-01-01T00:00:00Z".into()),
            end_time: Some("2026-01-01T00:00:01Z".into()),
            input: Some(serde_json::json!({"messages": ["payload"]})),
            output: Some(serde_json::json!("done")),
            ..Default::default()
        },
        metadata: None,
    }
}

/// 两条 span：`event_count` 与「过期/恢复事件数」的断言都按它计量。
fn events() -> Vec<IngestionEvent> {
    vec![trace_event("recovery-1"), generation_event("recovery-2")]
}

const EVENT_COUNT: u64 = 2;

// ─── 本地 HTTP fixture ──────────────────────────────────────────────

/// 一条请求记录：按 `Content-Length` 读到的正文与是否读满。
#[derive(Clone)]
struct Request {
    body: Vec<u8>,
    /// 正文读满（`Content-Length` 全部到齐）；半途断开的记录不计入交付断言。
    complete: bool,
}

const RESPONSE_OK: &[u8] = b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\
    content-length: 2\r\nconnection: close\r\n\r\n{}";
/// 可恢复错误：429/502/503/504 之一；`retry-after` 让重试窗口对用例可观察。
const RESPONSE_503: &[u8] = b"HTTP/1.1 503 Service Unavailable\r\ncontent-type: text/plain\r\n\
    retry-after: 1\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";

/// 服务端行为：正常回 200，或在读满正文后停住（请求在途，客户端拿不到确认）。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Policy {
    Respond,
    StallAfterBody,
}

struct Shared {
    healthy: AtomicBool,
    stall: AtomicBool,
    requests: Mutex<Vec<Request>>,
}

struct Server {
    url: String,
    shared: Arc<Shared>,
    join: tokio::task::JoinHandle<()>,
}

impl Server {
    fn start(policy: Policy) -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind local server");
        listener
            .set_nonblocking(true)
            .expect("nonblocking listener");
        let url = format!("http://{}", listener.local_addr().expect("local addr"));
        let shared = Arc::new(Shared {
            healthy: AtomicBool::new(true),
            stall: AtomicBool::new(policy == Policy::StallAfterBody),
            requests: Mutex::new(Vec::new()),
        });
        let serving = Arc::clone(&shared);
        let join = tokio::spawn(async move {
            let listener = tokio::net::TcpListener::from_std(listener).expect("adopt listener");
            while let Ok((stream, _)) = listener.accept().await {
                let serving = Arc::clone(&serving);
                tokio::spawn(async move {
                    serve(stream, &serving).await;
                });
            }
        });
        Self { url, shared, join }
    }

    /// 该连接是否回 200；`false` 一律回可恢复的 503。
    fn set_healthy(&self, healthy: bool) {
        self.shared.healthy.store(healthy, Ordering::SeqCst);
    }

    /// 放行被停住的响应（含已由崩溃进程放弃的连接）。
    fn release(&self) {
        self.shared.stall.store(false, Ordering::SeqCst);
    }

    fn records(&self) -> Vec<Request> {
        self.shared
            .requests
            .lock()
            .expect("request records")
            .clone()
    }

    /// 正文读满的请求数：请求在途判定的真实依据。
    fn complete(&self) -> usize {
        self.records()
            .iter()
            .filter(|request| request.complete)
            .count()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.join.abort();
    }
}

async fn serve(mut stream: tokio::net::TcpStream, shared: &Shared) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut buffer = Vec::new();
    let head_end = loop {
        if let Some(end) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break end;
        }
        let mut chunk = [0u8; 8192];
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(read) => buffer.extend_from_slice(&chunk[..read]),
        }
    };
    let head = String::from_utf8_lossy(&buffer[..head_end]).into_owned();
    let mut body = buffer[head_end + 4..].to_vec();
    let length = header(&head, "content-length")
        .and_then(|value| value.parse::<usize>().ok())
        .expect("每个 OTLP 请求都必须带 Content-Length");
    let mut complete = true;
    while body.len() < length {
        let mut chunk = [0u8; 8192];
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => {
                complete = false;
                break;
            }
            Ok(read) => body.extend_from_slice(&chunk[..read]),
        }
    }
    body.truncate(length.min(body.len()));
    shared
        .requests
        .lock()
        .expect("request records")
        .push(Request { body, complete });
    if !complete {
        return;
    }
    // 请求在途：正文已读满但确认尚未发出（真实保持连接，直到用例放行）。
    while shared.stall.load(Ordering::SeqCst) {
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    let response = if shared.healthy.load(Ordering::SeqCst) {
        RESPONSE_OK
    } else {
        RESPONSE_503
    };
    let _ = stream.write_all(response).await;
    let _ = stream.flush().await;
    let _ = stream.shutdown().await;
}

/// 头部逐字查找（HTTP 头名大小写不敏感）。
fn header(head: &str, name: &str) -> Option<String> {
    head.lines().skip(1).find_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.trim()
            .eq_ignore_ascii_case(name)
            .then(|| value.trim().to_string())
    })
}

// ─── Batcher / spool 装配 ───────────────────────────────────────────

fn telemetry(ttl: Duration) -> TelemetryConfig {
    TelemetryConfig {
        payload_memory_threshold_bytes: FILE_BACKED_BYTES,
        spool_ttl: ttl,
        ..Default::default()
    }
}

fn batcher_config(ttl: Duration) -> BatcherConfig {
    BatcherConfig {
        queue_capacity: 8,
        flush_interval: Duration::from_secs(30),
        telemetry: telemetry(ttl),
        ..Default::default()
    }
}

/// 导出配置：短退避便于观察周期内重试；编码与 wire 上限保持默认（必须与 telemetry 一致）。
fn client(url: &str) -> LangfuseClient {
    LangfuseClient::new(PK, SK, url, 3)
        .with_export_config(ExportConfig {
            initial_retry_delay: Duration::from_millis(20),
            max_retry_delay: Duration::from_millis(40),
            ..Default::default()
        })
        .expect("export config")
}

fn route(url: &str) -> RouteFingerprint {
    spool::route_fingerprint(url, PK, SK).expect("route fingerprint")
}

fn spool_at(root: &Path, url: &str) -> Arc<dyn SpoolStore> {
    Arc::new(
        NativeSpool::open_at(root.to_path_buf(), route(url), QUOTA_BYTES).expect("native spool"),
    )
}

fn batcher(spool: Arc<dyn SpoolStore>, url: &str, ttl: Duration) -> Batcher {
    Batcher::try_new(client(url), batcher_config(ttl), Some(spool)).expect("batcher")
}

// ─── 磁盘观察与等待 ─────────────────────────────────────────────────

/// 契约的墙钟口径：Unix 毫秒（与 Batcher 的 `wall_ms` 同源）。
fn wall_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("wall clock")
        .as_millis() as i64
}

fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// route 部署目录 `<root>/peri/telemetry-spool/v1/<route-hex>`；用例 root 由 tempdir 独占，
/// 同一 root 只有一个 route（endpoint 与凭据固定），故目录名可唯一确定。
fn route_dir(root: &Path) -> PathBuf {
    let base = root.join("peri/telemetry-spool/v1");
    let mut found: Vec<PathBuf> = fs::read_dir(&base)
        .expect("spool version dir")
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    found.sort();
    assert_eq!(found.len(), 1, "用例 root 只应有一个 route 目录");
    found.pop().expect("route dir")
}

/// 逐字节读取已发布正文（只经公开端口，不触碰宿主路径拼接）。
fn read_object_body(store: &Arc<dyn SpoolStore>, id: ObjectId) -> Vec<u8> {
    let mut reader = store.open(id).expect("open spool body");
    let mut body = Vec::new();
    reader.read_to_end(&mut body).expect("read spool body");
    body
}

/// 轮询用枚举：删除与插入期间允许重复；对象正在被删除时端口可能瞬时返回 `Corrupt`
/// （正文已删、描述尚在），此处只当作「本轮没有稳定页」，不当成失败也不当成空页。
fn try_list(store: &Arc<dyn SpoolStore>) -> Option<Vec<ObjectMeta>> {
    match store.list(None, 64) {
        Ok(page) => Some(page.entries),
        Err(SpoolError::Corrupt { .. }) => None,
        Err(error) => panic!("list spool page: {error}"),
    }
}

async fn wait_for(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !ready() {
        assert!(Instant::now() < deadline, "等待超时: {what}");
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

/// 等磁盘上没有可见对象：只认**成功枚举出的空页**，删除途中的瞬时错误继续等。
async fn wait_empty(store: &Arc<dyn SpoolStore>, what: &str) {
    wait_for(
        what,
        || matches!(try_list(store), Some(entries) if entries.is_empty()),
    )
    .await;
}

/// 轮询真实磁盘对象（`SpoolStore::list`），谓词成立时返回当时的元数据。
async fn wait_for_object(
    store: &Arc<dyn SpoolStore>,
    what: &str,
    mut ready: impl FnMut(&ObjectMeta) -> bool,
) -> ObjectMeta {
    let deadline = Instant::now() + WAIT;
    let mut history: Vec<String> = Vec::new();
    loop {
        let entries = try_list(store);
        if let Some(meta) = entries.iter().flatten().find(|meta| ready(meta)) {
            return meta.clone();
        }
        {
            let iterated_entries = entries.iter().flatten();
            for meta in iterated_entries {
                let line = format!(
                    "{:?}/attempts={}/events={}/due={:?}",
                    meta.state, meta.attempts, meta.event_count, meta.next_attempt_at_ms
                );
                if history.last() != Some(&line) {
                    history.push(line);
                }
            }
        }
        assert!(
            Instant::now() < deadline,
            "等待超时: {what}；状态历史 {history:?}"
        );
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

/// 正文读满的请求（`Content-Length` 全部到齐）；崩溃进程留下的半截请求不计入交付断言。
fn complete_requests(server: &Server) -> Vec<Request> {
    server
        .records()
        .into_iter()
        .filter(|request| request.complete)
        .collect()
}

// ─── 真实子进程 ─────────────────────────────────────────────────────

/// 跨进程 helper：只在父进程设置了环境变量时工作；被测试框架单独执行时直接返回。
///
/// 角色是「另一个真实进程」：用自己的 `NativeSpool` 打开同一 root，把对象持久为
/// `retry_wait`/`sending` 后保持持有 claim，直到父进程放行或直接 `SIGKILL`。
#[tokio::test]
#[ignore = "跨进程 helper：由本文件的恢复用例以子进程重新执行"]
async fn child_helper() {
    let Some(root) = std::env::var_os(CHILD_ROOT) else {
        return;
    };
    let url = std::env::var(CHILD_URL).expect("child url");
    let spool = spool_at(Path::new(&root), &url);
    let release = PathBuf::from(std::env::var_os(CHILD_RELEASE).expect("child release"));
    let ttl_ms: u64 = std::env::var(CHILD_TTL_MS)
        .expect("child ttl")
        .parse()
        .expect("child ttl number");
    let batcher = batcher(spool, &url, Duration::from_millis(ttl_ms));
    for event in events() {
        batcher.try_add(event).expect("child admit");
    }
    // 一次 flush 后对象已持久（`sending`/`retry_wait`）；句柄留在重试队列里，进程活着就持有 claim。
    // 本轮确认的具体形态（待交付/在途）由父进程按磁盘状态判定，子进程不替它下结论。
    let _ = batcher.flush().await;
    wait_for_release(&release).await;
}

/// 子进程侧等待放行；到点自行退出，父进程不会永久等待。
async fn wait_for_release(release: &Path) {
    let deadline = Instant::now() + CHILD_WAIT;
    while Instant::now() < deadline {
        if release.exists() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

struct ChildProcess {
    child: Option<Child>,
    stderr: Option<std::process::ChildStderr>,
    release: PathBuf,
}

impl ChildProcess {
    /// `SIGKILL`：不执行任何本地清理，磁盘状态即崩溃现场。
    fn kill_and_wait(mut self) {
        let mut child = self.child.take().expect("child handle");
        let _ = child.kill();
        let _ = child.wait();
        self.dump_stderr();
    }

    /// 子进程在被杀之前写下的诊断（例如 panic 消息）：只在非空时转出。
    fn dump_stderr(&mut self) {
        let Some(stream) = self.stderr.as_mut() else {
            return;
        };
        let mut text = String::new();
        if stream.read_to_string(&mut text).is_ok() && !text.trim().is_empty() {
            eprintln!("子进程 stderr:\n{text}");
        }
    }
}

impl Drop for ChildProcess {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            // 用例 panic 也要结束子进程，避免留下持锁进程干扰后续断言。
            let _ = fs::write(&self.release, b"release");
            let _ = child.kill();
            let _ = child.wait();
            self.stderr = child.stderr.take();
            self.dump_stderr();
        }
    }
}

/// 子进程描述：真实临时 root、父进程服务端 URL、对象 TTL 与放行文件。
struct ChildSpec<'scenario> {
    root: &'scenario Path,
    url: &'scenario str,
    ttl: Duration,
    release: PathBuf,
}

impl<'scenario> ChildSpec<'scenario> {
    fn publish(
        root: &'scenario Path,
        url: &'scenario str,
        ttl: Duration,
        release: PathBuf,
    ) -> Self {
        Self {
            root,
            url,
            ttl,
            release,
        }
    }
}

/// 以当前测试二进制重新执行自身，扮演 [`child_helper`]（真实进程、真实文件锁）。
fn spawn_child(spec: ChildSpec<'_>) -> ChildProcess {
    let exe = std::env::current_exe().expect("current test binary");
    let mut command = Command::new(exe);
    command
        .arg(CHILD_HELPER)
        .args(["--exact", "--ignored", "--test-threads=1"])
        .env(CHILD_ROOT, spec.root)
        .env(CHILD_URL, spec.url)
        .env(CHILD_RELEASE, &spec.release)
        .env(CHILD_TTL_MS, spec.ttl.as_millis().to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = command.spawn().expect("spawn child test process");
    let stderr = child.stderr.take();
    ChildProcess {
        child: Some(child),
        stderr,
        release: spec.release,
    }
}

// ─── 用例 ───────────────────────────────────────────────────────────

/// 契约 §8「P1/P4：崩溃恢复」的 sending 边界：子进程在请求在途时被 `SIGKILL`，磁盘上留下
/// `sending` 对象；重启补发同一份正文，且磁盘正文与线包正文逐字节相同（事件不丢）。
#[tokio::test]
async fn crash_while_sending_resumes_identical_bytes() {
    let dir = tempfile::TempDir::new().expect("temp dir");
    let server = Server::start(Policy::StallAfterBody);
    let store = spool_at(dir.path(), &server.url);
    let child = spawn_child(ChildSpec::publish(
        dir.path(),
        &server.url,
        Duration::from_secs(60),
        dir.path().join("child.release"),
    ));
    // 服务端读到完整正文 ⇒ 请求已在途，磁盘上对象已 checkpoint 为 sending。
    wait_for("首个在途请求", || server.complete() >= 1).await;
    let meta = wait_for_object(&store, "sending 对象", |meta| {
        meta.state == SpoolState::Sending && meta.attempts >= 1
    })
    .await;
    let wire = complete_requests(&server)[0].body.clone();
    assert_eq!(
        read_object_body(&store, meta.id),
        wire,
        "磁盘 spool 正文必须与线包正文逐字节相同"
    );

    // 真实崩溃：确认从未送达（连接被停住），对象只能靠恢复补发。
    child.kill_and_wait();
    let after = store.inspect(meta.id).expect("崩溃后仍能读元数据");
    assert_eq!(after.state, SpoolState::Sending, "在途状态必须原样留在盘上");
    assert_eq!(after.expires_at_ms, meta.expires_at_ms);
    assert_eq!(read_object_body(&store, meta.id), wire, "崩溃不得改写正文");

    // 新 owner 补发：同一份字节，允许重复，不允许丢失或改写。
    server.release();
    let batcher = batcher(Arc::clone(&store), &server.url, Duration::from_secs(60));
    wait_empty(&store, "补发并清理").await;
    assert_eq!(batcher.stats().recovered_events, EVENT_COUNT);
    let all = complete_requests(&server);
    assert!(all.len() >= 2, "补发必须真实发生");
    assert!(
        all.iter().all(|request| request.body == wire),
        "补发必须与在途正文逐字节相同（SHA 相同）"
    );
    assert_eq!(sha256(&all[1].body), sha256(&wire));
    assert_eq!(
        batcher.shutdown().await.expect("shutdown"),
        ShutdownReport::Complete
    );
}

/// 契约 §5.2「writing」：tmp 半写残留不可见、启动即清扫，绝不被当成可发送对象。
#[tokio::test]
async fn half_written_residue_is_never_sent() {
    const RESIDUE: &str = "00112233445566778899aabbccddeeff";
    let dir = tempfile::TempDir::new().expect("temp dir");
    let server = Server::start(Policy::Respond);
    // 第一次 open 只为按适配器真实布局铺出部署目录（不手写 route 摘要）。
    drop(spool_at(dir.path(), &server.url));
    let tmp = route_dir(dir.path()).join("tmp");
    let part = tmp.join(format!("{RESIDUE}.part"));
    let lock = tmp.join(format!("{RESIDUE}.lock"));
    fs::write(&part, b"half written object body").expect("part residue");
    fs::write(&lock, b"").expect("lock residue");
    assert!(part.exists() && lock.exists(), "残留必须先真实存在");

    // 重启：启动清扫回收无主残留，半写正文永远不会进入可见集合。
    let store = spool_at(dir.path(), &server.url);
    assert!(!part.exists(), "无主半写残留必须被启动清扫");
    assert!(!lock.exists(), "残留锁必须一并清扫");
    let batcher = batcher(Arc::clone(&store), &server.url, Duration::from_secs(60));
    assert_eq!(
        batcher.shutdown().await.expect("shutdown"),
        ShutdownReport::Complete
    );
    assert_eq!(server.complete(), 0, "半写残留绝不能被发送");
    assert_eq!(batcher.stats().recovered_events, 0);
    assert!(store.list(None, 64).expect("list").entries.is_empty());
    assert_eq!(
        store.usage().expect("usage"),
        SpoolUsage {
            reserved_bytes: 0,
            stored_bytes: 0,
            objects: 0,
        },
        "清扫后配额账本必须归零"
    );
}

/// 契约 §5.2「retry_wait / TTL 先到」：`retry_wait` 超过原 TTL 后按终态清理，不发送；
/// TTL 从首次接受时间起算，重试与重启都不延寿（本用例自然耗时数秒）。
#[tokio::test]
async fn expired_retry_wait_terminates_without_send() {
    const TTL_MS: u64 = 2_500;
    let dir = tempfile::TempDir::new().expect("temp dir");
    let server = Server::start(Policy::Respond);
    server.set_healthy(false);
    let store = spool_at(dir.path(), &server.url);
    let child = spawn_child(ChildSpec::publish(
        dir.path(),
        &server.url,
        Duration::from_millis(TTL_MS),
        dir.path().join("child.release"),
    ));
    wait_for("子进程首个在途尝试", || server.complete() >= 1).await;
    let meta = wait_for_object(&store, "子进程持有的对象", |meta| {
        matches!(meta.state, SpoolState::Sending | SpoolState::RetryWait) && meta.attempts >= 1
    })
    .await;
    assert_eq!(
        meta.expires_at_ms - meta.accepted_at_ms,
        TTL_MS as i64,
        "TTL 从首次接受时间起算"
    );
    child.kill_and_wait();
    let remaining = meta.expires_at_ms - wall_ms();
    assert!(
        remaining > 0,
        "必须在原 TTL 内观察到 retry_wait（剩余 {remaining} ms）"
    );

    // 原 TTL 到期后：新 owner 不得发送，只能按终态清理。
    server.set_healthy(true);
    tokio::time::sleep(Duration::from_millis(remaining as u64 + 300)).await;
    let sent_before = complete_requests(&server).len();
    let batcher = batcher(
        Arc::clone(&store),
        &server.url,
        Duration::from_millis(TTL_MS),
    );
    wait_empty(&store, "超期对象清理").await;
    assert_eq!(
        complete_requests(&server).len(),
        sent_before,
        "超期对象绝不能被发送"
    );
    assert_eq!(
        batcher.stats().expired_events,
        EVENT_COUNT,
        "过期按事件数记账"
    );
    assert_eq!(
        batcher.stats().recovered_events,
        0,
        "超期对象不进入恢复交付"
    );
    assert_eq!(
        batcher.shutdown().await.expect("shutdown"),
        ShutdownReport::Complete
    );
    assert_eq!(
        store.usage().expect("usage").objects,
        0,
        "终态清理后磁盘不得残留对象"
    );
}
