//! MCP Registry 匿名 HTTP 客户端（设计 §3.2 / §11）。
//!
//! 只做 GET + JSON 解析。浏览路径不调用 convert、不写 settings。
//! 迟到响应的丢弃由调用方按 `request_id` 完成。

use crate::mcp::registry::error::RegistryClientError;
use crate::mcp::registry::sources::{
    ensure_source_transport_policy, DEFAULT_PAGE_LIMIT, OFFICIAL_BASE_URL,
};
use peri_mcp_core::registry::{
    exact_version_path, latest_version_path, list_servers_page_path, list_servers_path,
    normalize_registry_base_url, search_servers_path, versions_path, RegistryListResponse,
    RegistryServerDetail,
};
use reqwest::header::{HeaderMap, HeaderValue, RETRY_AFTER, USER_AGENT};
use reqwest::StatusCode;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// 单次请求总超时。目录浏览应快速失败，避免 UI 挂起。
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

/// 建连超时：短于总超时，区分 DNS/TLS 卡住与慢响应。
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// 响应体上限（2 MiB）。§11：限制不可信目录内容体积，避免内存膨胀。
pub const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;

/// 截断错误 body 预览，避免把大段不可信内容塞进错误/日志。
const ERROR_BODY_PREVIEW_BYTES: usize = 512;

/// 单调请求代次，供调用方丢弃过期查询结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RegistryRequestId(u64);

impl RegistryRequestId {
    pub fn raw(self) -> u64 {
        self.0
    }
}

#[derive(Debug, Clone)]
pub struct RegistryListResult {
    pub request_id: RegistryRequestId,
    pub response: RegistryListResponse,
}

#[derive(Debug, Clone)]
pub struct RegistryDetailResult {
    pub request_id: RegistryRequestId,
    pub response: RegistryServerDetail,
}

/// 对单一规范化基址的匿名 Registry 客户端。
pub struct RegistryClient {
    http: reqwest::Client,
    base_url: String,
    generation: AtomicU64,
}

impl RegistryClient {
    /// 使用官方默认基址。
    pub fn official() -> Result<Self, RegistryClientError> {
        Self::new(OFFICIAL_BASE_URL)
    }

    /// 按基址构造；应用超时、禁用重定向跟随，且不附加任何凭据头。
    pub fn new(base_url: &str) -> Result<Self, RegistryClientError> {
        let http = build_default_http_client()?;
        Self::with_http_client(base_url, http)
    }

