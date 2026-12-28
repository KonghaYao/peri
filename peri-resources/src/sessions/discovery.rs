//! Bounded Git discovery: the execution root plus the Git layout it belongs to.

use anyhow::{Context, Result};
use peri_acp_types::workspace::WorkspaceError;
use peri_process::ProcessTree;
use serde::{Deserialize, Serialize};
use std::ffi::OsStr;
use std::io::ErrorKind;
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;
use tokio::io::AsyncRead;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

/// 一次目录发现得到的路径布局。
///
/// 不含文件对象身份（device/inode）：它随容器重启、同路径重建而变化，且跨主机/容器
/// 不可通用，v15 起不再持久化。旧行里的 `root_identity` 等键由 serde 忽略。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(in crate::sessions) struct Discovery {
    pub root: PathBuf,
    pub common_dir: Option<PathBuf>,
    pub private_dir: Option<PathBuf>,
}

pub(super) fn path_text(path: &Path) -> Result<&str> {
    path.to_str().ok_or_else(|| {
        WorkspaceError::DiscoveryError("non-UTF-8 paths are unsupported".into()).into()
    })
}

/// 执行准入要求执行目录可用：canonical 路径与保存路径一致，且指向目录。
///
/// 文件对象身份（device/inode）与 Git 布局随容器重启、同路径重建等环境变化而改变，
/// 只保留在发现快照里作诊断，不参与准入判定。恢复旧会话时 cwd 仍在且未被 symlink
/// 换位即可继续执行；保存路径被 symlink 指向别处时无法证明仍是同一位置，按
/// `NeedsRelink` 拒绝。返回 canonical 路径，供需要执行目录的调用方复用。
pub(in crate::sessions) async fn ensure_cwd_available(cwd: &Path) -> Result<PathBuf> {
    let canonical = tokio::fs::canonicalize(cwd)
        .await
        .map_err(|_| WorkspaceError::Unavailable)?;
    let meta = tokio::fs::metadata(&canonical)
        .await
        .map_err(|_| WorkspaceError::Unavailable)?;
    if !meta.is_dir() {
        return Err(WorkspaceError::Unavailable.into());
    }
    if canonical != cwd {
        return Err(WorkspaceError::NeedsRelink.into());
    }
    Ok(canonical)
}

/// 执行目录必须是目录：发现只在可执行的目录上成立。
///
/// 这条判定原先由文件对象身份采集顺带给出（`metadata` + `is_dir`），身份退役后保留
/// 同一个失败契约，不把「不是目录」降级成 Git 的后续错误。
pub(super) async fn ensure_directory(path: &Path) -> Result<()> {
    let meta = tokio::fs::metadata(path)
        .await
        .map_err(|_| WorkspaceError::Unavailable)?;
    if !meta.is_dir() {
        return Err(WorkspaceError::Unavailable.into());
    }
    Ok(())
}

