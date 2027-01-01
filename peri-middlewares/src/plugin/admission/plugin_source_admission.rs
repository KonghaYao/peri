use super::{loader, HashMap, LoadedPlugin, LoaderError, Path, PluginLoadResult};

/// 插件来源准入（M6）：**唯一闭合位**，必须在读取任何插件来源之前判定。
///
/// 语义：`PluginMiddleware ∈ 冻结/session-local disabled_middlewares` ⇒ 关闭。
/// 关闭时插件 skills / agents / commands / hooks / MCP 与子 Agent 继承面一律
/// 不参与装配（关闭语义要求这些能力不存在，而不是先读进来再藏起来）。
///
/// 本类型是**唯一**入口：装配面不自行拼 `PluginMiddleware` 字面量、不按插件名
/// 过滤、也不在关闭后回退到另一条加载路径（`load_enabled_plugins` 等裸入口不
/// 带策略，只允许测试与不含会话策略的调用点使用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginSourceAdmission {
    Open,
    Closed,
}

impl PluginSourceAdmission {
    /// 从冻结/session-local 的关闭集派生（与链槽装配的跳过判据同一字面量）。
    #[must_use]
    pub fn from_disabled(disabled: &std::collections::HashSet<String>) -> Self {
        if crate::assembly::plugin_face_closed(disabled) {
            Self::Closed
        } else {
            Self::Open
        }
    }

    /// 从 `meta_harness` 配置投影派生（会话准备期在构建 frozen 之前使用；
    /// 与 `build_meta_harness_state` 的 `middleware + false` 规则同源）。
    #[must_use]
    pub fn from_meta_harness(config: Option<&HashMap<String, bool>>) -> Self {
        let closed = config
            .and_then(|map| map.get(crate::assembly::PLUGIN_FACE_CLOSED_KEY))
            .is_some_and(|enabled| !enabled);
        if closed {
            Self::Closed
        } else {
            Self::Open
        }
    }

    #[must_use]
    pub fn is_closed(self) -> bool {
        matches!(self, Self::Closed)
    }

    /// 从已派生的布尔位构造（pool 在装配期一次派生后注入；避免消费点各写判据）。
    #[must_use]
    pub fn from_closed(closed: bool) -> Self {
        if closed {
            Self::Closed
        } else {
            Self::Open
        }
    }

    /// 会话准备（只读）聚合：`Closed` ⇒ `Ok(None)` 且**不读插件目录**
    /// （不产生清单解析副作用，也不留下可被照抄的候选内容）。
    /// 开启时单个插件的清单/配置错误只跳过该插件并记录诊断，其余插件返回。
    pub fn load_aggregated_readonly(
        self,
        plugin_dir_root: &Path,
        cwd: Option<&Path>,
    ) -> Result<Option<PluginLoadResult>, LoaderError> {
        if self.is_closed() {
            return Ok(None);
        }
        loader::load_enabled_plugins_aggregated_readonly(plugin_dir_root, cwd).map(Some)
    }

    /// MCP 合并的插件输入：`Closed` ⇒ 空列表且**不读插件目录**（关闭的会话
    /// 不因插件配置读取而触发解析）；开启时按插件独立校验，非法插件 MCP
    /// 声明只跳过该插件，不连坐其他插件。
    pub fn load_for_mcp(
        self,
        plugin_dir_root: &Path,
        cwd: Option<&Path>,
    ) -> Result<Vec<LoadedPlugin>, LoaderError> {
        if self.is_closed() {
            return Ok(Vec::new());
        }
        loader::load_enabled_plugins_for_mcp(plugin_dir_root, cwd)
    }
}
