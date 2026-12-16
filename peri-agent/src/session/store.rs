//! SessionStore — 会话生命周期数据 + FrozenContext
//!
//! SessionStore 构建后核心字段不可变（session_id、cwd、frozen），
//! 仅 `is_git_repo` 可在构建后设置。FrozenContext 保存会话开始即冻结的
//! 不可变数据（System Prompt、CLAUDE.md、Skills 摘要、日期等），全生命周期
//! 不可变，确保 Prompt Cache 前缀稳定性。

use std::fmt::{self, Debug, Formatter};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::thread::ThreadId;

// ─── SessionId ───────────────────────────────────────────────────────────────

/// Session 唯一标识符 — UUID v7（时间有序）
///
/// 会话创建时生成，全生命周期不变。UUID v7 保证时间有序，便于按创建时间排序。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SessionId(uuid::Uuid);

impl SessionId {
    #[must_use]
    pub fn new() -> Self {
        Self(uuid::Uuid::now_v7())
    }

    #[must_use]
    pub fn as_uuid(&self) -> uuid::Uuid {
        self.0
    }
}

impl Default for SessionId {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Display for SessionId {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

// ─── FrozenContext ───────────────────────────────────────────────────────────

/// 会话级不可变上下文
///
/// 包含会话开始时一次性捕获的只读数据。所有字段使用 `Arc<str>` 共享，
/// 避免跨 Agent/Turn 复制大字符串。通过 [`FrozenContextBuilder`] 构建。
///
/// **冻结语义**：会话创建后不可修改。任何动态数据（如 Compact 续接、
/// goal steering）必须通过 `BaseMessage::human(...)` 注入，禁止触碰
/// System Prompt。
#[derive(Debug, Clone)]
pub struct FrozenContext {
    /// 内部 System Prompt（不含独立的 external instructions 与最终 env）
    pub system_prompt: Arc<str>,
    /// ACP 客户端提供的会话级 System 扩展，独立于内部提示词保存。
    pub external_instructions: Option<Arc<str>>,
    /// Frozen environment body, appended last with the executing session's ID.
    pub environment_prompt: Option<Arc<str>>,
    /// V1/V2 retains its embedded environment in the original main prompt.
    /// Any separately prepared body is only for derived identities.
    pub legacy_embedded_environment: bool,
    /// V1 快照含不可分离的旧外部指令；派生身份必须拒绝重渲染。
    pub legacy_embedded_instructions: bool,
    /// CLAUDE.md 内容（项目级 + 用户级合并后）
    pub claude_md: Arc<str>,
    /// Skills 摘要（builtin + 外部加载的汇总）
    pub skill_summary: Arc<str>,
    /// 会话创建日期（用于 System Prompt 中的日期占位符）
    pub date: Arc<str>,
    /// 语言偏好（None 表示自动检测）
    pub language: Option<Arc<str>>,
    /// MetaHarness 冻结状态（段落覆盖 + middleware 关闭集合；会话内不可变，
    /// SubAgent/fork 复用——见 `docs/design/03-meta-harness.md`「冻结与派生」）。
    pub meta_harness: peri_acp_types::meta_harness::MetaHarnessState,
    /// Beta flag 冻结值（覆盖 id → 有效值 + 来源层；会话创建时从配置快照投影一次，
    /// 会话内不可变，SubAgent/fork 复用——见 `docs/design/05-beta-flags.md`「消费契约」）。
    /// restore / fork 构造新会话时 `coordinator-v1` 按当前配置重判，其余条目仍用此值。
    /// 装配面（工具池 / middleware）只消费它，不回读配置源；空投影 = 全部按 false。
    pub beta_flags: peri_acp_types::beta_flags::BetaFlags,
    pub builtin_assembly_mode: peri_acp_types::builtin_mcp::BuiltinAssemblyMode,
    /// 冻结运行环境（平台 / OS 版本 / 是否 Git 仓库；H3）。
    ///
    /// 内容准入期由选定执行环境探测一次后随冻结持久化；主/子/workflow 的
    /// 重渲染只消费它。`None` = 旧快照缺少结构化环境值（unavailable）：
    /// 不重探本地值冒充，派生新 prompt 时显式标记限制。
    pub runtime_env: Option<peri_acp_types::frozen::FrozenRuntimeEnv>,
}

impl FrozenContext {
    /// 创建 Builder
    #[must_use]
    pub fn builder() -> FrozenContextBuilder {
        FrozenContextBuilder::default()
    }
}

// ─── FrozenContextBuilder ────────────────────────────────────────────────────

/// [`FrozenContext`] 的构建器
///
/// 每个字段可单独设置，未设置的字段使用空字符串或 None 作为默认值。
/// `language` 的 `Option` 语义：`None` = 不设置（保持 None），`Some(None)` = 显式清除，
/// `Some(Some(s))` = 设置具体值。
#[derive(Default)]
pub struct FrozenContextBuilder {
    system_prompt: Option<String>,
    external_instructions: Option<String>,
    environment_prompt: Option<String>,
    claude_md: Option<String>,
    skill_summary: Option<String>,
    date: Option<String>,
    language: Option<Option<String>>,
    meta_harness: Option<peri_acp_types::meta_harness::MetaHarnessState>,
    beta_flags: Option<peri_acp_types::beta_flags::BetaFlags>,
    runtime_env: Option<peri_acp_types::frozen::FrozenRuntimeEnv>,
}

impl FrozenContextBuilder {
    #[must_use]
    pub fn system_prompt(mut self, s: impl Into<String>) -> Self {
        self.system_prompt = Some(s.into());
        self
    }

