//! Market 页签状态：来源、搜索、分页、详情与安装预览。
//!
//! 切换离开 Market 时保留查询与滚动；仅在首次进入或显式刷新时联网。

use crate::application::operations::{CompletionGate, OperationScope, OperationTicket};
use peri_middlewares::mcp::{
    InstallPlan, RegistryLifecycleStatus, RegistryServerDetail, RegistryServerListItem,
};
use peri_tui_components::textarea::TextAreaState;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MarketFetchStatus {
    Idle,
    Loading,
    Offline(String),
    RateLimited { retry_after: Option<String> },
    Error(String),
}

impl Default for MarketFetchStatus {
    fn default() -> Self {
        Self::Idle
    }
}

#[derive(Debug, Clone)]
pub(crate) struct MarketListItem {
    pub name: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub version: String,
    pub status: Option<String>,
    pub installed_local: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct MarketDetail {
    pub name: String,
    pub version: String,
    pub description: Option<String>,
    pub status: Option<String>,
    #[allow(dead_code)]
    pub detail: RegistryServerDetail,
    pub plan: Result<InstallPlan, String>,
    pub not_installable: Option<String>,
    pub already_installed_as: Option<String>,
    pub local_name: String,
    pub action: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MarketDetailAction {
    Install,
    Back,
}

impl MarketDetailAction {
    pub const ALL: [Self; 2] = [Self::Install, Self::Back];

    pub fn label(self) -> String {
        match self {
            Self::Install => crate::i18n::tr("panel-mcp-market-install"),
            Self::Back => crate::i18n::tr("panel-mcp-detail-btn-back"),
        }
    }
}

pub(crate) struct MarketState {
    pub source_alias: String,
    pub source_url: String,
    pub source_index: usize,
    pub sources: Vec<(String, String, bool)>,
    pub editor: TextAreaState,
    pub search_focused: bool,
    pub status: MarketFetchStatus,
    pub items: Vec<MarketListItem>,
    pub selected: usize,
    pub scroll_offset: u16,
    pub next_cursor: Option<String>,
    pub query: String,
    pub detail: Option<MarketDetail>,
    pub fetched_once: bool,
    pub submitting: bool,
    pub feedback: Option<String>,
    gate: CompletionGate,
}

impl Default for MarketState {
    fn default() -> Self {
        Self {
            source_alias: peri_config::OFFICIAL_MCP_REGISTRY_ALIAS.to_string(),
            source_url: peri_config::OFFICIAL_MCP_REGISTRY_URL.to_string(),
            source_index: 0,
            sources: Vec::new(),
            editor: TextAreaState::default(),
            search_focused: false,
            status: MarketFetchStatus::Idle,
            items: Vec::new(),
            selected: 0,
            scroll_offset: 0,
            next_cursor: None,
            query: String::new(),
            detail: None,
            fetched_once: false,
            submitting: false,
            feedback: None,
            gate: CompletionGate::default(),
        }
    }
}

impl MarketState {
    pub fn reset_session(&mut self, scope: OperationScope) {
        if self.gate.reset_scope(scope) {
            self.status = MarketFetchStatus::Idle;
            self.detail = None;
            self.submitting = false;
        }
    }

    pub fn ensure_sources(&mut self) {
        if !self.sources.is_empty() {
            return;
        }
        let configured = crate::kit::atoms::PERI_CONFIG_HANDLE
            .get()
            .map(|handle| handle.read().config.mcp_registries.clone())
            .unwrap_or_default();
        let effective = peri_config::effective_mcp_registries(&configured);
        self.sources = effective
            .into_iter()
            .map(|(alias, entry)| (alias, entry.url, entry.disabled))
            .collect();
        if self.sources.is_empty() {
            self.sources.push((
                peri_config::OFFICIAL_MCP_REGISTRY_ALIAS.to_string(),
                peri_config::OFFICIAL_MCP_REGISTRY_URL.to_string(),
                false,
            ));
        }
        self.select_source(self.source_index.min(self.sources.len().saturating_sub(1)));
    }

    pub fn select_source(&mut self, index: usize) {
        if self.sources.is_empty() {
            return;
        }
        let index = index.min(self.sources.len() - 1);
        self.source_index = index;
        let (alias, url, disabled) = &self.sources[index];
        self.source_alias = alias.clone();
        self.source_url = url.clone();
        self.gate.cancel();
        self.items.clear();
        self.next_cursor = None;
        self.selected = 0;
        self.scroll_offset = 0;
        self.detail = None;
        self.fetched_once = false;
        self.status = if *disabled {
            MarketFetchStatus::Error(crate::i18n::tr("panel-mcp-market-source-disabled"))
        } else {
            MarketFetchStatus::Idle
        };
    }

    pub fn begin_fetch(&mut self, scope: OperationScope) -> Option<OperationTicket> {
        if matches!(self.status, MarketFetchStatus::Loading) && self.gate.scope_matches(&scope) {
            return None;
        }
        if !self.gate.scope_matches(&scope) {
            self.reset_session(scope.clone());
        }
        self.status = MarketFetchStatus::Loading;
        self.feedback = None;
        Some(self.gate.begin(scope))
    }

    pub fn complete_list(
        &mut self,
        ticket: &OperationTicket,
        result: Result<(Vec<MarketListItem>, Option<String>), MarketFetchStatus>,
        append: bool,
    ) -> bool {
        if !self.gate.accept(ticket) {
            return false;
        }
        self.fetched_once = true;
        match result {
            Ok((items, next)) => {
                if append {
                    self.items.extend(items);
                } else {
                    self.items = items;
                    self.selected = 0;
                    self.scroll_offset = 0;
                }
                self.next_cursor = next;
                self.status = MarketFetchStatus::Idle;
            }
            Err(status) => {
                if !append {
                    self.items.clear();
                }
                self.status = status;
            }
        }
        true
    }

    /// 详情请求结束 Loading，不改动列表内容。
    pub fn finish_loading(&mut self, ticket: &OperationTicket) -> bool {
        if !self.gate.accept(ticket) {
            return false;
        }
        self.status = MarketFetchStatus::Idle;
        true
    }

    pub fn open_detail(&mut self, detail: MarketDetail) {
        self.detail = Some(detail);
        self.search_focused = false;
    }

    pub fn close_detail(&mut self) {
        self.detail = None;
    }

    pub fn from_list_item(item: &RegistryServerListItem) -> MarketListItem {
        let status = item
            .meta
            .as_ref()
            .and_then(|meta| meta.get("io.modelcontextprotocol.registry/official"))
            .and_then(|official| official.get("status"))
            .and_then(|value| value.as_str())
            .map(str::to_string);
        MarketListItem {
            name: item.server.name.clone(),
            title: item.server.title.clone(),
            description: item.server.description.clone(),
            version: item.server.version.clone(),
            status,
            installed_local: None,
        }
    }

    pub fn mark_installed(items: &mut [MarketListItem], installed: &[(String, String, String)]) {
        for item in items.iter_mut() {
            item.installed_local = installed
                .iter()
                .find(|(_, registry_name, _)| registry_name == &item.name)
                .map(|(local, _, _)| local.clone());
        }
    }

    pub fn lifecycle_label(lifecycle: &RegistryLifecycleStatus) -> String {
        lifecycle.as_str().to_string()
    }
}
