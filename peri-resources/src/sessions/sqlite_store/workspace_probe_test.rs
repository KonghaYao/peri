use super::{Path, ThreadMeta};
use crate::sessions::SqliteThreadStore;
use peri_acp_types::messages::BaseMessage;
use peri_acp_types::store::ThreadStore;
use peri_acp_types::workspace::ScopedThreadQuery;
use peri_acp_types::workspace::ThreadScope;
use std::io::Read;
use std::io::Write;
#[cfg(unix)]
use std::time::{Duration, Instant};

// ── 外部探测的时机与次数：写事务内不得执行外部进程 ──

/// 假 Git 的日志：每次调用追加一行，记录调用当时另一连接能否立刻取得写锁，
/// 以及本次调用的参数（用于把等待阶段对应到具体命令）。
const PROBE_LOG: &str = "PERI_TEST_PROBE_LOG";
const PROBE_DATABASE: &str = "PERI_TEST_PROBE_DB";
/// 假 Git 把本次调用的参数透传给记录者。
const PROBE_ARGS: &str = "PERI_TEST_PROBE_ARGS";
/// 模拟非仓库或 macOS 缺少开发工具时的 stderr 和退出码。
const PROBE_BEHAVIOR: &str = "PERI_TEST_PROBE_BEHAVIOR";
const ADMISSION_DATABASE: &str = "PERI_TEST_ADMISSION_DB";
const ADMISSION_CWD: &str = "PERI_TEST_ADMISSION_CWD";
const HISTORY_DATABASE: &str = "PERI_TEST_HISTORY_DB";
const HISTORY_THREAD: &str = "PERI_TEST_HISTORY_THREAD";
const VALIDATE_DATABASE: &str = "PERI_TEST_VALIDATE_DB";
const VALIDATE_THREAD: &str = "PERI_TEST_VALIDATE_THREAD";
const VALIDATE_CWD: &str = "PERI_TEST_VALIDATE_CWD";

#[cfg(unix)]
const PROBE_GIT_CHILD: &str =
    "sessions::sqlite_store::workspace::tests::probe::test_worktree_probe_git_child";
#[cfg(unix)]
const ADMISSION_CHILD: &str =
    "sessions::sqlite_store::workspace::tests::probe::test_worktree_registration_admission_child";
#[cfg(unix)]
const HISTORY_CHILD: &str =
    "sessions::sqlite_store::workspace::tests::probe::test_worktree_history_access_child";
#[cfg(unix)]
const VALIDATE_CHILD: &str =
    "sessions::sqlite_store::workspace::tests::probe::test_worktree_bound_session_validation_child";

/// 子进程模式：作为假 Git 被调用，先记录调用当时写锁是否空闲。
#[tokio::test]
async fn test_worktree_probe_git_child() {
    let Ok(log) = std::env::var(PROBE_LOG) else {
        return;
    };
    let database = std::env::var(PROBE_DATABASE).unwrap();
    let args = std::env::var(PROBE_ARGS).unwrap_or_default();
    let state = write_lock_available(&database).await;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
        .unwrap();
    let record = format!("{state} {args}\n");
    file.write_all(record.as_bytes()).unwrap();
    let (code, message) = match std::env::var(PROBE_BEHAVIOR).as_deref() {
        Ok("git-not-repository") => (
            128,
            "fatal: not a git repository (or any of the parent directories): .git",
        ),
        Ok("missing-apple-tools") => (
            1,
            "xcode-select: note: No developer tools were found, requesting install.",
        ),
        _ => return,
    };
    writeln!(std::io::stderr(), "{message}").unwrap();
    std::process::exit(code);
}

/// 一行记录里的写锁状态（`free` / `busy`）。
#[cfg(unix)]
fn lock_state(line: &str) -> &str {
    line.split_whitespace().next().unwrap_or_default()
}

/// 一行记录里的调用参数（写锁状态之后的部分）。
#[cfg(unix)]
fn call_args(line: &str) -> &str {
    line.split_once(' ').map_or("", |(_, args)| args)
}

