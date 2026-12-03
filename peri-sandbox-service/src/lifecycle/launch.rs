//! provider 启动形状的唯一构造点：program、argv、工作目录与固定环境。
//!
//! Bun 的四个 provider 都把同一个 Workspace MCP 交给同一条隐藏入口，argv 尾部固定
//! 为 `mcp-start peri --capability workspace --stdio --confine-to-workspace
//! --workspace <path>`：
//!
//! - `direct`：本 bin 直接执行该 argv（[`worker_args`]）；
//! - `macos`：SRT CLI + `sandbox-exec`，`mac-provider.ts` 的 `srt.cli --settings
//!   <policy> -- <peri> mcp-start …`；
//! - `process-group`：SRT CLI + detached 进程组，`linux-process-group-provider.ts`
//!   的同一形状；
//! - `systemd`：`systemd-run --user --pipe --wait --quiet … -- /usr/bin/env -i …
//!   <srt> --settings <policy> -- /usr/bin/setsid --fork --wait <peri> mcp-start …`。
//!
//! [`plan_for`] 是这些形状的唯一来源：`serve` 的选择结果与 worker 实际 argv 必须
//! 一致，因为两者都只经过这一个函数。
//!
//! 仓内没有权威名字的两个外部输入集中在这里，待维护者与 SRT PR 定名：
//!
//! - [`SRT_CLI_ENV`]：SRT CLI 的可执行入口（Bun 侧由模块解析得到，无环境变量）；
//! - [`SRT_SECCOMP_FLAG`]：SRT 调用同一二进制做 seccomp 分派的参数。
//!
//! 本模块只构造形状，不做 I/O；目录创建、policy 存在性与可执行文件检查由
//! [`crate::lifecycle::worker`] 与 doctor 负责。

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use crate::errors::{ErrorCode, SwarmError};
use crate::lifecycle::provider::ProviderKind;
use crate::lifecycle::worker::{worker_args, LaunchError, WorkerSpec};

/// SRT CLI 可执行入口的绝对路径。
///
/// Bun 通过 `@anthropic-ai/sandbox-runtime` 的模块解析拿到 `dist/cli.js`，没有环境
/// 变量；原生服务需要显式入口。命名沿用仓内既有的 `PERI_SANDBOX_*` 规则，**待
/// 维护者定名**（见任务契约待确认项）。未设置时 SRT provider 不可用；`direct` 不
/// 读取该变量（非法值也不阻塞 direct），与 doctor 语义一致。
pub const SRT_CLI_ENV: &str = "PERI_SANDBOX_SRT_CLI";
pub const EMBEDDED_SRT_COMMAND: &str = "__srt";

/// `direct` worker 继承服务环境时剔除的变量。
///
/// 黑名单依据：这些是**宿主服务自己读取的凭据/控制面变量**。`direct` 没有隔离，
/// 但把外层 Bearer 交给沙箱内的 Bash 会让它回连 loopback 管理 API，操作其他
/// 环境的文件与生命周期。其余变量保持继承，与 Bun direct provider 的“无隔离”
/// 语义一致，避免改变沙箱内工具链行为。
pub const WORKER_ENV_SCRUB: &[&str] = &[crate::config::TOKEN_ENV];

/// SRT 调用同一二进制做 seccomp 分派的参数。
///
/// 形状来自设计 §1/§10（`--srt-apply-seccomp`），入口由 SRT 库 PR 定稿；本常量是
/// 仓库内的唯一拼写来源，**待定名**。当前入口仍是明确未实现。
pub const SRT_SECCOMP_FLAG: &str = "--srt-apply-seccomp";

/// systemd transient unit 前缀（Bun `ProviderOptions.unitPrefix` 默认值）。
pub const SYSTEMD_UNIT_PREFIX: &str = "peri-sbx-";

/// 未配置 settings 时的 systemd 资源额度；与 Bun `settings.ts` 的内存默认一致。
pub const DEFAULT_MEMORY_MAX: &str = "1G";
/// 见 [`DEFAULT_MEMORY_MAX`]。
pub const DEFAULT_TASKS_MAX: u64 = 128;
/// 见 [`DEFAULT_MEMORY_MAX`]。
pub const DEFAULT_CPU_QUOTA: &str = "100%";

