//! `mcpRegistries` 读取辅助（设计 §3.1）。
//!
//! 只读：不写 settings。未配置时提供内置 `peri-market`，显示默认值无需改写用户文件。

use crate::mcp::registry::error::RegistryClientError;
use peri_mcp_core::registry::normalize_registry_base_url;
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};

/// 内置官方源别名（非默认；CLI 的 official 短查询规则仍依赖）。
pub const OFFICIAL_ALIAS: &str = "official";

/// 内置官方 Registry 基址（匿名公开目录）。
pub const OFFICIAL_BASE_URL: &str = "https://registry.modelcontextprotocol.io";

/// 目录默认页大小（设计 §3.2 / §3.3）。
pub const DEFAULT_PAGE_LIMIT: u32 = 30;

/// settings 中单项来源配置（`config.mcpRegistries.<alias>`）。
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct McpRegistrySourceConfig {
    pub url: String,
    #[serde(default)]
    pub disabled: bool,
}

/// 规范化后的来源视图：身份是 `base_url`，`alias` 仅人机交互。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedRegistrySource {
    pub alias: String,
    /// 已规范化基址（无尾斜线；保留部署子路径）。
    pub base_url: String,
    pub disabled: bool,
}

impl ResolvedRegistrySource {
    pub fn is_official(&self) -> bool {
        self.alias == OFFICIAL_ALIAS || self.base_url == OFFICIAL_BASE_URL
    }
}

/// 内置默认源（未写入用户文件时的默认视图）。
pub fn builtin_default_source() -> ResolvedRegistrySource {
    ResolvedRegistrySource {
        alias: peri_config::PERI_MARKET_REGISTRY_ALIAS.to_string(),
        base_url: peri_config::PERI_MARKET_REGISTRY_URL.to_string(),
        disabled: false,
    }
}

/// 从 settings JSON 解析来源表。
///
/// 接受整份 settings，或仅 `config` 对象，或直接的 `mcpRegistries` 映射。
/// `mcpRegistries` 缺失或为空时返回内置 `peri-market`。
pub fn resolve_registry_sources(
    settings_or_fragment: &Value,
) -> Result<Vec<ResolvedRegistrySource>, RegistryClientError> {
    let map = extract_registries_map(settings_or_fragment);
    match map {
        None => Ok(vec![builtin_default_source()]),
        Some(obj) if obj.is_empty() => Ok(vec![builtin_default_source()]),
        Some(obj) => resolve_from_map(obj),
    }
}

fn extract_registries_map(value: &Value) -> Option<&serde_json::Map<String, Value>> {
    if let Some(regs) = value.get("mcpRegistries").and_then(|v| v.as_object()) {
        return Some(regs);
    }
    if let Some(regs) = value
        .get("config")
        .and_then(|c| c.get("mcpRegistries"))
        .and_then(|v| v.as_object())
    {
        return Some(regs);
    }
    // 直接传入别名映射：键不是已知顶层字段时，尝试整体当作 mcpRegistries。
    if let Some(obj) = value.as_object() {
        if !obj.contains_key("config")
            && !obj.contains_key("mcpServers")
            && !obj.contains_key("mcpRegistries")
            && obj.values().all(|v| {
                v.get("url").and_then(|u| u.as_str()).is_some() || v.as_str().is_some()
            })
        {
            return Some(obj);
        }
    }
    None
}

fn resolve_from_map(
    obj: &serde_json::Map<String, Value>,
) -> Result<Vec<ResolvedRegistrySource>, RegistryClientError> {
    let mut by_base: BTreeMap<String, ResolvedRegistrySource> = BTreeMap::new();
    // 保留首次别名顺序：同一基址去重时保留先出现的别名，合并 disabled（任一禁用则禁用）。
    let mut order: Vec<String> = Vec::new();

    for (alias_raw, entry) in obj {
        let alias = normalize_alias(alias_raw);
        if alias.is_empty() {
            continue;
        }
        let cfg = parse_source_entry(entry)?;
        let base_url = normalize_registry_base_url(&cfg.url)?;
        ensure_source_transport_policy(&base_url)?;

        if let Some(existing) = by_base.get_mut(&base_url) {
            existing.disabled |= cfg.disabled;
            continue;
        }
        order.push(base_url.clone());
        by_base.insert(
            base_url.clone(),
            ResolvedRegistrySource {
                alias,
                base_url,
                disabled: cfg.disabled,
            },
        );
    }

    if by_base.is_empty() {
        return Ok(vec![builtin_default_source()]);
    }

    Ok(order
        .into_iter()
        .filter_map(|base| by_base.remove(&base))
        .collect())
}

fn parse_source_entry(entry: &Value) -> Result<McpRegistrySourceConfig, RegistryClientError> {
    if let Some(url) = entry.as_str() {
        return Ok(McpRegistrySourceConfig {
            url: url.to_string(),
            disabled: false,
        });
    }
    serde_json::from_value(entry.clone()).map_err(|e| {
        RegistryClientError::InvalidJson(format!("mcpRegistries entry: {e}"))
    })
}

/// 别名规范化：去首尾空白；空别名丢弃。
pub fn normalize_alias(raw: &str) -> String {
    raw.trim().to_string()
}

/// 仅返回未禁用来源。全部禁用时返回空 Vec（Installed / Doctor 仍可用）。
pub fn enabled_sources(sources: &[ResolvedRegistrySource]) -> Vec<&ResolvedRegistrySource> {
    sources.iter().filter(|s| !s.disabled).collect()
}