/// 另一连接尝试立刻取得写锁：成功即说明此刻没有写事务持有者。
async fn write_lock_available(database: &str) -> &'static str {
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(database)
                .busy_timeout(std::time::Duration::ZERO),
        )
        .await
        .unwrap();
    let mut connection = pool.acquire().await.unwrap();
    let acquired = sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut *connection)
        .await
        .is_ok();
    if acquired {
        sqlx::query("ROLLBACK")
            .execute(&mut *connection)
            .await
            .unwrap();
    }
    drop(connection);
    pool.close().await;
    if acquired {
        "free"
    } else {
        "busy"
    }
}

/// 子进程模式：以受控 PATH 执行一次完整准入（解析 + 绑定 + 取执行所有权 + 准入内复核）。
///
/// 这是 `session/new` 在存储层的形状：解析给出本次准入的观测，其余步骤只复核已记录
/// 证据。用例用它度量「一次准入的外部探测次数」。
#[tokio::test]
async fn test_worktree_registration_admission_child() {
    let Ok(database) = std::env::var(ADMISSION_DATABASE) else {
        return;
    };
    let cwd = std::env::var(ADMISSION_CWD).unwrap();
    let store = SqliteThreadStore::try_new(Path::new(&database))
        .await
        .unwrap();
    let workspace = store.resolve_workspace(Path::new(&cwd)).await.unwrap();
    let thread = store
        .create_bound_thread(
            ThreadMeta::new_at(cwd.as_str(), peri_time::now_wall()),
            &workspace,
        )
        .await
        .unwrap();
    // 准入内复核（host 的 validate_expected / acquire_for_load 第二道检查）：
    // 复核结果必须与本次准入解析出的工作区一致。
    let reasserted = store.reassert_session_binding(&thread).await.unwrap();
    assert_eq!(reasserted, workspace);
    let identity = store.reassert_session_binding(&thread).await.unwrap();
    assert_eq!(identity.cwd, workspace.cwd);
}

/// 子进程模式：只读历史访问——列表、消息、frozen 与绑定读取，复核身份的动作不在其中。
#[tokio::test]
async fn test_worktree_history_access_child() {
    let Ok(database) = std::env::var(HISTORY_DATABASE) else {
        return;
    };
    let thread = std::env::var(HISTORY_THREAD).unwrap();
    for read_only in [false, true] {
        let store = if read_only {
            SqliteThreadStore::open_existing_read_only(&database)
                .await
                .unwrap()
        } else {
            SqliteThreadStore::try_new(Path::new(&database))
                .await
                .unwrap()
        };
        let binding = store
            .load_session_binding(&thread)
            .await
            .unwrap()
            .expect("已登记会话必须能读到绑定");
        assert_eq!(store.load_meta(&thread).await.unwrap().id, thread);
        assert_eq!(store.load_messages(&thread).await.unwrap().len(), 1);
        assert!(store.load_frozen_snapshot(&thread).await.unwrap().is_none());
        let project = store
            .list_scoped_threads(&ScopedThreadQuery {
                scope: ThreadScope::Project(binding.project_id),
                cursor: None,
                limit: 10,
            })
            .await
            .unwrap();
        assert_eq!(project.entries.len(), 1);
        let logical_workspace_id: (String,) =
            sqlx::query_as("SELECT workspace_id FROM threads WHERE id = ?1")
                .bind(&thread)
                .fetch_one(&store.database.pool)
                .await
                .unwrap();
        let exact = store
            .list_scoped_threads(&ScopedThreadQuery {
                scope: ThreadScope::ExactDirectory {
                    workspace_id: logical_workspace_id.0.parse().unwrap(),
                    relative_cwd: binding.cwd_relative_to_workspace.clone(),
                },
                cursor: None,
                limit: 10,
            })
            .await
            .unwrap();
        assert_eq!(exact.entries.len(), 1);
    }
}

/// 子进程模式：已有会话恢复执行前的绑定复核（`session/resume` 的准入步骤）。
#[tokio::test]
async fn test_worktree_bound_session_validation_child() {
    let Ok(database) = std::env::var(VALIDATE_DATABASE) else {
        return;
    };
    let thread = std::env::var(VALIDATE_THREAD).unwrap();
    let cwd = std::env::var(VALIDATE_CWD).unwrap();
    let store = SqliteThreadStore::try_new(Path::new(&database))
        .await
        .unwrap();
    let workspace = store.validate_session_binding(&thread).await.unwrap();
    assert_eq!(workspace.cwd, tokio::fs::canonicalize(&cwd).await.unwrap());
}