/// SRT CLI 入口。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SrtRuntime {
    cli: PathBuf,
    embedded: bool,
}

impl SrtRuntime {
    /// 记录一个 SRT CLI 入口；绝对路径校验在 [`Self::from_env`] 与 doctor 完成，
    /// 这里保留原值以便错误消息指出用户配置的路径。
    #[must_use]
    pub fn new(cli: impl Into<PathBuf>) -> Self {
        Self {
            cli: cli.into(),
            embedded: false,
        }
    }

    pub fn embedded(executable: PathBuf) -> Self {
        Self {
            cli: executable,
            embedded: true,
        }
    }

    pub(super) fn is_embedded(&self) -> bool {
        self.embedded
    }

    fn prepend_dispatch(&self, args: &mut Vec<OsString>) {
        if self.embedded {
            args.push(OsString::from(EMBEDDED_SRT_COMMAND));
        }
    }

    /// CLI 路径。
    #[must_use]
    pub fn cli(&self) -> &Path {
        &self.cli
    }
}

/// 从进程环境解析 SRT CLI：缺省/空值 → `None`；非绝对路径是 `invalid_config`。
pub fn srt_runtime_from_env() -> Result<Option<SrtRuntime>, SwarmError> {
    srt_runtime_from_value(std::env::var_os(SRT_CLI_ENV).as_deref())
}

/// [`srt_runtime_from_env`] 的值版本（测试与 doctor 复用）。
pub fn srt_runtime_from_value(value: Option<&OsStr>) -> Result<Option<SrtRuntime>, SwarmError> {
    let Some(value) = value else {
        return Ok(None);
    };
    if value.is_empty() {
        return Ok(None);
    }
    let path = PathBuf::from(value);
    if !path.is_absolute() {
        return Err(SwarmError::new(
            ErrorCode::InvalidConfig,
            format!("{SRT_CLI_ENV} must be an absolute path: {}", path.display()),
        ));
    }
    Ok(Some(SrtRuntime::new(path)))
}

/// 按 provider 解析 SRT CLI：`direct` **不读取**该变量（非法值也不阻塞启动）。
pub fn srt_runtime_for_provider(
    provider: ProviderKind,
    value: Option<&OsStr>,
) -> Result<Option<SrtRuntime>, SwarmError> {
    if provider == ProviderKind::Direct {
        return Ok(None);
    }
    srt_runtime_from_value(value)
}

pub fn service_runtime(
    provider: ProviderKind,
    external: Option<&OsStr>,
    executable: &Path,
) -> Result<Option<SrtRuntime>, SwarmError> {
    let configured = srt_runtime_for_provider(provider, external)?;
    Ok(match provider {
        ProviderKind::Direct => None,
        _ => Some(configured.unwrap_or_else(|| SrtRuntime::embedded(executable.to_owned()))),
    })
}

/// 一个沙箱在宿主上的固定布局（由 workspace 派生，与 Bun `makeDirectories` 对齐）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxLayout {
    /// `<root>/<sandboxId>`。
    pub sandbox_root: PathBuf,
    /// `<root>/<sandboxId>/workspace`。
    pub workspace: PathBuf,
    /// `<root>/<sandboxId>/home`。
    pub home: PathBuf,
    /// macOS 为 `/private/tmp/peri-<sandboxId 去掉 sbx_ 的 16 位>`，其余为 `home/tmp`
    /// （`CLAUDE_CODE_TMPDIR` 指向 `<tmp>/claude`）。
    pub tmp: PathBuf,
    /// `<root>/<sandboxId>/policy.json`（SRT `--settings` 的输入）。
    pub policy: PathBuf,
}

/// 由 workspace 派生布局；workspace 必须是 `<sandboxRoot>/workspace` 形状之外
/// 仍有父目录的绝对路径，否则 `start_failed`。
pub fn layout_for(provider: ProviderKind, spec: &WorkerSpec) -> Result<SandboxLayout, LaunchError> {
    let workspace = spec.workspace_path.clone();
    let sandbox_root = workspace.parent().map(Path::to_path_buf).ok_or_else(|| {
        LaunchError::start_failed(format!(
            "sandbox workspace has no parent directory: {}",
            workspace.display()
        ))
    })?;
    let home = sandbox_root.join("home");
    let tmp = if provider == ProviderKind::MacosProcessGroup {
        PathBuf::from("/private/tmp").join(format!("peri-{}", mac_tmp_suffix(&spec.sandbox_id)))
    } else {
        home.join("tmp")
    };
    Ok(SandboxLayout {
        policy: sandbox_root.join("policy.json"),
        sandbox_root,
        workspace,
        home,
        tmp,
    })
}