pub fn find_source_by_alias<'a>(
    sources: &'a [ResolvedRegistrySource],
    alias: &str,
) -> Option<&'a ResolvedRegistrySource> {
    let needle = normalize_alias(alias);
    sources.iter().find(|s| s.alias == needle)
}

pub fn find_source_by_base_url<'a>(
    sources: &'a [ResolvedRegistrySource],
    base_url: &str,
) -> Option<&'a ResolvedRegistrySource> {
    let Ok(normalized) = normalize_registry_base_url(base_url) else {
        return None;
    };
    sources.iter().find(|s| s.base_url == normalized)
}

/// 公开源要求 HTTPS；回环地址允许 HTTP（本地 mock / 内网明确选择）。
pub fn ensure_source_transport_policy(base_url: &str) -> Result<(), RegistryClientError> {
    let parsed = url::Url::parse(base_url).map_err(|e| {
        RegistryClientError::Url(peri_mcp_core::registry::RegistryUrlError::Parse(
            e.to_string(),
        ))
    })?;
    match parsed.scheme() {
        "https" => Ok(()),
        "http" if is_loopback_url_host(parsed.host()) => Ok(()),
        other => Err(RegistryClientError::InsecurePublicSource {
            scheme: other.to_string(),
        }),
    }
}

/// 仅真回环：`localhost`、`127.0.0.0/8`、精确 `::1`。
/// 用 typed `url::Host`，禁止 `[fe80::1]` / `[2001:db8::1]` 等含 `::1` 子串的伪匹配。
fn is_loopback_url_host(host: Option<url::Host<&str>>) -> bool {
    match host {
        Some(url::Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(addr)) => addr.is_loopback(),
        Some(url::Host::Ipv6(addr)) => addr.is_loopback(),
        None => false,
    }
}

/// 选择默认查询源：第一个未禁用源；无启用源时 `None`。
pub fn default_browse_source(
    sources: &[ResolvedRegistrySource],
) -> Option<&ResolvedRegistrySource> {
    enabled_sources(sources).into_iter().next()
}

/// 检测重复游标（翻页异常终止条件，设计 §3.3）。
pub fn detect_repeated_cursor(seen: &HashSet<String>, cursor: &str) -> bool {
    !cursor.is_empty() && seen.contains(cursor)
}

#[cfg(test)]
mod sources_test {
    use super::*;
    use serde_json::json;

    #[test]
    fn unset_yields_builtin_peri_market_default() {
        let sources = resolve_registry_sources(&json!({})).unwrap();
        assert_eq!(sources, vec![builtin_default_source()]);
        assert_eq!(sources[0].alias, peri_config::PERI_MARKET_REGISTRY_ALIAS);
        assert_eq!(sources[0].base_url, peri_config::PERI_MARKET_REGISTRY_URL);
    }

    #[test]
    fn explicit_disabled_official_kept() {
        let sources = resolve_registry_sources(&json!({
            "config": {
                "mcpRegistries": {
                    "official": {
                        "url": "https://registry.modelcontextprotocol.io",
                        "disabled": true
                    }
                }
            }
        }))
        .unwrap();
        assert_eq!(sources.len(), 1);
        assert!(sources[0].disabled);
        assert!(enabled_sources(&sources).is_empty());
    }

    #[test]
    fn normalizes_alias_and_dedupes_same_base() {
        let sources = resolve_registry_sources(&json!({
            "mcpRegistries": {
                " Team ": {
                    "url": "https://registry.example.org/catalog/",
                    "disabled": false
                },
                "team-dup": {
                    "url": "https://registry.example.org/catalog",
                    "disabled": true
                }
            }
        }))
        .unwrap();
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].alias, "Team");
        assert_eq!(sources[0].base_url, "https://registry.example.org/catalog");
        assert!(sources[0].disabled, "任一重复基址禁用则合并为禁用");
    }

    #[test]
    fn rejects_public_http() {
        let err = resolve_registry_sources(&json!({
            "mcpRegistries": {
                "bad": { "url": "http://registry.example.org" }
            }
        }))
        .unwrap_err();
        assert!(matches!(
            err,
            RegistryClientError::InsecurePublicSource { .. }
        ));
    }

    #[test]
    fn allows_loopback_http() {
        let sources = resolve_registry_sources(&json!({
            "mcpRegistries": {
                "local": { "url": "http://127.0.0.1:9/catalog" }
            }
        }))
        .unwrap();
        assert_eq!(sources[0].base_url, "http://127.0.0.1:9/catalog");

        // 精确 IPv6 回环与 127/8 也允许。
        for url in ["http://[::1]:9/catalog", "http://127.1.2.3:9/catalog"] {
            ensure_source_transport_policy(url).unwrap_or_else(|e| panic!("{url}: {e}"));
        }
    }

    #[test]
    fn rejects_non_loopback_ipv6_http_even_when_address_contains_colon_one() {
        // 旧实现用 `contains("::1")`，会把这些误判为回环。
        for url in [
            "http://[2606:4700:4700::1111]/catalog",
            "http://[2001:db8::1]/catalog",
            "http://[fe80::1]/catalog",
        ] {
            let err = ensure_source_transport_policy(url).expect_err(url);
            assert!(
                matches!(err, RegistryClientError::InsecurePublicSource { .. }),
                "{url} → {err:?}"
            );
        }
    }
}