/// [回归测试] 历史只读访问不依赖目录可用性，也不触发任何外部探测。
///
/// 列出会话、读取消息、读 frozen 与绑定是历史能力，不该因为目录身份发现而失败或被拖慢。
/// 假 Git 每次被调用都会在日志里记一行，用例要求只读访问前后行数不变——把发现引入列表
/// 路径会直接失败，而不是只能靠耗时观察。子进程运行前登记目录已被删除，因此读路径若引入
/// canonicalize / stat 之类的目录检查同样会失败。
#[cfg(unix)]
#[tokio::test]
async fn test_worktree_history_access_never_probes_git() {
    let directory = tempfile::tempdir().unwrap();
    let work = directory.path().join("plain-project");
    std::fs::create_dir(&work).unwrap();
    let (recorded, database) = probe_admission(directory.path(), &work, "git-not-repository", None);
    assert!(!recorded.is_empty(), "准入必须先真的调用过假 Git");
    let thread = bound_thread_id(&database).await;
    // 写入一条历史供只读访问读取；这一步在测量之前完成。
    let store = SqliteThreadStore::try_new(&database).await.unwrap();
    store
        .append_message(&thread, BaseMessage::human("bound history"))
        .await
        .unwrap();
    store.close().await;
    // 登记目录消失后历史仍必须可读：执行身份不可复核不等于历史不可访问。
    std::fs::remove_dir_all(&work).unwrap();

    let log = directory.path().join("probe.log");
    let before = std::fs::read_to_string(&log).unwrap().lines().count();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", HISTORY_CHILD, "--nocapture"])
        .env("PATH", directory.path().join("bin"))
        .env(PROBE_LOG, &log)
        .env(PROBE_DATABASE, &database)
        .env(PROBE_BEHAVIOR, "git-not-repository")
        .env(HISTORY_DATABASE, &database)
        .env(HISTORY_THREAD, &thread)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "只读历史访问子进程失败：{}",
        String::from_utf8_lossy(&output.stderr),
    );
    // 子进程提前返回（例如环境变量名写错）时，用例会变成没有覆盖读路径的空断言。
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("running 1 test"),
        "子进程必须真的执行了只读历史访问用例：{}",
        String::from_utf8_lossy(&output.stdout),
    );
    let after = std::fs::read_to_string(&log).unwrap().lines().count();
    assert_eq!(
        before, after,
        "历史只读访问不得调用 Git：调用次数 {before} → {after}",
    );
}

#[cfg(unix)]
fn shell_quote(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"))
}

/// 在父进程 PATH 里解析一个真实工具并写成绝对路径。
///
/// 假 Git 运行在受控 PATH（只有 bin 目录）下，脚本里按名字调用外部工具会找不到：
/// 那些工具的路径必须在生成脚本时定下来。
#[cfg(unix)]
fn real_tool(name: &str) -> std::path::PathBuf {
    let output = std::process::Command::new("sh")
        .args(["-c", &format!("command -v {name}")])
        .output()
        .unwrap();
    assert!(output.status.success(), "测试环境需要真实 {name}");
    std::path::PathBuf::from(String::from_utf8(output.stdout).unwrap().trim())
}

#[cfg(unix)]
fn real_git_path() -> std::path::PathBuf {
    real_tool("git")
}

#[cfg(unix)]
async fn binding_count(database: &Path) -> i64 {
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(SqliteConnectOptions::new().filename(database))
        .await
        .unwrap();
    let row: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM session_bindings")
        .fetch_one(&pool)
        .await
        .unwrap();
    pool.close().await;
    row.0
}

/// 读出准入子进程建立的绑定会话 ID，供只读访问子进程复用它读历史。
#[cfg(unix)]
async fn bound_thread_id(database: &Path) -> String {
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(SqliteConnectOptions::new().filename(database))
        .await
        .unwrap();
    let row: (String,) = sqlx::query_as("SELECT thread_id FROM session_bindings")
        .fetch_one(&pool)
        .await
        .unwrap();
    pool.close().await;
    row.0
}