fn git_command_path(path: &Path) -> Result<PathBuf> {
    #[cfg(windows)]
    {
        let path = path_text(path)?;
        if let Some(unc) = path.strip_prefix(r"\\?\UNC\") {
            return Ok(PathBuf::from(format!(r"\\{unc}")));
        }
        Ok(PathBuf::from(path.strip_prefix(r"\\?\").unwrap_or(path)))
    }
    #[cfg(not(windows))]
    {
        Ok(path.to_path_buf())
    }
}

async fn bounded_output(reader: impl AsyncRead + Unpin) -> Result<Vec<u8>> {
    const MAX_BYTES: u64 = 1024 * 1024;
    let mut data = Vec::new();
    reader.take(MAX_BYTES + 1).read_to_end(&mut data).await?;
    if data.len() as u64 > MAX_BYTES {
        return Err(WorkspaceError::DiscoveryError(
            "Git discovery output exceeded its bound".into(),
        )
        .into());
    }
    Ok(data)
}

fn git_failure(operation: &str, output: &std::process::Output) -> WorkspaceError {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stderr = stderr.trim_end_matches(&['\r', '\n'][..]);
    let message = if stderr.is_empty() {
        format!("{operation} ({})", output.status)
    } else {
        format!("{operation} ({}): {stderr}", output.status)
    };
    WorkspaceError::DiscoveryError(message)
}

/// 一次 Git 子进程启动的尝试次数。
///
/// `Command::spawn` 失败意味着没有子进程被启动，重试不改变语义；而负载下的启动
/// 失败多是瞬时的资源不足（EAGAIN/ENOMEM 等），尤其在 CI 这类并行度高的环境。
/// 一次瞬时抖动就让发现失败，用户当次会话就建不起来——代价远大于退让重试。
const GIT_SPAWN_ATTEMPTS: u32 = 3;

/// 启动 Git 子进程；瞬时失败退让后重试。
///
/// `NotFound` 是确定性的环境事实（Git 未安装），由调用方按「Git 不可用」处理，
/// 不重试；其余错误重试到次数上限后仍按原语义上报「Git 不可执行」。
async fn spawn_git(command: &mut Command) -> Result<Option<tokio::process::Child>> {
    let mut attempt = 1;
    loop {
        match command.spawn() {
            Ok(child) => return Ok(Some(child)),
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(_) if attempt < GIT_SPAWN_ATTEMPTS => {
                attempt += 1;
                peri_time::sleep(Duration::from_millis(10 * u64::from(attempt))).await;
            }
            Err(_) => {
                return Err(
                    WorkspaceError::DiscoveryError("Git could not be executed".into()).into(),
                );
            }
        }
    }
}

async fn git(program: &OsStr, cwd: &Path, args: &[&str]) -> Result<Option<std::process::Output>> {
    let mut command = Command::new(program);
    command
        .arg("-C")
        .arg(git_command_path(cwd)?)
        .args(args)
        .kill_on_drop(true)
        .env("LC_ALL", "C")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    for (name, _) in std::env::vars_os() {
        if name.to_str().is_some_and(|name| name.starts_with("GIT_")) {
            command.env_remove(name);
        }
    }
    let mut tree = ProcessTree::try_new().context("Git discovery process ownership unavailable")?;
    tree.prepare(&mut command);
    let Some(mut child) = spawn_git(&mut command).await? else {
        return Ok(None);
    };
    if let Err(error) = tree.attach(&child) {
        tree.terminate();
        let _ = child.kill().await;
        return Err(error).context("Git discovery process ownership unavailable");
    }
    let stdout = child.stdout.take().context("Git stdout unavailable")?;
    let stderr = child.stderr.take().context("Git stderr unavailable")?;
    let result = peri_time::timeout(Duration::from_secs(5), async {
        let (stdout, stderr, status) =
            tokio::try_join!(bounded_output(stdout), bounded_output(stderr), async {
                child.wait().await.map_err(anyhow::Error::from)
            })?;
        tree.wait_for_exit().await;
        Ok::<_, anyhow::Error>(std::process::Output {
            status,
            stdout,
            stderr,
        })
    })
    .await;
    match result {
        Ok(Ok(output)) => Ok(Some(output)),
        Ok(Err(error)) => {
            tree.terminate();
            let _ = child.kill().await;
            tree.wait_for_exit().await;
            Err(error)
        }
        Err(_) => {
            tree.terminate();
            let _ = child.kill().await;
            tree.wait_for_exit().await;
            Err(WorkspaceError::DiscoveryError("Git discovery timed out".into()).into())
        }
    }
}

/// 一次 `rev-parse` 解析多个位置：输出按参数顺序每行一个。
///
/// 两个路径来自同一次调用而不是两次进程启动：准入路径会放大每次发现的外部进程
/// 数量，位置之间也没有需要分开处理的语义。
///
/// 只请求 `--show-toplevel` / `--git-dir` 这类旧版 Git 也认得的选项。这里不用
/// `--path-format=absolute` 与 `--absolute-git-dir`（上游文档记为 Git 2.31 / 2.13
/// 引入），也不请求 `--git-common-dir`（Git 2.5 引入，见 `common_directory`）。代价是
/// 位置的默认输出可能是相对路径——且同一命令在不同 cwd 下的输出形式不同（主仓库根
/// 给相对 `.git`，子目录的 `--git-dir` 反而给绝对路径）——因此两类输出逐个判断后
/// 都要与 cwd 组合再 canonicalize，不能直接按宿主进程的 cwd 解释。
async fn git_paths(
    program: &OsStr,
    cwd: &Path,
    args: &[&str],
    count: usize,
) -> Result<Vec<PathBuf>> {
    let output = git(program, cwd, args).await?.ok_or_else(|| {
        WorkspaceError::DiscoveryError("Git became unavailable during discovery".into())
    })?;
    if !output.status.success() {
        return Err(git_failure("Git location discovery failed", &output).into());
    }
    let text = String::from_utf8(output.stdout).context("Git path is not UTF-8")?;
    let lines: Vec<&str> = text.lines().filter(|line| !line.is_empty()).collect();
    if lines.len() != count {
        // 行数与请求不符说明输出顺序不再可信，不能把错位的位置当成根目录。
        return Err(WorkspaceError::DiscoveryError(
            "Git location discovery returned an unexpected number of paths".into(),
        )
        .into());
    }
    let mut paths = Vec::with_capacity(count);
    for line in lines {
        // 旧版 Git 不认识选项时会把选项原文回显到 stdout（rev-parse 把未知参数当普通
        // 参数输出），若不拦住就会当成相对路径拼在 cwd 下，最终以「目录不可用」掩盖
        // 真正的版本问题。
        if line.starts_with("--") {
            return Err(WorkspaceError::DiscoveryError(
                "Git location discovery returned an unknown option".into(),
            )
            .into());
        }
        let path = Path::new(line);
        let path = if path.is_absolute() {
            path.to_path_buf()
        } else {
            cwd.join(path)
        };
        paths.push(
            tokio::fs::canonicalize(path)
                .await
                .map_err(|_| WorkspaceError::Unavailable)?,
        );
    }
    Ok(paths)
}

/// Git 回答「这个路径不在仓库里」：只有这种失败是「不是仓库」的证据。
///
/// 文案随版本变化。本机真实 Git 2.4.12 回答
/// `fatal: Not a git repository (or any of the parent directories): .git`，在它读不了的
/// linked worktree 里回答 `fatal: Not a git repository: <gitdir>`（都是大写 `N`）；
/// 2.39 起改为小写 `not`。按大小写敏感匹配会把旧版 Git 下的**普通目录**判成
/// `Git rejected repository discovery`，于是那个版本的用户连非仓库目录都建不了会话——
/// 而 Git 已经明确回答「不是仓库」，本应得到目录项目（设计 §3.3）。
///
/// 放宽的只是大小写，不是匹配范围：真实拒绝（权限、unsafe repository、损坏仓库）的
/// 文案不含这个前缀，仍然原样上报。
fn is_not_a_repository(stderr: &[u8]) -> bool {
    const PREFIX: &[u8] = b"fatal: not a git repository";
    stderr.len() >= PREFIX.len() && stderr[..PREFIX.len()].eq_ignore_ascii_case(PREFIX)
}

/// macOS 未安装命令行工具时，系统的 git 启动器仍可执行，但 Git 本身没有运行。
/// 只认初探时启动器明确报告的工具缺失，不能把一般的非零退出当成目录模式。
fn is_missing_apple_git(output: &std::process::Output) -> bool {
    if output.status.code().is_none_or(|code| code == 0) || !output.stdout.is_empty() {
        return false;
    }
    let first = String::from_utf8_lossy(&output.stderr)
        .lines()
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    first.starts_with("xcode-select: note: no developer tools were found")
        || first.starts_with("xcode-select: error: no developer tools were found")
        || first.starts_with("xcrun: error: invalid active developer path (")
        || (first.starts_with("xcrun: error: active developer path (")
            && first.ends_with(") does not exist"))
}

/// 旧版 Git 不认识新选项时走用法错误（打印 usage 并非零退出），而不是给出探测结果。
///
/// 只有这种失败才允许退回兼容参数；真实失败（权限、损坏仓库等）必须原样上报，
/// 不能因为退回而看起来已经发现成功。
fn is_usage_error(output: &std::process::Output) -> bool {
    !output.status.success()
        && output
            .stderr
            .windows(b"usage:".len())
            .any(|window| window == b"usage:")
}

/// 旧版 Git 整个子命令都不存在时的回答（`git: 'worktree' is not a git command.`）。
fn is_missing_command(output: &std::process::Output) -> bool {
    !output.status.success()
        && output
            .stderr
            .windows(b"is not a git command".len())
            .any(|window| window == b"is not a git command")
}

/// 一次 `worktree list --porcelain` 的结果。
enum WorktreeMembership {
    /// Git 给出了成员列表与字段分隔符（`-z` 不可用时为换行）。
    Listed(std::process::Output, u8),
    /// Git 没有这个子命令或选项：没有成员列表可核对。
    Unsupported,
}

/// 一次 `worktree list --porcelain`，附带字段分隔符。
///
/// 优先 `-z`：NUL 分隔能承载含换行的路径。旧版 Git 没有 `-z`，会按用法错误退出，
/// 此时退回换行分隔；退回只改变分隔符，成员判定仍由调用方按完整路径精确比对。
/// 子命令或选项整体不存在时返回 `Unsupported`：位置已经由 `rev-parse` 回答，跳过的
/// 只是交叉核对，真实失败（损坏仓库、权限）仍必须原样上报。
async fn git_worktree_membership(program: &OsStr, cwd: &Path) -> Result<WorktreeMembership> {
    let unavailable = || {
        anyhow::Error::from(WorkspaceError::DiscoveryError(
            "Git became unavailable during discovery".into(),
        ))
    };
    let primary = git(program, cwd, &["worktree", "list", "--porcelain", "-z"])
        .await?
        .ok_or_else(unavailable)?;
    if is_missing_command(&primary) {
        return Ok(WorktreeMembership::Unsupported);
    }
    if !is_usage_error(&primary) {
        return Ok(WorktreeMembership::Listed(primary, 0));
    }
    let fallback = git(program, cwd, &["worktree", "list", "--porcelain"])
        .await?
        .ok_or_else(unavailable)?;
    if is_usage_error(&fallback) {
        // 连 `--porcelain` 都不存在（`worktree list` 刚出现的版本）：没有成员列表可核对。
        return Ok(WorktreeMembership::Unsupported);
    }
    Ok(WorktreeMembership::Listed(fallback, b'\n'))
}

/// `worktree list --porcelain` 里的成员路径，跳过 Git 标为 `bare` 的项。
///
/// `bare` 项描述的是 Git 目录自己（裸仓库把它列成主工作树），不是任何检出位置，因此
/// 不能当作成员证据：裸仓库的 linked worktree 被改名换位后，列表里那条 `bare` 的路径
/// 恰好等于 common directory，用它核对会得出「成员关系一致」。裸仓库本身在更早的
/// `--is-inside-work-tree` 已经拒绝，这里只是不把它的目录当成检出。
fn listed_worktree_paths(stdout: &[u8], separator: u8) -> Vec<&[u8]> {
    let mut members = Vec::new();
    let mut current: Option<&[u8]> = None;
    let mut bare = false;
    for field in stdout.split(|byte| *byte == separator) {
        if let Some(entry) = field.strip_prefix(b"worktree ") {
            if let Some(previous) = current.take() {
                if !bare {
                    members.push(previous);
                }
            }
            current = Some(entry);
            bare = false;
        } else if field == b"bare" {
            bare = true;
        }
    }
    if let Some(path) = current {
        if !bare {
            members.push(path);
        }
    }
    members
}

/// common Git directory：读 Git 自己写入的 `commondir` 文件。
///
/// `gitrepository-layout` 把这个文件的语义定义为 `$GIT_COMMON_DIR`（相对路径按
/// `$GIT_DIR` 解析），`rev-parse --git-common-dir` 是它的投影。这里不请求那个选项，
/// 因为它从 Git 2.5 起才存在，旧版把未知选项原样回显，位置会被当成不存在的路径。
/// linked worktree 由 `git worktree add` 写入该文件；主工作树没有它，两个位置相同。
async fn common_directory(private_dir: &Path) -> Result<PathBuf> {
    let marker = private_dir.join("commondir");
    let text = match tokio::fs::read_to_string(&marker).await {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(private_dir.to_path_buf()),
        Err(_) => {
            return Err(
                WorkspaceError::DiscoveryError("Git common directory is unreadable".into()).into(),
            )
        }
    };
    let text = text.trim();
    if text.is_empty() {
        return Err(
            WorkspaceError::DiscoveryError("Git common directory is unreadable".into()).into(),
        );
    }
    let path = Path::new(text);
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        private_dir.join(path)
    };
    tokio::fs::canonicalize(&path).await.map_err(|_| {
        anyhow::Error::from(WorkspaceError::DiscoveryError(
            "Git common directory is unavailable".into(),
        ))
    })
}

/// 一次目录观测：`Discovery` 加上「Git 是否真的回答过」这一证据强度标记。
///
/// Git 不可用时得到的是不完整的目录模式观测：它不能证明该路径不是仓库，因此
/// 登记层不得据它改写已登记的 Git 布局。
#[derive(Debug)]
pub(in crate::sessions) struct Observation {
    pub(in crate::sessions) discovery: Discovery,
    pub(in crate::sessions) git_answered: bool,
}

pub(in crate::sessions) async fn observe(cwd: &Path) -> Result<(PathBuf, Observation)> {
    observe_with_git(cwd, OsStr::new("git")).await
}

async fn probe_work_tree(program: &OsStr, cwd: &Path) -> Result<Option<std::process::Output>> {
    #[cfg(target_os = "macos")]
    if program == "git" && peri_process::git_would_prompt(None).await {
        return Ok(None);
    }
    let output = git(program, cwd, &["rev-parse", "--is-inside-work-tree"]).await?;
    Ok(output.filter(|output| !is_missing_apple_git(output)))
}

async fn observe_with_git(cwd: &Path, program: &OsStr) -> Result<(PathBuf, Observation)> {
    let cwd = tokio::fs::canonicalize(cwd)
        .await
        .map_err(|_| WorkspaceError::Unavailable)?;
    path_text(&cwd)?;
    ensure_directory(&cwd).await?;
    let inside = probe_work_tree(program, &cwd).await?;
    // `Some` 表示 Git 给出了回答（即使回答是「不是仓库」）；`None` 表示 Git 不可用。
    let git_answered = inside.is_some();
    if let Some(output) = &inside {
        if !output.status.success() && !is_not_a_repository(&output.stderr) {
            return Err(git_failure("Git rejected repository discovery", output).into());
        }
    }
    // Missing Git is a directory-only execution mode, not evidence that the path
    // is outside a repository. Persisted Git bindings no longer require a snapshot
    // match at admission; the registry still never rewrites a recorded layout from
    // an observation without `git_answered`; never rewrite them to this directory.
    let Some(inside) = inside.filter(|output| output.status.success()) else {
        return Ok((
            cwd.clone(),
            Observation {
                discovery: Discovery {
                    root: cwd,
                    common_dir: None,
                    private_dir: None,
                },
                git_answered,
            },
        ));
    };
    if inside.stdout != b"true\n" {
        return Err(WorkspaceError::DiscoveryError(
            "bare repositories are not execution workspaces".into(),
        )
        .into());
    }
    // 两个位置共用一次 `rev-parse`：输出顺序与参数顺序一致。common directory 由
    // `commondir` 文件解析，见 `common_directory`。
    let [root, private_dir] = git_paths(
        program,
        &cwd,
        &["rev-parse", "--show-toplevel", "--git-dir"],
        2,
    )
    .await?
    .try_into()
    .map_err(|_| {
        anyhow::Error::from(WorkspaceError::DiscoveryError(
            "Git location discovery returned an unexpected number of paths".into(),
        ))
    })?;
    let common_dir = common_directory(&private_dir).await?;
    if let WorktreeMembership::Listed(worktrees, separator) =
        git_worktree_membership(program, &cwd).await?
    {
        // 成员项接受两类路径：本次工作树的根，以及本次工作树的 Git 目录。后者覆盖
        // absorbed submodule 布局——Git 目录位于工作树之外时，`worktree list` 把主工作树
        // 报告为 Git 目录本身，检出路径永不出现在列表里（Git 2.39 实测）。那种布局下这条
        // 交叉核对没有可比的路径证据（位置已由 `rev-parse` 回答），按证据不足跳过，与
        // 「成员关系不一致」区分开；见 `docs/design/11-session-identity.md`「Git 发现」。
        // `bare` 项由 `listed_worktree_paths` 排除：它描述 Git 目录自己，路径会等于
        // common directory，当成成员证据就会放过被换位、元数据未修复的 linked worktree。
        // 普通仓库的 Git 目录在根之下，`worktree list` 的主工作树项是真实目录路径，不会
        // 等于 Git 目录这两项，所以换位后的登记位置仍按不一致拒绝。
        let accepted = [root.as_path(), common_dir.as_path(), private_dir.as_path()]
            .map(git_command_path)
            .into_iter()
            .collect::<Result<Vec<_>>>()?;
        if !worktrees.status.success() {
            return Err(git_failure("Git worktree listing failed", &worktrees).into());
        }
        if !listed_worktree_paths(&worktrees.stdout, separator)
            .into_iter()
            .any(|path| {
                std::str::from_utf8(path).ok().is_some_and(|path| {
                    accepted
                        .iter()
                        .any(|expected| Path::new(path) == expected.as_path())
                })
            })
        {
            return Err(WorkspaceError::DiscoveryError(
                "Git worktree membership is inconsistent".into(),
            )
            .into());
        }
    }
    let discovered = Discovery {
        root,
        common_dir: Some(common_dir),
        private_dir: Some(private_dir),
    };
    Ok((
        cwd,
        Observation {
            discovery: discovered,
            git_answered,
        },
    ))
}

impl Discovery {
    /// 测试用的目录可用性复核（生产准入直接调用 [`ensure_cwd_available`]）。
    ///
    /// 文件对象身份与 Git 布局不参与准入判定（容器重启、同路径重建都会改变它们），
    /// 因此这里不重新执行发现，也不比较 `Discovery`；`#[cfg(test)]` 保留原有测试调用
    /// 签名。
    #[cfg(test)]
    pub async fn revalidate(&self, cwd: &Path) -> Result<()> {
        self.revalidate_with_git(cwd, OsStr::new("git")).await
    }
    #[cfg(test)]
    async fn revalidate_with_git(&self, cwd: &Path, _program: &OsStr) -> Result<()> {
        ensure_cwd_available(cwd).await.map(|_| ())
    }

    /// 提交前的重验：执行目录可用即可。
    ///
    /// 设计 §3.2 要求探测在事务外进行、提交前只复核执行事实与关联关系。文件对象身份
    /// 与 Git 布局只是诊断快照，不再是准入证据，因此这里不启动外部进程，也不读取快照。
    pub(in crate::sessions) async fn reassert_key_objects(&self, cwd: &Path) -> Result<()> {
        ensure_cwd_available(cwd).await.map(|_| ())
    }

    /// Uses the shared Git directory for linked worktrees, otherwise the observed root.
    #[must_use]
    pub fn project_locator(&self) -> &Path {
        self.common_dir.as_deref().unwrap_or(&self.root)
    }
}

#[cfg(test)]
#[path = "sqlite_store/discovery_test.rs"]
mod tests;
