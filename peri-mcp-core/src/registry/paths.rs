//! 相对 Registry 基址的 `/v0.1` 请求路径（设计 §3.2）。

use url::form_urlencoded;

/// API 版本路径段（相对基址拼接，不写入基址本身）。
pub const API_VERSION_SEGMENT: &str = "v0.1";

/// `name` / `version` 各占一段，各编码一次：`/` → `%2F`，`+` → `%2B`。
pub fn encode_path_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(byte as char);
            }
            _ => {
                out.push('%');
                out.push(nibble(byte >> 4));
                out.push(nibble(byte & 0x0f));
            }
        }
    }
    out
}

fn nibble(v: u8) -> char {
    b"0123456789ABCDEF"[v as usize] as char
}

fn with_query(path: String, pairs: &[(&str, &str)]) -> String {
    if pairs.is_empty() {
        return path;
    }
    let mut serializer = form_urlencoded::Serializer::new(String::new());
    for (k, v) in pairs {
        serializer.append_pair(k, v);
    }
    format!("{path}?{}", serializer.finish())
}

/// 首屏：`/v0.1/servers?version=latest&limit=N`
pub fn list_servers_path(limit: u32) -> String {
    with_query(
        format!("/{API_VERSION_SEGMENT}/servers"),
        &[
            ("version", "latest"),
            ("limit", &limit.to_string()),
        ],
    )
}

/// 搜索：保留 `version=latest`，附加 `search` 与 `limit`。
pub fn search_servers_path(search: &str, limit: u32) -> String {
    with_query(
        format!("/{API_VERSION_SEGMENT}/servers"),
        &[
            ("version", "latest"),
            ("search", search),
            ("limit", &limit.to_string()),
        ],
    )
}

/// 翻页：保留过滤条件并附加 `cursor`（游标按查询参数编码一次）。
pub fn list_servers_page_path(search: Option<&str>, limit: u32, cursor: &str) -> String {
    let limit_s = limit.to_string();
    let mut pairs: Vec<(&str, &str)> = vec![("version", "latest"), ("limit", limit_s.as_str())];
    if let Some(q) = search {
        pairs.push(("search", q));
    }
    pairs.push(("cursor", cursor));
    with_query(format!("/{API_VERSION_SEGMENT}/servers"), &pairs)
}

/// 历史版本：`/v0.1/servers/{name}/versions`
pub fn versions_path(name: &str) -> String {
    format!(
        "/{API_VERSION_SEGMENT}/servers/{}/versions",
        encode_path_segment(name)
    )
}

/// 最新详情：`/v0.1/servers/{name}/versions/latest`
pub fn latest_version_path(name: &str) -> String {
    format!(
        "/{API_VERSION_SEGMENT}/servers/{}/versions/latest",
        encode_path_segment(name)
    )
}

/// 精确详情：`/v0.1/servers/{name}/versions/{version}`
pub fn exact_version_path(name: &str, version: &str) -> String {
    format!(
        "/{API_VERSION_SEGMENT}/servers/{}/versions/{}",
        encode_path_segment(name),
        encode_path_segment(version)
    )
}