/// 写出受控 PATH 下的假 Git，返回它的 bin 目录。
///
/// `sleep_ms` 是每次调用前的固定等待，用来把「等待阶段」变成可测量的时间线；
/// `real_git` 为 `None` 时假 Git 按 `PROBE_BEHAVIOR` 输出诊断并退出。
#[cfg(unix)]
fn write_probe_git(directory: &Path, sleep_ms: u64, real_git: Option<&Path>) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let shim = directory.join("bin");
    std::fs::create_dir(&shim).unwrap();
    let binary = std::env::current_exe().unwrap();
    // 假 Git 的 stdout 是发现过程解析的对象，测试框架的横幅不能混进去；
    // 角色扮演所需的 stderr 与退出码仍由子进程自己给出。
    let probe = format!(
        "{} --exact {PROBE_GIT_CHILD} --nocapture",
        shell_quote(&binary)
    );
    let sleep = if sleep_ms == 0 {
        String::new()
    } else {
        format!(
            "{} {}.{:03}\n",
            shell_quote(&real_tool("sleep")),
            sleep_ms / 1000,
            sleep_ms % 1000
        )
    };
    let script = match real_git {
        Some(real) => format!(
            "#!/bin/sh\n{sleep}{PROBE_ARGS}=\"$*\"\nexport {PROBE_ARGS}\n{probe} >/dev/null\nexec {} \"$@\"\n",
            shell_quote(real)
        ),
        None => format!(
            "#!/bin/sh\n{sleep}{PROBE_ARGS}=\"$*\"\nexport {PROBE_ARGS}\nexec {probe} >/dev/null\n"
        ),
    };
    let git = shim.join("git");
    std::fs::write(&git, script).unwrap();
    std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o755)).unwrap();
    shim
}

/// 受控 PATH 下一次准入子进程的命令；调用方决定同步等待还是边跑边观察。
#[cfg(unix)]
fn admission_command(
    shim: &Path,
    database: &Path,
    work: &Path,
    behavior: &str,
) -> std::process::Command {
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", ADMISSION_CHILD, "--nocapture"])
        .env("PATH", shim)
        .env(ADMISSION_DATABASE, database)
        .env(ADMISSION_CWD, work)
        .env(PROBE_LOG, database.parent().unwrap().join("probe.log"))
        .env(PROBE_DATABASE, database)
        .env(PROBE_BEHAVIOR, behavior);
    command
}

/// 以受控 PATH 跑一次准入子进程；失败留给调用方按用例语义断言。
#[cfg(unix)]
fn spawn_admission_child(
    shim: &Path,
    database: &Path,
    work: &Path,
    behavior: &str,
) -> std::process::Output {
    admission_command(shim, database, work, behavior)
        .output()
        .unwrap()
}

/// 在受控 PATH 下跑一次准入子进程，返回假 Git 记录的调用序列。
///
/// `real_git` 为 `None` 时假 Git 按 `behavior` 模拟诊断；为 `Some`
/// 时先记录再转交真实 Git，用于统计真实仓库下的调用次数。
#[cfg(unix)]
fn probe_admission(
    directory: &Path,
    work: &Path,
    behavior: &str,
    real_git: Option<&Path>,
) -> (Vec<String>, std::path::PathBuf) {
    let database = directory.join("threads.db");
    let shim = write_probe_git(directory, 0, real_git);
    let output = spawn_admission_child(&shim, &database, work, behavior);
    assert!(
        output.status.success(),
        "准入子进程失败：{}",
        String::from_utf8_lossy(&output.stderr),
    );
    (read_probe_log(directory), database)
}

/// 读出假 Git 的调用记录；文件不存在时返回空序列。
#[cfg(unix)]
fn read_probe_log(directory: &Path) -> Vec<String> {
    let log = directory.join("probe.log");
    match std::fs::read_to_string(log) {
        Ok(text) => text.lines().map(str::to_owned).collect(),
        Err(_) => Vec::new(),
    }
}