    /// 注入已构建的 `reqwest::Client`（测试 mock / 自定义策略）。
    pub fn with_http_client(
        base_url: &str,
        http: reqwest::Client,
    ) -> Result<Self, RegistryClientError> {
        let base_url = normalize_registry_base_url(base_url)?;
        ensure_source_transport_policy(&base_url)?;
        Ok(Self {
            http,
            base_url,
            generation: AtomicU64::new(1),
        })
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// 首屏：`/v0.1/servers?version=latest&limit=N`。
    pub async fn list_latest(
        &self,
        limit: Option<u32>,
    ) -> Result<RegistryListResult, RegistryClientError> {
        let limit = limit.unwrap_or(DEFAULT_PAGE_LIMIT);
        let path = list_servers_path(limit);
        self.get_list(&path).await
    }

    /// 搜索。空输入（去空白后）回退为 `list_latest`。
    pub async fn search(
        &self,
        query: &str,
        limit: Option<u32>,
    ) -> Result<RegistryListResult, RegistryClientError> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return self.list_latest(limit).await;
        }
        let limit = limit.unwrap_or(DEFAULT_PAGE_LIMIT);
        let path = search_servers_path(trimmed, limit);
        self.get_list(&path).await
    }

    /// 翻页：保留过滤条件并附加 `cursor`。
    pub async fn next_page(
        &self,
        search: Option<&str>,
        limit: Option<u32>,
        cursor: &str,
    ) -> Result<RegistryListResult, RegistryClientError> {
        let limit = limit.unwrap_or(DEFAULT_PAGE_LIMIT);
        let search = search.map(str::trim).filter(|s| !s.is_empty());
        let path = list_servers_page_path(search, limit, cursor);
        self.get_list(&path).await
    }

    /// 历史版本列表（同形 `servers[]`）。
    pub async fn versions(&self, name: &str) -> Result<RegistryListResult, RegistryClientError> {
        let path = versions_path(name);
        self.get_list(&path).await
    }

    /// `/versions/latest` 详情。
    pub async fn latest_detail(
        &self,
        name: &str,
    ) -> Result<RegistryDetailResult, RegistryClientError> {
        let path = latest_version_path(name);
        self.get_detail(&path).await
    }

    /// `/versions/{version}` 精确详情。
    pub async fn exact_detail(
        &self,
        name: &str,
        version: &str,
    ) -> Result<RegistryDetailResult, RegistryClientError> {
        let path = exact_version_path(name, version);
        self.get_detail(&path).await
    }

    fn next_request_id(&self) -> RegistryRequestId {
        RegistryRequestId(self.generation.fetch_add(1, Ordering::Relaxed))
    }

    async fn get_list(&self, path: &str) -> Result<RegistryListResult, RegistryClientError> {
        let request_id = self.next_request_id();
        let body = self.get_bytes(path).await?;
        let response: RegistryListResponse = serde_json::from_slice(&body)
            .map_err(|e| RegistryClientError::InvalidJson(e.to_string()))?;
        Ok(RegistryListResult {
            request_id,
            response,
        })
    }

    async fn get_detail(&self, path: &str) -> Result<RegistryDetailResult, RegistryClientError> {
        let request_id = self.next_request_id();
        let body = self.get_bytes(path).await?;
        let response: RegistryServerDetail = serde_json::from_slice(&body)
            .map_err(|e| RegistryClientError::InvalidJson(e.to_string()))?;
        Ok(RegistryDetailResult {
            request_id,
            response,
        })
    }

    async fn get_bytes(&self, path: &str) -> Result<Vec<u8>, RegistryClientError> {
        let url = format!("{}{path}", self.base_url);
        let mut response = self
            .http
            .get(&url)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await
            .map_err(map_reqwest_error)?;

        let status = response.status();
        let retry_after = parse_retry_after(response.headers());

        // 有 Content-Length 时先拒绝，避免为不可信响应建立读取循环。
        if let Some(len) = response.content_length() {
            if len as usize > MAX_RESPONSE_BYTES {
                return Err(response_too_large());
            }
        }

        // 分块读取：无 Content-Length（chunked / 连接关闭定界）的响应也必须在
        // 累计超限时立即停止，而不是先把整个 body 收进内存再判断（§11）。
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(map_reqwest_error)? {
            if bytes.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
                return Err(response_too_large());
            }
            bytes.extend_from_slice(&chunk);
        }

        if status.is_success() {
            return Ok(bytes);
        }

        let body_preview = truncate_body_preview(&bytes);
        Err(map_http_status(status, body_preview, retry_after))
    }
}

fn response_too_large() -> RegistryClientError {
    RegistryClientError::ResponseTooLarge {
        limit: MAX_RESPONSE_BYTES,
    }
}

fn build_default_http_client() -> Result<reqwest::Client, RegistryClientError> {
    let mut headers = HeaderMap::new();
    headers.insert(
        USER_AGENT,
        HeaderValue::from_static("peri-mcp-registry/0.1"),
    );
    // Accept 也在每次请求设置；默认头保证匿名 JSON 读取面一致。
    headers.insert(
        reqwest::header::ACCEPT,
        HeaderValue::from_static("application/json"),
    );

    // 与其它 Peri 出站客户端一致：不跟随重定向。基址已通过
    // `ensure_source_transport_policy`（HTTPS / 回环 HTTP）；跟随 30x 会绕过该策略
    //（例如 HTTPS → 非回环 http，含链路本地 / metadata）。
    reqwest::Client::builder()
        .default_headers(headers)
        .timeout(REQUEST_TIMEOUT)
        .connect_timeout(CONNECT_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| RegistryClientError::Transport(e.to_string()))
}

