//! 文件桥写入面（S5）：`POST /v1/sandboxes/{id}/files`。
//!
//! 闸门顺序逐条对齐 Bun `swarm/server.ts::createFile` 与 `swarm/files.ts`：
//!
//! 1. 声明的 `content-length` > 12 MiB → 413 `file_too_large`，**不读 body**；
//! 2. 读取前先取全局准入（无/非法 `content-length` 按 12 MiB 计费），满 → 503
//!    `write_queue_full`；lease 覆盖 body 读取到提交完成；
//! 3. body 手动读取（超出 12 MiB 即 413）、JSON 解析与形状校验；
//! 4. 逻辑路径校验 → base64 严格校验与 8 MiB 解码上限（纯计算，无 I/O）；
//! 5. 持有 workspace 写 lease（删除屏障）复检绑定：close 先赢 → 404；然后按
//!    `sandboxId\0<logical path>` 串行、在阻塞线程里做锚定原子写；
//! 6. 成功响应 `{file:{path,sizeBytes}}`。
//!
//! 超时是进程内 deadline：`write_outcome_unknown` 只有在阻塞写真正放弃后才返回，
//! 因此 lease、目标锁与准入槽都不会与仍可能落盘的系统调用脱钩。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::extract::{OriginalUri, Request, State};
use axum::http::{header, HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use futures::StreamExt;
use serde::Serialize;
use serde_json::Value;

use crate::admin::{self, AdminState};
use crate::errors::{ErrorCode, SwarmError};
use crate::lifecycle::Manager;

use super::bridge::{FileBridge, TargetGuard, WriteAdmission};
use super::confined;
use super::list::FileEntry;
use super::path::{self, logical_path};
use super::{assert_managed_workspace, decode_files_id, MAX_FILE_BYTES, MAX_FILE_REQUEST_BYTES};

/// 一次写的进程内 deadline（Bun `CONFINED_WRITE_TIMEOUT_MS`）。
const WRITE_TIMEOUT: Duration = Duration::from_secs(15);

const SANDBOX_NOT_RUNNING: &str = "sandbox is not running.";
const BODY_NOT_JSON: &str = "request body must be JSON.";
const BODY_NOT_OBJECT: &str = "request body must be a JSON object.";
const BODY_NOT_STRINGS: &str = "path and data must be strings.";
const INVALID_BASE64: &str = "data must be standard base64.";
const COMMIT_TASK_FAILED: &str = "the confined workspace write task did not finish.";

/// 测试注入的观察点；生产路径使用 [`WriteHooks::default`]（全为 `None`）。
///
/// `before_commit` 在临时文件写好、第二次目录复核之前运行；`after_commit` 在
/// `rename` 提交之后、提交后复核之前运行。
#[derive(Default)]
pub(crate) struct WriteHooks {
    pub(crate) before_commit: Option<Box<dyn FnOnce() + Send>>,
    pub(crate) after_commit: Option<Box<dyn FnOnce() + Send>>,
}

/// 写入参数；测试可缩短 deadline 或注入观察点。
pub(crate) struct WriteOptions {
    pub(crate) timeout: Duration,
    pub(crate) hooks: WriteHooks,
}

impl Default for WriteOptions {
    fn default() -> Self {
        Self {
            timeout: WRITE_TIMEOUT,
            hooks: WriteHooks::default(),
        }
    }
}

#[derive(Serialize)]
struct FileEnvelope {
    file: FileEntry,
}

fn invalid_request(message: &'static str) -> SwarmError {
    SwarmError::new(ErrorCode::InvalidRequest, message)
}

fn request_too_large() -> SwarmError {
    SwarmError::new(
        ErrorCode::FileTooLarge,
        format!("request body exceeds {MAX_FILE_REQUEST_BYTES} bytes."),
    )
}

/// `POST /v1/sandboxes/{id}/files`。
pub(crate) async fn write_file(
    State(state): State<AdminState>,
    OriginalUri(uri): OriginalUri,
    request: Request,
) -> Response {
    match write_file_inner(&state, &uri, request).await {
        Ok(entry) => admin::serialized_response(StatusCode::OK, &FileEnvelope { file: entry }),
        Err(error) => error.into_response(),
    }
}

async fn write_file_inner(
    state: &AdminState,
    uri: &Uri,
    request: Request,
) -> Result<FileEntry, SwarmError> {
    let logical_env_id = decode_files_id(uri)?;
    let declared = declared_body_bytes(request.headers());
    if declared.is_some_and(|bytes| bytes > MAX_FILE_REQUEST_BYTES as u64) {
        // 声明超限时连一个 body chunk 都不读。
        return Err(request_too_large());
    }
    let bridge = state.file_bridge();
    let admission = bridge.admit(declared)?;
    // 准入 lease 的所有权交给写任务：即使本 future 被取消，它也活到阻塞 I/O 返回。
    read_and_write(
        state,
        &bridge,
        &logical_env_id,
        declared,
        request,
        admission,
    )
    .await
}

async fn read_and_write(
    state: &AdminState,
    bridge: &Arc<FileBridge>,
    logical_env_id: &str,
    declared: Option<u64>,
    request: Request,
    admission: WriteAdmission,
) -> Result<FileEntry, SwarmError> {
    let body = read_body(request.into_body(), declared).await?;
    let value: Value = serde_json::from_slice(&body).map_err(|_| invalid_request(BODY_NOT_JSON))?;
    let Some(object) = value.as_object() else {
        return Err(invalid_request(BODY_NOT_OBJECT));
    };
    let (Some(file_path), Some(data)) = (
        object.get("path").and_then(Value::as_str),
        object.get("data").and_then(Value::as_str),
    ) else {
        return Err(invalid_request(BODY_NOT_STRINGS));
    };
    write_workspace_file_admitted(
        &state.manager(),
        bridge,
        logical_env_id,
        file_path,
        data,
        WriteOptions::default(),
        Some(admission),
    )
    .await
}

/// 在删除屏障下写入一个文件；`path`/`data` 的校验先于 sandbox 查找（照 Bun）。
#[cfg(test)]
pub(crate) async fn write_workspace_file(
    manager: &Manager,
    bridge: &Arc<FileBridge>,
    logical_env_id: &str,
    path_value: &str,
    data: &str,
    options: WriteOptions,
) -> Result<FileEntry, SwarmError> {
    write_workspace_file_admitted(
        manager,
        bridge,
        logical_env_id,
        path_value,
        data,
        options,
        None,
    )
    .await
}

/// 带准入 lease 的写入；lease 与写 lease/目标锁一起活到阻塞 I/O 真正返回。
///
/// 整个「取写 lease → 复检绑定 → 每目标串行 → 阻塞原子写」在一个 **owned** 任务里
/// 执行。HTTP future 被取消（连接 RST、上层 abort/timeout）只会 detach 该任务的
/// JoinHandle；`WorkspaceLease`/`TargetGuard`/`WriteAdmission` 仍由任务持有，直到
/// `spawn_blocking` 的 I/O 返回，因此 close(delete) 不会在目录下重建工作区，准入槽
/// 也不会提前释放。
pub(crate) async fn write_workspace_file_admitted(
    manager: &Manager,
    bridge: &Arc<FileBridge>,
    logical_env_id: &str,
    path_value: &str,
    data: &str,
    options: WriteOptions,
    admission: Option<WriteAdmission>,
) -> Result<FileEntry, SwarmError> {
    path::validate_workspace_path(path_value, false)?;
    let bytes = decode_file_data(data)?;
    write_workspace_bytes(
        manager,
        bridge,
        logical_env_id,
        path_value,
        bytes,
        options,
        admission,
    )
    .await
}

pub(crate) async fn write_workspace_bytes(
    manager: &Manager,
    bridge: &Arc<FileBridge>,
    logical_env_id: &str,
    path_value: &str,
    bytes: Vec<u8>,
    options: WriteOptions,
    admission: Option<WriteAdmission>,
) -> Result<FileEntry, SwarmError> {
    let segments = path::validate_workspace_path(path_value, false)?;
    let size_bytes = bytes.len() as u64;
    let logical = logical_path(&segments);

    let manager = manager.clone();
    let bridge = Arc::clone(bridge);
    let logical_env_id = logical_env_id.to_owned();
    let WriteOptions { timeout, hooks } = options;
    let task = tokio::spawn(async move {
        // 写持有环境 lease；close 在触碰 instance、目录或绑定前等待它结算。
        let lease = manager.acquire_workspace_write(&logical_env_id).await;
        // 屏障内复检绑定：删除先赢时必须报 404，不能重建工作区目录。
        let description = manager
            .describe(&logical_env_id)
            .await
            .ok_or_else(|| SwarmError::new(ErrorCode::SandboxNotFound, SANDBOX_NOT_RUNNING))?;
        assert_managed_workspace(manager.root(), &description)?;

        let key = format!("{}\u{0}{}", description.sandbox_id, logical);
        let target = bridge.lock_target(&key).await?;

        let mut components = Vec::with_capacity(segments.len() + 2);
        components.push(description.sandbox_id);
        components.push("workspace".to_owned());
        components.extend(segments);
        let root = manager.root().to_path_buf();
        let deadline = Instant::now() + timeout;
        WriteJob {
            root,
            components,
            bytes,
            deadline,
            hooks,
            lease,
            target,
            admission,
        }
        .run()
        .await?;
        Ok::<FileEntry, SwarmError>(FileEntry {
            path: logical,
            size_bytes,
        })
    });
    task.await
        .map_err(|_| SwarmError::new(ErrorCode::InternalError, COMMIT_TASK_FAILED))?
}

/// 一次阻塞原子写及其全部 guard。
///
/// guards 必须在阻塞任务闭包里存活到 I/O 返回；drop 由闭包结束触发。HTTP future
/// 被取消不会提前 drop 它们（任务本身是 detached 的）。
struct WriteJob {
    root: PathBuf,
    components: Vec<String>,
    bytes: Vec<u8>,
    deadline: Instant,
    hooks: WriteHooks,
    lease: crate::lifecycle::WorkspaceLease,
    target: TargetGuard,
    admission: Option<WriteAdmission>,
}

impl WriteJob {
    async fn run(self) -> Result<(), SwarmError> {
        let Self {
            root,
            components,
            bytes,
            deadline,
            hooks,
            lease,
            target,
            admission,
        } = self;
        let written = tokio::task::spawn_blocking(move || {
            // 只在 I/O 真正返回后释放；HTTP future 取消不会提前 drop。
            let _guards = (lease, target, admission);
            confined::write_confined(&root, &components, &bytes, deadline, hooks)
        })
        .await
        .map_err(|_| SwarmError::new(ErrorCode::InternalError, COMMIT_TASK_FAILED))?;
        // 只有阻塞任务真正返回（I/O 已放弃）才把错误交给调用方；调用方随后才释放
        // lease/目标锁/准入槽。
        written
    }
}

/// 声明的 body 大小；缺失或不是十进制安全整数时视为未声明。
fn declared_body_bytes(headers: &HeaderMap) -> Option<u64> {
    /// JS `Number.MAX_SAFE_INTEGER`。
    const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;
    let raw = headers.get(header::CONTENT_LENGTH)?.to_str().ok()?;
    if raw.is_empty() || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let value: u64 = raw.parse().ok()?;
    if value > MAX_SAFE_INTEGER {
        return None;
    }
    Some(value)
}

/// 手动读取 body：声明超限已在准入前拦截，这里再挡住未声明的超大流。
async fn read_body(body: Body, declared: Option<u64>) -> Result<Vec<u8>, SwarmError> {
    let mut stream = body.into_data_stream();
    let mut buffer = Vec::with_capacity(declared.unwrap_or(0) as usize);
    while let Some(chunk) = stream.next().await {
        let chunk: Bytes = chunk.map_err(|_| invalid_request(BODY_NOT_JSON))?;
        if buffer.len().saturating_add(chunk.len()) > MAX_FILE_REQUEST_BYTES {
            return Err(request_too_large());
        }
        buffer.extend_from_slice(&chunk);
    }
    Ok(buffer)
}

/// 严格标准 base64 + 解码后 8 MiB 上限。
///
/// `Buffer.from(value,'base64')` 会静默丢弃非法字符并在缺 padding 处停下，因此
/// 校验不能委托给解码器；解码大小在分配前算出，超限直接 413。
pub(crate) fn decode_file_data(data: &str) -> Result<Vec<u8>, SwarmError> {
    if !is_standard_base64(data) {
        return Err(invalid_request(INVALID_BASE64));
    }
    let padding = if data.ends_with("==") {
        2
    } else if data.ends_with('=') {
        1
    } else {
        0
    };
    let decoded_size = (data.len() / 4) * 3 - padding;
    if decoded_size > MAX_FILE_BYTES {
        return Err(SwarmError::new(
            ErrorCode::FileTooLarge,
            format!("file exceeds {MAX_FILE_BYTES} decoded bytes."),
        ));
    }
    Ok(decode_base64(data, decoded_size))
}

fn is_standard_base64(value: &str) -> bool {
    let bytes = value.as_bytes();
    if !bytes.len().is_multiple_of(4) {
        return false;
    }
    let padding = if value.ends_with("==") {
        2
    } else if value.ends_with('=') {
        1
    } else {
        0
    };
    let data_length = bytes.len() - padding;
    for &byte in &bytes[..data_length] {
        let alphabet = byte.is_ascii_alphanumeric() || byte == b'+' || byte == b'/';
        if !alphabet {
            return false;
        }
    }
    bytes[data_length..].iter().all(|&byte| byte == b'=')
}

fn base64_value(byte: u8) -> u8 {
    match byte {
        b'A'..=b'Z' => byte - b'A',
        b'a'..=b'z' => byte - b'a' + 26,
        b'0'..=b'9' => byte - b'0' + 52,
        b'+' => 62,
        b'/' => 63,
        // 只有尾部 padding 会走到这里，其取值不被使用。
        _ => 0,
    }
}

fn decode_base64(value: &str, decoded_size: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(decoded_size);
    for chunk in value.as_bytes().chunks(4) {
        let first = base64_value(chunk[0]);
        let second = base64_value(chunk[1]);
        out.push((first << 2) | (second >> 4));
        if chunk[2] == b'=' {
            break;
        }
        let third = base64_value(chunk[2]);
        out.push((second << 4) | (third >> 2));
        if chunk[3] == b'=' {
            break;
        }
        let fourth = base64_value(chunk[3]);
        out.push((third << 6) | fourth);
    }
    out
}

#[cfg(all(test, unix))]
#[path = "write_test.rs"]
mod tests;