/// Bun `macTmpPath`：`id.slice(4, 20)`（去掉 `sbx_` 前缀后的 16 个字符）。
fn mac_tmp_suffix(sandbox_id: &str) -> String {
    sandbox_id.chars().skip(4).take(16).collect()
}

/// systemd 额度；来自 settings profile，缺省用 Bun 的内存默认值。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemdLimits {
    /// `MemoryMax`。
    pub memory_max: String,
    /// `TasksMax`。
    pub tasks_max: u64,
    /// `CPUQuota`。
    pub cpu_quota: String,
}

impl Default for SystemdLimits {
    fn default() -> Self {
        Self {
            memory_max: DEFAULT_MEMORY_MAX.to_owned(),
            tasks_max: DEFAULT_TASKS_MAX,
            cpu_quota: DEFAULT_CPU_QUOTA.to_owned(),
        }
    }
}

/// 一次启动的完整命令形状。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchPlan {
    /// 产出该计划的选择结果。
    pub provider: ProviderKind,
    /// 直接执行的程序。
    pub program: PathBuf,
    /// 完整 argv（含程序自身的参数，不含 argv[0]）。
    pub args: Vec<OsString>,
    /// 子进程工作目录。
    pub current_dir: PathBuf,
    /// `Some` 时清空继承环境并使用该组变量（SRT 不继承宿主凭据）；
    /// `None` 时继承宿主环境（`direct` 与 `systemd-run` 自身），并按
    /// [`WORKER_ENV_SCRUB`] 剔除宿主服务的凭据变量。
    pub env: Option<Vec<(OsString, OsString)>>,
}

