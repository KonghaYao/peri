//! MCP Registry 纯解析与转换（无 HTTP 客户端）。
//!
//! 权威：Phase 1 设计 §§3–5。本模块只做基址规范化、请求路径构造、
//! `/v0.1` JSON DTO、生命周期读取，以及 ServerDetail → 安装计划的纯转换。

mod convert;
mod lifecycle;
mod paths;
mod types;
mod url;

pub use convert::{
    convert_server_detail, ensure_argv_safe, is_exact_npm_version, is_valid_npm_package_name,
    normalize_npm_registry_url, normalize_streamable_http_url, suggested_instance_name,
    CandidateKind, CandidateRejection, ConvertError, InstallPlan,
};
pub use lifecycle::{
    official_meta, parse_lifecycle_status, RegistryLifecycleStatus, OFFICIAL_META_KEY,
};
pub use paths::{
    encode_path_segment, exact_version_path, latest_version_path, list_servers_page_path,
    list_servers_path, search_servers_path, versions_path, API_VERSION_SEGMENT,
};
pub use types::{
    PackageTransport, RegistryEnvironmentVariable, RegistryHeader, RegistryListMetadata,
    RegistryListResponse, RegistryOfficialMeta, RegistryPackage, RegistryRemote,
    RegistryServerDetail, RegistryServerJson, RegistryServerListItem, RegistryVariableDecl,
};
pub use url::{normalize_registry_base_url, RegistryUrlError};

#[cfg(test)]
mod convert_test;
#[cfg(test)]
mod paths_test;
#[cfg(test)]
mod types_test;
#[cfg(test)]
mod url_test;