/// [回归测试] 准入的外部探测必须全部发生在写事务之外。
///
/// 上一版实现把完整 Git 发现放在 `BEGIN IMMEDIATE` 内，并在一次准入里重复多轮：
/// 写锁持有期间等待 Git 子进程，慢盘 / 慢 Git 会阻塞同一数据库上的其他 writer。
/// 假 Git 在每次被调用时尝试立刻取得写锁，把「探测是否在事务外」变成可断言的事实。
#[cfg(unix)]
#[tokio::test]
async fn test_worktree_registration_probes_filesystem_outside_write_lock() {
    let directory = tempfile::tempdir().unwrap();
    let work = directory.path().join("plain-project");
    std::fs::create_dir(&work).unwrap();
    let (recorded, database) = probe_admission(directory.path(), &work, "git-not-repository", None);
    assert!(
        !recorded.is_empty(),
        "假 Git 未被调用，用例没有覆盖准入路径"
    );
    assert!(
        recorded.iter().all(|line| lock_state(line) == "free"),
        "写事务持有期间不得执行外部探测，实际记录：{recorded:?}",
    );
    assert_eq!(
        recorded.len(),
        1,
        "目录模式一次准入只应观测一轮（准入解析）：{recorded:?}",
    );
    assert_eq!(
        binding_count(&database).await,
        1,
        "用例必须真的完成了一次登记"
    );
}

/// [回归测试] macOS 缺少开发工具时，新会话仍能登记、绑定并复核执行目录。
#[cfg(unix)]
#[tokio::test]
async fn test_worktree_admission_without_apple_developer_tools() {
    let directory = tempfile::tempdir().unwrap();
    let work = directory.path().join("plain-project");
    std::fs::create_dir(&work).unwrap();
    let (calls, database) = probe_admission(directory.path(), &work, "missing-apple-tools", None);
    assert_eq!(calls.len(), 1);
    assert!(call_args(&calls[0]).ends_with("rev-parse --is-inside-work-tree"));
    assert_eq!(binding_count(&database).await, 1);
}

/// [回归测试] 仓库模式一次准入的真实 Git 调用次数保持有界：一轮观测，三条命令。
#[cfg(unix)]
#[tokio::test]
async fn test_worktree_repository_registration_keeps_git_calls_bounded() {
    let repository = super::repository();
    let directory = tempfile::tempdir().unwrap();
    let (recorded, database) = probe_admission(
        directory.path(),
        repository.path(),
        "log-only",
        Some(&real_git_path()),
    );
    assert!(
        recorded.iter().all(|line| lock_state(line) == "free"),
        "写事务持有期间不得执行外部探测，实际记录：{recorded:?}",
    );
    assert_eq!(
        recorded.len(),
        3,
        "一次准入的 Git 调用次数应有界（一轮观测三条命令）：{recorded:?}",
    );
    assert_eq!(
        binding_count(&database).await,
        1,
        "用例必须真的完成了一次登记"
    );
}

/// [回归测试] 已有会话的恢复准入不启动任何外部探测。
///
/// 文件对象身份与 Git 布局不再参与准入：复核只读 SQL 关系并检查 cwd 可用，
/// 不会为 `session/resume` 叠加 Git 发现成本。
#[cfg(unix)]
#[tokio::test]
async fn test_worktree_bound_session_validation_never_probes_git() {
    let repository = super::repository();
    let directory = tempfile::tempdir().unwrap();
    let (recorded, database) = probe_admission(
        directory.path(),
        repository.path(),
        "log-only",
        Some(&real_git_path()),
    );
    assert_eq!(recorded.len(), 3, "准入本身是一轮观测：{recorded:?}");
    let thread = bound_thread_id(&database).await;

    let log = directory.path().join("probe.log");
    let before = std::fs::read_to_string(&log).unwrap().lines().count();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", VALIDATE_CHILD, "--nocapture"])
        .env("PATH", directory.path().join("bin"))
        .env(PROBE_LOG, &log)
        .env(PROBE_DATABASE, &database)
        .env(PROBE_BEHAVIOR, "log-only")
        .env(VALIDATE_DATABASE, &database)
        .env(VALIDATE_THREAD, &thread)
        .env(VALIDATE_CWD, repository.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "绑定复核子进程失败：{}",
        String::from_utf8_lossy(&output.stderr),
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("running 1 test"),
        "子进程必须真的执行了绑定复核用例：{}",
        String::from_utf8_lossy(&output.stdout),
    );
    let calls: Vec<String> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    let validation = &calls[before..];
    assert!(
        validation.is_empty(),
        "已有会话复核不得执行外部探测：{validation:?}",
    );
}