    #[must_use]
    pub fn external_instructions(mut self, s: impl Into<String>) -> Self {
        self.external_instructions = Some(s.into());
        self
    }

    #[must_use]
    pub fn claude_md(mut self, s: impl Into<String>) -> Self {
        self.claude_md = Some(s.into());
        self
    }

    #[must_use]
    pub fn environment_prompt(mut self, body: impl Into<String>) -> Self {
        self.environment_prompt = Some(body.into());
        self
    }

    #[must_use]
    pub fn skill_summary(mut self, s: impl Into<String>) -> Self {
        self.skill_summary = Some(s.into());
        self
    }

    #[must_use]
    pub fn date(mut self, s: impl Into<String>) -> Self {
        self.date = Some(s.into());
        self
    }

    #[must_use]
    pub fn language(mut self, s: Option<impl Into<String>>) -> Self {
        self.language = Some(s.map(Into::into));
        self
    }

    /// 设置 MetaHarness 冻结状态；未设置时 `build()` 使用默认空状态。
    #[must_use]
    pub fn meta_harness(mut self, state: peri_acp_types::meta_harness::MetaHarnessState) -> Self {
        self.meta_harness = Some(state);
        self
    }

    /// 设置 beta flag 冻结值；未设置时空投影（一切按 false）。
    #[must_use]
    pub fn beta_flags(mut self, flags: peri_acp_types::beta_flags::BetaFlags) -> Self {
        self.beta_flags = Some(flags);
        self
    }

    /// 设置冻结运行环境快照（H3）；未设置时保持 `None`（unavailable）。
    #[must_use]
    pub fn runtime_env(mut self, env: Option<peri_acp_types::frozen::FrozenRuntimeEnv>) -> Self {
        self.runtime_env = env;
        self
    }

    #[must_use]
    pub fn build(self) -> FrozenContext {
        FrozenContext {
            system_prompt: self.system_prompt.unwrap_or_default().into(),
            external_instructions: self.external_instructions.map(Into::into),
            environment_prompt: self.environment_prompt.map(Into::into),
            legacy_embedded_instructions: false,
            legacy_embedded_environment: false,
            claude_md: self.claude_md.unwrap_or_default().into(),
            skill_summary: self.skill_summary.unwrap_or_default().into(),
            date: self.date.unwrap_or_default().into(),
            language: self.language.flatten().map(Into::into),
            meta_harness: self.meta_harness.unwrap_or_default(),
            beta_flags: self.beta_flags.unwrap_or_default(),
            builtin_assembly_mode: peri_acp_types::builtin_mcp::BuiltinAssemblyMode::SingleExit,
            runtime_env: self.runtime_env,
        }
    }
}

// ─── SessionStore ────────────────────────────────────────────────────────────

/// 会话生命周期数据
///
/// 核心字段（session_id、cwd、frozen）构建后不可变，仅 `is_git_repo`
/// 可在构建后设置。SessionStore 随 Session 创建，Session 销毁时释放。
///
/// - `session_id`：UUID v7 唯一标识
/// - `cwd`：工作目录（只读）
/// - `frozen`：会话级不可变上下文
/// - `is_git_repo`：是否在 git 仓库中（构建后可设置）
/// - `thread_id`：关联的 Thread（可选）
#[derive(Debug)]
pub struct SessionStore {
    /// 会话唯一 ID
    pub session_id: SessionId,
    /// 工作目录（只读引用）
    pub cwd: Arc<str>,
    /// 冻结上下文（System Prompt / CLAUDE.md / Skills 等）
    pub frozen: FrozenContext,
    /// 是否在 git 仓库中（AtomicBool，构建后可设置）
    is_git_repo: AtomicBool,
    /// 关联的 Thread ID（可选）
    pub thread_id: Option<ThreadId>,
}

impl SessionStore {
    /// 创建新 SessionStore
    ///
    /// `is_git_repo` 默认为 false，需后续调用 `set_is_git_repo` 设置。
    #[must_use]
    pub fn new(cwd: Arc<str>, frozen: FrozenContext, thread_id: Option<ThreadId>) -> Self {
        Self {
            session_id: SessionId::new(),
            cwd,
            frozen,
            is_git_repo: AtomicBool::new(false),
            thread_id,
        }
    }

    /// 是否在 git 仓库中
    #[must_use]
    pub fn is_git_repo(&self) -> bool {
        self.is_git_repo.load(Ordering::Relaxed)
    }

    /// 设置 git 仓库状态
    pub fn set_is_git_repo(&self, value: bool) {
        self.is_git_repo.store(value, Ordering::Relaxed);
    }
}

// ─── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
#[path = "store_test.rs"]
mod tests;

impl Debug for FrozenContextBuilder {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FrozenContextBuilder")
            .field("system_prompt_present", &self.system_prompt.is_some())
            .field(
                "external_instructions_present",
                &self.external_instructions.is_some(),
            )
            .field(
                "environment_prompt_present",
                &self.environment_prompt.is_some(),
            )
            .field("claude_md_present", &self.claude_md.is_some())
            .field("skill_summary_present", &self.skill_summary.is_some())
            .field("date_present", &self.date.is_some())
            .field("language_present", &self.language.is_some())
            .field("meta_harness_present", &self.meta_harness.is_some())
            .field("beta_flags_present", &self.beta_flags.is_some())
            .field("runtime_env_present", &self.runtime_env.is_some())
            .finish_non_exhaustive()
    }
}
