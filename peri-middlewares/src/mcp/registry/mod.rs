//! MCP Registry HTTP 客户端（Phase 1 浏览面）。
//!
//! 权威：设计 §3 HTTP 契约、§11 信任边界。
//! 纯路径 / DTO / 转换在 `peri_mcp_core::registry`；本模块只做匿名 GET 与来源读取。

mod client;
mod error;
mod sources;

pub use client::{
    parse_retry_after, RegistryClient, RegistryDetailResult, RegistryListResult, RegistryRequestId,
    CONNECT_TIMEOUT, MAX_REDIRECTS, MAX_RESPONSE_BYTES, REQUEST_TIMEOUT,
};
pub use error::RegistryClientError;
pub use sources::{
    default_browse_source, detect_repeated_cursor, enabled_sources, ensure_source_transport_policy,
    find_source_by_alias, find_source_by_base_url, normalize_alias, official_default_source,
    resolve_registry_sources, McpRegistrySourceConfig, ResolvedRegistrySource, DEFAULT_PAGE_LIMIT,
    OFFICIAL_ALIAS, OFFICIAL_BASE_URL,
};

// 再导出调用方浏览常用的 core DTO / 转换，避免每处再开一条 import 路径。
pub use peri_mcp_core::registry::{
    convert_server_detail, suggested_instance_name, CandidateKind, CandidateRejection,
    ConvertError, InstallPlan, RegistryListMetadata, RegistryListResponse, RegistryServerDetail,
    RegistryServerListItem, RegistryLifecycleStatus,
};

#[cfg(test)]
#[path = "client_test.rs"]
mod client_test;

#[cfg(test)]
#[path = "live_handshake_test.rs"]
mod live_handshake_test;