/// [回归测试] 慢 Git 的等待是被实测的：每次等待可归因到具体命令，且不在写事务内。
///
/// 假 Git 每次调用前固定等待 400ms，把「Git 慢」变成可测量的时间线：调用参数说明等待
/// 发生在哪个阶段（一轮 × 三条命令），到达时刻给出这些等待的真实分布。断言用实测值；
/// 代码允许的单次上限（5s × 3 次 = 15s）是静态最坏预算，不作为这里的耗时证据。
///
/// 慢响应下准入必须仍然成立（等待远小于单次超时，不能因为慢就失败），代价必须是可测量的
/// 等待，而不是被写事务挡住其他 writer。
#[cfg(unix)]
#[tokio::test]
async fn test_worktree_slow_git_wait_is_measured_per_call_outside_the_write_lock() {
    const SLEEP_MS: u64 = 400;
    const POLL_MS: u64 = 20;
    /// 一轮观测三条命令，准入一轮。
    const CALLS: u64 = 3;
    let repository = super::repository();
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("threads.db");
    let shim = write_probe_git(directory.path(), SLEEP_MS, Some(&real_git_path()));

    let started = Instant::now();
    let mut child = admission_command(&shim, &database, repository.path(), "log-only")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // 子进程运行期间轮询日志，按到达时刻记录每次调用；轮询间隔远小于固定等待，
    // 因此相邻到达的间隔就是上一个阶段真实的 Git 等待。
    let mut timeline: Vec<(Duration, String)> = Vec::new();
    while timeline.len() < CALLS as usize && started.elapsed() < Duration::from_secs(60) {
        let new_probe_lines = read_probe_log(directory.path())
            .into_iter()
            .skip(timeline.len());
        for line in new_probe_lines {
            timeline.push((started.elapsed(), line));
        }
        if child.try_wait().unwrap().is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(POLL_MS)).await;
    }
    let status = child.wait().unwrap();
    let measured = started.elapsed();
    let mut stdout = String::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut stdout)
        .unwrap();

    assert!(status.success(), "慢 Git 不得让准入失败：{stdout}");
    assert!(
        stdout.contains("running 1 test"),
        "子进程必须真的执行了准入用例：{stdout}",
    );
    assert_eq!(
        timeline.len(),
        CALLS as usize,
        "慢 Git 下的调用次数必须与快 Git 相同：{timeline:?}",
    );
    let expected = [
        "rev-parse --is-inside-work-tree",
        "rev-parse --show-toplevel --git-dir",
        "worktree list --porcelain -z",
    ];
    // 假 Git 收到的是完整命令行（`-C <cwd>` 在内），去掉前缀后比对命令本身。
    let prefix = format!(
        "-C {} ",
        std::fs::canonicalize(repository.path()).unwrap().display()
    );
    let phases: Vec<String> = timeline
        .iter()
        .map(|(_, line)| {
            call_args(line)
                .trim_start_matches(prefix.as_str())
                .to_owned()
        })
        .collect();
    assert_eq!(phases, expected, "等待阶段必须对应到具体命令：{timeline:?}",);
    assert!(
        timeline.iter().all(|(_, line)| lock_state(line) == "free"),
        "慢 Git 的等待不得落在写事务内：{timeline:?}",
    );

    let span = timeline.last().unwrap().0 - timeline[0].0;
    println!(
        "慢 Git 实测：准入总耗时 {measured:?}，首次到末次调用 {span:?}，固定等待 {SLEEP_MS}ms × {CALLS}"
    );
    for (offset, line) in &timeline {
        println!("  {offset:>12.3?}  {line}");
    }
    // 每次调用的额外开销必须远小于单次超时预算：相邻两次调用之间只能有上一次调用的
    // 固定等待加上很小的开销。子进程启动与数据库打开发生在首次调用之前，不属于任何
    // 一次调用，因此不参与这条判定（否则用例会把启动耗时当成探测开销）。
    const OVERHEAD_MS: u64 = 2_000;
    for window in timeline.windows(2) {
        let gap = window[1].0 - window[0].0;
        assert!(
            gap < Duration::from_millis(SLEEP_MS + OVERHEAD_MS),
            "相邻调用间隔 {gap:?} 超出固定等待 {SLEEP_MS}ms 加开销上限：{timeline:?}",
        );
    }
    // 等待分布的下限：首次到末次之间有 CALLS - 1 段固定等待。
    let floor = Duration::from_millis(SLEEP_MS * (CALLS - 1));
    assert!(
        span >= floor,
        "首次到末次调用只有 {span:?}（下限 {floor:?}），等待没有分布在整条时间线上：{timeline:?}",
    );
}