fn map_reqwest_error(err: reqwest::Error) -> RegistryClientError {
    if err.is_timeout() {
        return RegistryClientError::Timeout;
    }
    if err.is_redirect() {
        return RegistryClientError::RedirectLimit;
    }
    let msg = err.to_string();
    let lower = msg.to_ascii_lowercase();
    if lower.contains("tls")
        || lower.contains("certificate")
        || lower.contains("handshake")
        || lower.contains("ssl")
    {
        return RegistryClientError::Tls(msg);
    }
    RegistryClientError::Transport(msg)
}

fn map_http_status(
    status: StatusCode,
    body: String,
    retry_after: Option<Duration>,
) -> RegistryClientError {
    let code = status.as_u16();
    match code {
        400 => RegistryClientError::BadRequest { status: code, body },
        401 => RegistryClientError::Unauthorized { status: code, body },
        403 => RegistryClientError::Forbidden { status: code, body },
        404 => RegistryClientError::NotFound { status: code, body },
        422 => RegistryClientError::Unprocessable { status: code, body },
        429 => RegistryClientError::RateLimited { retry_after, body },
        500..=599 => RegistryClientError::Server { status: code, body },
        _ => RegistryClientError::UnexpectedStatus { status: code, body },
    }
}

fn truncate_body_preview(bytes: &[u8]) -> String {
    let end = bytes.len().min(ERROR_BODY_PREVIEW_BYTES);
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

/// 解析 `Retry-After`：整秒或 HTTP-date；失败则 `None`。
pub fn parse_retry_after(headers: &HeaderMap) -> Option<Duration> {
    let value = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
    if let Ok(secs) = value.parse::<u64>() {
        return Some(Duration::from_secs(secs));
    }
    // HTTP-date → 相对延迟；解析失败则忽略（仍报告 429）。
    if let Ok(http_date) = httpdate_to_system_time(value) {
        let now = SystemTime::now();
        return http_date.duration_since(now).ok().or(Some(Duration::ZERO));
    }
    None
}

fn httpdate_to_system_time(value: &str) -> Result<SystemTime, ()> {
    // reqwest / hyper 不保证暴露 httpdate；用简化 IMF-fix 解析常见形式。
    // 格式：`Sun, 06 Nov 1994 08:49:37 GMT`
    let parts: Vec<&str> = value.split_whitespace().collect();
    if parts.len() != 6 {
        return Err(());
    }
    let day: u32 = parts[1].parse().map_err(|_| ())?;
    let month = match parts[2] {
        "Jan" => 1,
        "Feb" => 2,
        "Mar" => 3,
        "Apr" => 4,
        "May" => 5,
        "Jun" => 6,
        "Jul" => 7,
        "Aug" => 8,
        "Sep" => 9,
        "Oct" => 10,
        "Nov" => 11,
        "Dec" => 12,
        _ => return Err(()),
    };
    let year: i32 = parts[3].parse().map_err(|_| ())?;
    let time: Vec<&str> = parts[4].split(':').collect();
    if time.len() != 3 || parts[5] != "GMT" {
        return Err(());
    }
    let hour: u32 = time[0].parse().map_err(|_| ())?;
    let min: u32 = time[1].parse().map_err(|_| ())?;
    let sec: u32 = time[2].parse().map_err(|_| ())?;

    // 转为 Unix 秒：使用 chrono 不引入新依赖；手工换算对 Retry-After 足够。
    let days = days_from_civil(year, month, day)?;
    let secs =
        i64::from(days) * 86400 + i64::from(hour) * 3600 + i64::from(min) * 60 + i64::from(sec);
    if secs < 0 {
        return Err(());
    }
    UNIX_EPOCH
        .checked_add(Duration::from_secs(secs as u64))
        .ok_or(())
}

/// Howard Hinnant civil → days since 1970-01-01（UTC）。
fn days_from_civil(year: i32, month: u32, day: u32) -> Result<i32, ()> {
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return Err(());
    }
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u32;
    let m = month as i32;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + day as i32 - 1;
    let doe = yoe as i32 * 365 + yoe as i32 / 4 - yoe as i32 / 100 + doy;
    Ok(era * 146097 + doe - 719468)
}