impl LaunchPlan {
    /// 渲染成可直接比对的字符串（测试与诊断）；非 UTF-8 参数用 lossy 形式。
    #[must_use]
    pub fn render_args(&self) -> Vec<String> {
        self.args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    /// 取一个固定环境变量（`env` 为 `None` 时返回 `None`）。
    #[must_use]
    pub fn env_value(&self, key: &str) -> Option<String> {
        self.env.as_ref()?.iter().find_map(|(name, value)| {
            (name == OsStr::new(key)).then(|| value.to_string_lossy().into_owned())
        })
    }
}

/// 把 plan 的环境落到子进程命令上：SRT 形状清空并固定；继承形状剔除
/// [`WORKER_ENV_SCRUB`]（服务凭据不进沙箱）。
pub fn apply_launch_environment(command: &mut tokio::process::Command, plan: &LaunchPlan) {
    match plan.env.as_ref() {
        Some(env) => {
            command.env_clear();
            command.envs(env.iter().map(|(key, value)| (key, value)));
        }
        None => {
            for key in WORKER_ENV_SCRUB {
                command.env_remove(key);
            }
        }
    }
}

/// provider 的 argv 形状来源；`srt` 与 `limits` 只在对应 provider 使用。
pub fn plan_for(
    provider: ProviderKind,
    spec: &WorkerSpec,
    worker_executable: &Path,
    srt: Option<&SrtRuntime>,
    limits: &SystemdLimits,
) -> Result<LaunchPlan, LaunchError> {
    let layout = layout_for(provider, spec)?;
    plan_with_layout(
        provider,
        spec,
        worker_executable,
        srt,
        limits,
        &layout,
        None,
    )
}

/// Local instances may attach a caller-owned workspace outside the managed
/// directory. Keep home, temporary files and policy anchored to the latter.
pub(super) fn plan_with_layout(
    provider: ProviderKind,
    spec: &WorkerSpec,
    worker_executable: &Path,
    srt: Option<&SrtRuntime>,
    limits: &SystemdLimits,
    layout: &SandboxLayout,
    unit_prefix: Option<&str>,
) -> Result<LaunchPlan, LaunchError> {
    if provider == ProviderKind::Direct {
        return Ok(LaunchPlan {
            provider,
            program: worker_executable.to_path_buf(),
            args: worker_args(&layout.workspace),
            current_dir: layout.workspace.clone(),
            env: None,
        });
    }
    let srt = srt.ok_or_else(|| {
        LaunchError::start_failed(format!(
            "{SRT_CLI_ENV} is not set; provider {} needs the SRT CLI",
            provider.as_str()
        ))
    })?;
    match provider {
        ProviderKind::MacosProcessGroup | ProviderKind::LinuxProcessGroup => Ok(LaunchPlan {
            provider,
            program: srt.cli().to_path_buf(),
            args: srt_args(srt, layout, worker_executable),
            current_dir: layout.sandbox_root.clone(),
            env: Some(srt_environment(provider, layout, worker_executable)),
        }),
        ProviderKind::SystemdUserUnit => Ok(LaunchPlan {
            provider,
            program: PathBuf::from("systemd-run"),
            args: systemd_args(spec, layout, worker_executable, srt, limits, unit_prefix),
            current_dir: layout.sandbox_root.clone(),
            // `systemd-run` 自己需要用户的 session 环境；沙箱内层由 `env -i` 固定。
            env: None,
        }),
        ProviderKind::Direct => unreachable!("direct returned above"),
    }
}

/// `srt.cli --settings <policy> -- <worker> <worker_args…>`。
fn srt_args(srt: &SrtRuntime, layout: &SandboxLayout, worker_executable: &Path) -> Vec<OsString> {
    let mut args = Vec::new();
    srt.prepend_dispatch(&mut args);
    args.extend([
        OsString::from("--settings"),
        layout.policy.as_os_str().to_owned(),
        OsString::from("--"),
        worker_executable.as_os_str().to_owned(),
    ]);
    args.extend(worker_args(&layout.workspace));
    args
}

/// SRT 子进程的固定环境；不继承宿主（宿主凭据不进沙箱）。
fn srt_environment(
    provider: ProviderKind,
    layout: &SandboxLayout,
    worker_executable: &Path,
) -> Vec<(OsString, OsString)> {
    let runtime_dir = worker_executable
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let (path, lang) = match provider {
        ProviderKind::MacosProcessGroup => (
            join_path(
                &runtime_dir,
                "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/opt/homebrew/sbin:/usr/local/sbin:/usr/sbin:/sbin",
            ),
            "en_US.UTF-8",
        ),
        _ => (
            join_path(
                &runtime_dir,
                "/usr/local/bin:/usr/bin:/bin:/usr/local/sbin:/usr/sbin:/sbin",
            ),
            "C.UTF-8",
        ),
    };
    let mut env = vec![
        pair("PATH", path),
        pair("HOME", &layout.home),
        pair("XDG_CONFIG_HOME", layout.home.join(".config")),
        pair("TMPDIR", &layout.tmp),
        pair("CLAUDE_CODE_TMPDIR", layout.tmp.join("claude")),
        pair("GIT_TEMPLATE_DIR", layout.home.join(".git-template")),
        pair("LANG", OsString::from(lang)),
    ];
    // SRT 对 `/var/select` 的 readlink 会被拒绝；显式开发者目录让 git/python3/clang
    // 直接找到工具链（Bun `mac-provider.ts` 的 `developerDir`）。
    if provider == ProviderKind::MacosProcessGroup {
        if let Some(developer) = developer_dir() {
            env.push(pair("DEVELOPER_DIR", developer));
        }
    }
    env
}

fn join_path(runtime_dir: &Path, tail: &str) -> OsString {
    if runtime_dir.as_os_str().is_empty() {
        return OsString::from(tail);
    }
    let mut path = runtime_dir.as_os_str().to_owned();
    path.push(":");
    path.push(tail);
    path
}

fn pair(key: &str, value: impl AsRef<OsStr>) -> (OsString, OsString) {
    (OsString::from(key), value.as_ref().to_owned())
}

/// Xcode 命令行工具目录（Bun `mac-provider.ts` 的 `developerDir`）。
#[cfg(target_os = "macos")]
fn developer_dir() -> Option<OsString> {
    let link = Path::new("/var/select/developer_dir");
    if let Ok(target) = std::fs::read_link(link) {
        let resolved = if target.is_absolute() {
            target
        } else {
            Path::new("/var/select").join(target)
        };
        if resolved.is_dir() {
            return Some(resolved.into_os_string());
        }
    }
    let fallback = Path::new("/Library/Developer/CommandLineTools");
    fallback.is_dir().then(|| fallback.as_os_str().to_owned())
}

#[cfg(not(target_os = "macos"))]
fn developer_dir() -> Option<OsString> {
    None
}

/// systemd unit 名：`peri-sbx-<sandboxId>-<runId>.service`。
#[must_use]
pub fn systemd_unit(sandbox_id: &str, run_id: &str) -> String {
    named_unit(SYSTEMD_UNIT_PREFIX, sandbox_id, run_id)
}

fn named_unit(prefix: &str, sandbox_id: &str, run_id: &str) -> String {
    format!("{prefix}{sandbox_id}-{run_id}.service")
}

/// transient unit 的固定属性（Bun `transientUnitProperties`）。
#[must_use]
pub fn systemd_properties(limits: &SystemdLimits) -> Vec<OsString> {
    let mut properties = Vec::with_capacity(24);
    for value in [
        "Type=exec",
        "Restart=no",
        "KillMode=control-group",
        "OOMPolicy=continue",
        "PrivateTmp=yes",
        "ExecStartPre=/usr/bin/mkdir -p /tmp/claude",
        "CollectMode=inactive-or-failed",
    ] {
        properties.push(OsString::from("-p"));
        properties.push(OsString::from(value));
    }
    for value in [
        format!("MemoryMax={}", limits.memory_max),
        format!("TasksMax={}", limits.tasks_max),
        format!("CPUQuota={}", limits.cpu_quota),
    ] {
        properties.push(OsString::from("-p"));
        properties.push(OsString::from(value));
    }
    properties
}

/// `systemd-run … -- /usr/bin/env -i … <srt> --settings <policy> --
/// /usr/bin/setsid --fork --wait <worker> <worker_args…>`。
fn systemd_args(
    spec: &WorkerSpec,
    layout: &SandboxLayout,
    worker_executable: &Path,
    srt: &SrtRuntime,
    limits: &SystemdLimits,
    unit_prefix: Option<&str>,
) -> Vec<OsString> {
    let runtime_dir = worker_executable
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let mut args = vec![
        OsString::from("--user"),
        OsString::from("--pipe"),
        OsString::from("--wait"),
        OsString::from("--quiet"),
        OsString::from(format!(
            "--unit={}",
            named_unit(
                unit_prefix.unwrap_or(SYSTEMD_UNIT_PREFIX),
                &spec.sandbox_id,
                &spec.run_id
            )
        )),
        OsString::from(format!(
            "--working-directory={}",
            layout.sandbox_root.display()
        )),
    ];
    args.extend(systemd_properties(limits));
    args.push(OsString::from("--"));
    args.push(OsString::from("/usr/bin/env"));
    args.push(OsString::from("-i"));
    args.push(assignment(
        "PATH",
        &join_path(&runtime_dir, "/usr/bin:/bin"),
    ));
    args.push(assignment("HOME", layout.home.as_os_str()));
    args.push(assignment(
        "XDG_CONFIG_HOME",
        layout.home.join(".config").as_os_str(),
    ));
    args.push(assignment(
        "GIT_TEMPLATE_DIR",
        layout.home.join(".git-template").as_os_str(),
    ));
    args.push(assignment("TMPDIR", OsStr::new("/tmp")));
    args.push(assignment("CLAUDE_CODE_TMPDIR", OsStr::new("/tmp/claude")));
    args.push(assignment("LANG", OsStr::new("C.UTF-8")));
    args.push(srt.cli().as_os_str().to_owned());
    srt.prepend_dispatch(&mut args);
    args.push(OsString::from("--settings"));
    args.push(layout.policy.as_os_str().to_owned());
    args.push(OsString::from("--"));
    args.push(OsString::from("/usr/bin/setsid"));
    args.push(OsString::from("--fork"));
    args.push(OsString::from("--wait"));
    args.push(worker_executable.as_os_str().to_owned());
    args.extend(worker_args(&layout.workspace));
    args
}

/// `env -i KEY=VALUE` 的单个赋值。
fn assignment(key: &str, value: &OsStr) -> OsString {
    let mut joined = OsString::from(key);
    joined.push("=");
    joined.push(value);
    joined
}

#[cfg(test)]
#[path = "launch_test.rs"]
mod tests;
