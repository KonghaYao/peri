//! `peri ssh`: 按标准流程配置免密 SSH 登录。
//!
//! 顺序与 `setup-ssh.sh` 对齐：准备 `~/.ssh` → 生成或复用密钥 → 安装公钥 →
//! 追加 `~/.ssh/config` Host 块 → 验证免密登录。外部命令全部以参数数组传入，
//! 不拼接 shell 字符串；HOME 与 PATH 由调用方注入，测试不触碰真实环境。

use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, IsTerminal, Write};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, bail, ensure};
use clap::{Args, CommandFactory, Parser};

use super::startup::{malformed_argv_requests, validate_cli};
use super::{Cli, Commands};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Target {
    user: String,
    host: String,
}

impl Target {
    fn address(&self) -> String {
        format!("{}@{}", self.user, self.host)
    }
}

#[derive(Debug, Args)]
pub(super) struct SshArgs {
    /// 目标主机，格式 user@host
    #[arg(value_name = "user@host", value_parser = parse_target)]
    target: Target,
    /// SSH 端口，默认 22
    #[arg(short = 'p', long = "port", default_value_t = 22, value_parser = parse_port)]
    port: u16,
    /// 本地别名（~/.ssh/config 的 Host）；未提供时交互输入
    #[arg(short = 'a', long = "alias", value_parser = parse_alias)]
    alias: Option<String>,
    /// 本地密钥文件名，默认 id_ed25519_<alias>
    #[arg(short = 'k', long = "key", value_parser = parse_key_name)]
    key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Request {
    target: Target,
    port: u16,
    alias: Option<String>,
    key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Options {
    target: Target,
    port: u16,
    alias: String,
    key_name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SetupOutcome {
    verified: bool,
}

#[derive(Debug, PartialEq, Eq)]
struct EffectiveEndpoint {
    hostname: String,
    user: String,
    port: u16,
}

static CONFIG_TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

impl SshArgs {
    fn into_request(self) -> Result<Request> {
        let SshArgs {
            target,
            port,
            alias,
            key,
        } = self;
        ensure!(port > 0, "端口必须在 1-65535 之间");
        Ok(Request {
            target,
            port,
            alias,
            key,
        })
    }
}

impl Request {
    fn resolve_explicit(&self) -> Result<Options> {
        let alias = self.alias.clone().context("未提供 --alias，无法解析别名")?;
        self.resolve_with_alias(alias)
    }

    fn resolve_with_alias(&self, alias: String) -> Result<Options> {
        resolve_options(self.target.clone(), self.port, alias, self.key.clone())
    }
}

fn resolve_options(
    target: Target,
    port: u16,
    alias: String,
    key: Option<String>,
) -> Result<Options> {
    ensure!(port > 0, "端口必须在 1-65535 之间");
    validate_alias(&alias).map_err(anyhow::Error::msg)?;
    let key_name = key
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| format!("id_ed25519_{alias}"));
    validate_key_name(&key_name).map_err(anyhow::Error::msg)?;
    Ok(Options {
        target,
        port,
        alias,
        key_name,
    })
}

pub(super) fn parse_target(value: &str) -> std::result::Result<Target, String> {
    let Some((user, host)) = value.split_once('@') else {
        return Err("参数格式应为 user@host，例如 user@example.com".into());
    };
    if user.is_empty() || host.is_empty() || host.contains('@') {
        return Err("参数格式应为 user@host，例如 user@example.com".into());
    }
    validate_token("用户名", user)?;
    // OpenSSH 10.0 起 User 会展开 %% 令牌，旧版不会；含 % 的用户名无法跨版本安全写入配置。
    if user.contains('%') {
        return Err("用户名不能包含 '%'：不同 OpenSSH 版本对 User 的百分号展开行为不一致".into());
    }
    validate_token("主机名", host)?;
    Ok(Target {
        user: user.to_owned(),
        host: host.to_owned(),
    })
}

fn parse_port(value: &str) -> std::result::Result<u16, String> {
    let port: u16 = value
        .parse()
        .map_err(|_| format!("端口必须是 1-65535 的数字: {value}"))?;
    if port == 0 {
        return Err("端口必须在 1-65535 之间".into());
    }
    Ok(port)
}

fn parse_alias(value: &str) -> std::result::Result<String, String> {
    validate_alias(value)?;
    Ok(value.to_owned())
}

fn parse_key_name(value: &str) -> std::result::Result<String, String> {
    if value.is_empty() {
        return Ok(String::new());
    }
    validate_key_name(value)?;
    Ok(value.to_owned())
}

fn validate_token(label: &str, value: &str) -> std::result::Result<(), String> {
    if value.is_empty() {
        return Err(format!("{label}不能为空"));
    }
    if value.starts_with('-') {
        return Err(format!("{label}不能以 '-' 开头"));
    }
    if value
        .chars()
        .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(format!("{label}不能包含空白或控制字符: {value:?}"));
    }
    Ok(())
}

fn validate_alias(value: &str) -> std::result::Result<(), String> {
    validate_token("别名", value)?;
    // Host 行是 OpenSSH 模式语法，且别名会作为 ssh 目标；只允许主机名字符。
    if !value
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-' | '+'))
    {
        return Err(format!(
            "别名只能包含 ASCII 字母、数字、'.'、'_'、'-' 或 '+': {value:?}"
        ));
    }
    Ok(())
}

fn validate_key_name(value: &str) -> std::result::Result<(), String> {
    validate_token("密钥文件名", value)?;
    if value == "." || value == ".." || value.contains('/') || value.contains('\\') {
        return Err("密钥文件名不能包含路径分隔符".into());
    }
    // 这些名称属于 ~/.ssh 下的固定文件，复用会覆盖或破坏 SSH 配置。
    if [
        "config",
        "authorized_keys",
        "known_hosts",
        "known_hosts.old",
    ]
    .iter()
    .any(|reserved| value.eq_ignore_ascii_case(reserved))
    {
        return Err(format!("密钥文件名不能使用 SSH 保留文件: {value}"));
    }
    Ok(())
}

pub(super) fn try_run_before_configuration(args: &[OsString]) -> Option<Result<()>> {
    let parsed = Cli::try_parse_from(args);
    let requested = match &parsed {
        Ok(cli) => matches!(cli.command, Some(Commands::Ssh(_))),
        Err(_) => malformed_argv_requests(args, "ssh", "ssh"),
    };
    if !requested {
        return None;
    }
    let cli = match parsed {
        Ok(cli) => cli,
        Err(error) => error.exit(),
    };
    if let Err(message) = validate_cli(&cli) {
        Cli::command()
            .error(clap::error::ErrorKind::ArgumentConflict, message)
            .exit();
    }
    match cli.command {
        Some(Commands::Ssh(args)) => Some(run(args)),
        _ => unreachable!("argv_requests_ssh guarantees an ssh subcommand"),
    }
}

pub(super) fn run(args: SshArgs) -> Result<()> {
    let request = args.into_request()?;
    let home = dirs::home_dir().context("无法确定用户主目录")?;
    let options = if request.alias.is_some() {
        request.resolve_explicit()?
    } else {
        resolve_interactive_alias(&request, &home)?
    };
    let outcome = setup(&options, &home, None)?;
    if outcome.verified {
        println!();
        println!("✅ 成功！现在可以直接: ssh {}", options.alias);
        Ok(())
    } else {
        println!();
        println!("⚠️  免密登录未成功，请手动排查：");
        println!("    ssh -v {}", options.alias);
        let _ = io::stdout().flush();
        std::process::exit(1);
    }
}

fn resolve_interactive_alias(request: &Request, home: &Path) -> Result<Options> {
    let stdin = io::stdin();
    let interactive = stdin.is_terminal();
    let mut input = stdin.lock();
    let stdout = io::stdout();
    let mut output = stdout.lock();
    resolve_alias_from_input(request, home, None, interactive, &mut input, &mut output)
}

fn resolve_alias_from_input(
    request: &Request,
    home: &Path,
    path: Option<&OsStr>,
    interactive: bool,
    input: &mut dyn BufRead,
    output: &mut dyn Write,
) -> Result<Options> {
    if !interactive {
        bail!("未提供 --alias，且 stdin 不是交互终端；请使用 --alias <name> 指定这台机器的别名");
    }
    let config_path = home.join(".ssh").join("config");
    loop {
        writeln!(
            output,
            "请输入这台机器的别名（用于 ~/.ssh/config 的 Host）:"
        )?;
        output.flush()?;
        let mut line = String::new();
        let read = input.read_line(&mut line).context("读取别名输入失败")?;
        if read == 0 {
            bail!("未输入别名，已取消");
        }
        let alias = line.trim();
        if alias.is_empty() {
            writeln!(output, "别名不能为空，请重新输入")?;
            continue;
        }
        let options = match request.resolve_with_alias(alias.to_owned()) {
            Ok(options) => options,
            Err(error) => {
                writeln!(output, "{error}，请重新输入")?;
                continue;
            }
        };
        let (_, existing) = read_ssh_config(&config_path)?;
        // 交互预检识别 Host 关键字的合法变体；显式 --alias 仍保持仅精确匹配的追加语义。
        if existing
            .as_deref()
            .is_some_and(|content| declares_host_alias(content, &options.alias))
        {
            writeln!(
                output,
                "别名 {:?} 已存在于 {}，请更换一个不冲突的别名",
                options.alias,
                config_path.display()
            )?;
            continue;
        }
        if let Some(conflict) =
            preflight_alias_resolution(&options, existing.as_deref(), home, path)?
        {
            writeln!(output, "{conflict}")?;
            continue;
        }
        return Ok(options);
    }
}

fn preflight_alias_resolution(
    options: &Options,
    existing: Option<&str>,
    home: &Path,
    path: Option<&OsStr>,
) -> Result<Option<String>> {
    let key_path = home.join(".ssh").join(&options.key_name);
    let block = host_block(options, &key_path)?;
    let mut content = existing.unwrap_or_default().to_owned();
    content.push_str(&block);
    let mut temp = tempfile::Builder::new()
        .prefix("peri-ssh-config-")
        .tempfile()
        .context("无法创建临时 SSH 配置")?;
    temp.write_all(content.as_bytes())
        .context("无法写入临时 SSH 配置")?;
    temp.flush().context("无法写入临时 SSH 配置")?;
    set_mode(temp.path(), 0o600).context("无法设置临时 SSH 配置权限")?;
    let effective = resolve_effective_endpoint(options, Some(temp.path()), home, path)?;
    match ensure_alias_matches(options, &effective) {
        Ok(()) => Ok(None),
        Err(error) => Ok(Some(format!("{error:#}"))),
    }
}

fn setup(options: &Options, home: &Path, path: Option<&OsStr>) -> Result<SetupOutcome> {
    let ssh_dir = home.join(".ssh");
    let key_path = ssh_dir.join(&options.key_name);
    let pub_path = ssh_dir.join(format!("{}.pub", options.key_name));
    let config_path = ssh_dir.join("config");
    let address = options.target.address();
    let block = host_block(options, &key_path)?;

    println!("==> 目标: {address}:{}", options.port);
    println!("==> 别名: {}", options.alias);
    println!("==> 密钥: {}", key_path.display());
    println!();

    println!("==> 1. 准备 ~/.ssh 目录");
    fs::create_dir_all(&ssh_dir).with_context(|| format!("无法创建目录 {}", ssh_dir.display()))?;
    set_mode(&ssh_dir, 0o700).with_context(|| format!("无法设置目录权限 {}", ssh_dir.display()))?;

    println!("==> 2. 生成密钥");
    if key_path.exists() {
        println!("    已存在: {}，跳过生成", key_path.display());
    } else {
        ensure!(
            !pub_path.exists(),
            "公钥文件已存在但私钥缺失: {}，请先确认或移除该公钥",
            pub_path.display()
        );
        let status = command("ssh-keygen", home, path)
            .args(["-t", "ed25519", "-f"])
            .arg(&key_path)
            .args(["-C", address.as_str(), "-N", ""])
            .status()
            .context("无法运行 ssh-keygen")?;
        if !status.success() {
            bail!("ssh-keygen 失败（退出码 {}）", exit_label(status));
        }
        println!("    已生成: {}", key_path.display());
    }
    set_mode(&key_path, 0o600)
        .with_context(|| format!("无法设置密钥权限 {}", key_path.display()))?;
    ensure!(pub_path.is_file(), "公钥文件不存在: {}", pub_path.display());
    set_mode(&pub_path, 0o644)
        .with_context(|| format!("无法设置公钥权限 {}", pub_path.display()))?;

    println!("==> 3. 安装公钥到远程服务器");
    let port = options.port.to_string();
    let status = command("ssh-copy-id", home, path)
        .arg("-i")
        .arg(&pub_path)
        .arg("-p")
        .arg(&port)
        .arg(&address)
        .status()
        .context("无法运行 ssh-copy-id")?;
    if !status.success() {
        bail!("安装公钥失败：ssh-copy-id 退出码 {}", exit_label(status));
    }

    println!("==> 4. 写入 ~/.ssh/config");
    let _config_lock = lock_ssh_config(&ssh_dir)?;
    let (config_target, existing) = read_ssh_config(&config_path)?;
    let written_content = if existing
        .as_deref()
        .is_some_and(|content| has_host_alias(content, &options.alias))
    {
        println!("    已存在 Host {}，跳过", options.alias);
        set_mode(&config_target, 0o600)
            .with_context(|| format!("无法设置配置权限 {}", config_path.display()))?;
        None
    } else {
        let mut updated = existing.clone().unwrap_or_default();
        updated.push_str(&block);
        if !write_ssh_config_atomic(&config_target, updated.as_bytes(), existing.as_deref())
            .with_context(|| format!("无法写入 {}", config_path.display()))?
        {
            bail!("{} 在写入前被其他进程修改，请重试", config_path.display());
        }
        println!("    已写入 Host {}", options.alias);
        Some(updated)
    };

    if let Err(error) = verify_alias_resolution(options, home, path) {
        if let Some(expected) = written_content.as_deref()
            && let Err(rollback_error) =
                rollback_ssh_config(&config_target, existing.as_deref(), expected)
        {
            return Err(error.context(format!(
                "回滚 {} 失败: {rollback_error}",
                config_path.display()
            )));
        }
        return Err(error);
    }

    println!("==> 5. 测试免密登录");
    let verified = command("ssh", home, path)
        .args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=5"])
        .arg(&options.alias)
        .arg("echo OK")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .context("无法运行 ssh")?
        .success();
    Ok(SetupOutcome { verified })
}

fn verify_alias_resolution(options: &Options, home: &Path, path: Option<&OsStr>) -> Result<()> {
    let effective = resolve_effective_endpoint(options, None, home, path)?;
    ensure_alias_matches(options, &effective)
}

fn resolve_effective_endpoint(
    options: &Options,
    config: Option<&Path>,
    home: &Path,
    path: Option<&OsStr>,
) -> Result<EffectiveEndpoint> {
    let mut ssh = command("ssh", home, path);
    if let Some(config) = config {
        ssh.arg("-F").arg(config);
    }
    let output = ssh
        .arg("-G")
        .arg(&options.alias)
        .stdin(Stdio::null())
        .output()
        .context("无法运行 ssh -G 校验别名配置")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stderr = stderr.trim();
        if stderr.is_empty() {
            bail!(
                "ssh -G {} 失败（退出码 {}）",
                options.alias,
                exit_label(output.status)
            );
        }
        bail!(
            "ssh -G {} 失败（退出码 {}）: {}",
            options.alias,
            exit_label(output.status),
            stderr
        );
    }
    let stdout = String::from_utf8(output.stdout)
        .with_context(|| format!("ssh -G {} 输出不是有效 UTF-8", options.alias))?;
    parse_ssh_g_resolution(&stdout)
        .with_context(|| format!("无法解析 ssh -G {} 的输出", options.alias))
}

fn host_block(options: &Options, key_path: &Path) -> Result<String> {
    let identity_file = ssh_config_identity_file(key_path)?;
    let host_name = ssh_config_value("主机名", &options.target.host)?;
    let user = ssh_config_value("用户名", &options.target.user)?;
    Ok(format!(
        "\nHost {}\n    HostName {}\n    User {}\n    Port {}\n    IdentityFile {}\n    IdentitiesOnly yes\n",
        options.alias, host_name, user, options.port, identity_file,
    ))
}

fn parse_ssh_g_resolution(output: &str) -> Result<EffectiveEndpoint> {
    let mut hostname = None;
    let mut user = None;
    let mut port = None;
    for line in output.lines() {
        let mut parts = line.split_whitespace();
        let Some(key) = parts.next() else {
            continue;
        };
        let key = key.to_ascii_lowercase();
        if !matches!(key.as_str(), "hostname" | "user" | "port") {
            continue;
        }
        let Some(value) = parts.next() else {
            bail!("{key} 行缺少值");
        };
        if parts.next().is_some() {
            bail!("{key} 行包含多余字段: {line:?}");
        }
        let slot = match key.as_str() {
            "hostname" => &mut hostname,
            "user" => &mut user,
            "port" => &mut port,
            _ => unreachable!("matched above"),
        };
        if slot.is_some() {
            bail!("{key} 行重复");
        }
        *slot = Some(value.to_owned());
    }
    let hostname = hostname.context("缺少 hostname 行")?;
    let user = user.context("缺少 user 行")?;
    let port_text = port.context("缺少 port 行")?;
    let port: u16 = port_text
        .parse()
        .with_context(|| format!("port 值无效: {port_text:?}"))?;
    ensure!(port > 0, "port 值无效: 0");
    Ok(EffectiveEndpoint {
        hostname,
        user,
        port,
    })
}

fn ensure_alias_matches(options: &Options, effective: &EffectiveEndpoint) -> Result<()> {
    let mut mismatches = Vec::new();
    if !hostname_matches(&options.target.host, &effective.hostname) {
        mismatches.push(format!(
            "HostName 解析为 {}（期望 {}）",
            effective.hostname, options.target.host
        ));
    }
    if effective.user != options.target.user {
        mismatches.push(format!(
            "User 解析为 {}（期望 {}）",
            effective.user, options.target.user
        ));
    }
    if effective.port != options.port {
        mismatches.push(format!(
            "Port 解析为 {}（期望 {}）",
            effective.port, options.port
        ));
    }
    if mismatches.is_empty() {
        return Ok(());
    }
    bail!(
        "别名 {:?} 实际解析为 {}@{}:{}，与请求的 {}@{}:{} 不一致（{}）；请更换不冲突的别名，或修正 ~/.ssh/config 中的已有配置",
        options.alias,
        effective.user,
        effective.hostname,
        effective.port,
        options.target.user,
        options.target.host,
        options.port,
        mismatches.join("，"),
    )
}

fn hostname_matches(requested: &str, effective: &str) -> bool {
    let (requested_address, requested_scope) = split_ipv6_scope(requested);
    let (effective_address, effective_scope) = split_ipv6_scope(effective);
    if requested_scope != effective_scope {
        return false;
    }
    if let (Ok(requested_ip), Ok(effective_ip)) = (
        requested_address.parse::<IpAddr>(),
        effective_address.parse::<IpAddr>(),
    ) {
        return requested_ip == effective_ip;
    }
    requested_address.eq_ignore_ascii_case(effective_address)
}

fn split_ipv6_scope(host: &str) -> (&str, Option<&str>) {
    if let Some((address, scope)) = host.split_once('%')
        && address.contains(':')
    {
        return (address, Some(scope));
    }
    (host, None)
}

fn lock_ssh_config(ssh_dir: &Path) -> Result<File> {
    let lock_path = ssh_dir.join(".config.lock");
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)
        .with_context(|| format!("无法打开配置锁 {}", lock_path.display()))?;
    set_mode(&lock_path, 0o600)
        .with_context(|| format!("无法设置配置锁权限 {}", lock_path.display()))?;
    file.try_lock().with_context(|| {
        format!(
            "另一个 peri ssh 正在更新 {}，请稍后重试",
            ssh_dir.join("config").display()
        )
    })?;
    Ok(file)
}

fn resolve_ssh_config_target(config_path: &Path) -> Result<PathBuf> {
    match fs::symlink_metadata(config_path) {
        Ok(metadata) if metadata.file_type().is_symlink() => match fs::metadata(config_path) {
            Ok(target) if target.is_file() => fs::canonicalize(config_path)
                .with_context(|| format!("无法解析符号链接 {}", config_path.display())),
            Ok(_) => bail!("{} 指向的不是普通文件", config_path.display()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                bail!(
                    "{} 是指向不存在目标的符号链接，请先修复或移除它",
                    config_path.display()
                );
            }
            Err(error) => Err(error)
                .with_context(|| format!("无法读取符号链接目标 {}", config_path.display())),
        },
        Ok(metadata) if metadata.is_file() => Ok(config_path.to_path_buf()),
        Ok(_) => bail!("{} 不是普通文件", config_path.display()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(config_path.to_path_buf()),
        Err(error) => Err(error).with_context(|| format!("无法读取 {}", config_path.display())),
    }
}

fn read_ssh_config(config_path: &Path) -> Result<(PathBuf, Option<String>)> {
    let target = resolve_ssh_config_target(config_path)?;
    let content = match fs::read_to_string(&target) {
        Ok(content) => Some(content),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(error).with_context(|| format!("无法读取 {}", config_path.display()));
        }
    };
    Ok((target, content))
}

fn write_ssh_config_atomic(path: &Path, content: &[u8], expected: Option<&str>) -> Result<bool> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .with_context(|| format!("无效的配置文件路径: {}", path.display()))?;
    let sequence = CONFIG_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut temp_name = OsString::from(".");
    temp_name.push(file_name);
    temp_name.push(format!(".tmp-{}-{sequence}", std::process::id()));
    let temp_path = parent.join(temp_name);

    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp_path)
        .with_context(|| format!("无法创建临时配置 {}", temp_path.display()))?;
    let write_result = file
        .write_all(content)
        .with_context(|| format!("无法写入临时配置 {}", temp_path.display()));
    drop(file);
    if let Err(error) = write_result {
        let _ = fs::remove_file(&temp_path);
        return Err(error);
    }
    if let Err(error) = set_mode(&temp_path, 0o600)
        .with_context(|| format!("无法设置临时配置权限 {}", temp_path.display()))
    {
        let _ = fs::remove_file(&temp_path);
        return Err(error);
    }
    let current = match fs::read_to_string(path) {
        Ok(content) => Some(content),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => {
            let _ = fs::remove_file(&temp_path);
            return Err(error).with_context(|| format!("无法读取 {}", path.display()));
        }
    };
    if current.as_deref() != expected {
        let _ = fs::remove_file(&temp_path);
        return Ok(false);
    }
    if let Err(error) =
        fs::rename(&temp_path, path).with_context(|| format!("无法替换配置 {}", path.display()))
    {
        let _ = fs::remove_file(&temp_path);
        return Err(error);
    }
    Ok(true)
}

fn rollback_ssh_config(path: &Path, original: Option<&str>, expected: &str) -> Result<()> {
    for _ in 0..3 {
        let current = match fs::read_to_string(path) {
            Ok(content) => content,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                return Err(error).with_context(|| format!("无法读取 {}", path.display()));
            }
        };
        if current == expected {
            return match original {
                Some(content) => {
                    if write_ssh_config_atomic(path, content.as_bytes(), Some(&current))? {
                        Ok(())
                    } else {
                        continue;
                    }
                }
                None => {
                    let latest = match fs::read_to_string(path) {
                        Ok(content) => content,
                        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
                        Err(error) => {
                            return Err(error)
                                .with_context(|| format!("无法读取 {}", path.display()));
                        }
                    };
                    if latest != current {
                        continue;
                    }
                    remove_ssh_config(path)?;
                    return Ok(());
                }
            };
        }
        let Some(appended) = current.strip_prefix(expected) else {
            // 其他进程已改写配置：保留其改动，避免用旧快照覆盖。
            return Ok(());
        };
        let mut restored = original.unwrap_or("").to_owned();
        restored.push_str(appended);
        if write_ssh_config_atomic(path, restored.as_bytes(), Some(&current))? {
            return Ok(());
        }
    }
    Ok(())
}

fn remove_ssh_config(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("无法删除 {}", path.display())),
    }
}

fn command(program: &str, home: &Path, path: Option<&OsStr>) -> Command {
    let mut command = Command::new(program);
    command.env("HOME", home);
    if let Some(path) = path {
        command.env("PATH", path);
    }
    command
}

fn exit_label(status: ExitStatus) -> String {
    status
        .code()
        .map_or_else(|| "信号终止".to_owned(), |code| code.to_string())
}

fn ssh_config_value(label: &str, value: &str) -> Result<String> {
    if value.chars().any(char::is_control) {
        bail!("{label}包含控制字符，无法写入 ~/.ssh/config");
    }
    // OpenSSH 会在 HostName/User/IdentityFile 等值中展开 % 标记；字面量需要写成 %%。
    let escaped = value.replace('%', "%%");
    let needs_quotes = escaped
        .chars()
        .any(|ch| ch.is_whitespace() || matches!(ch, '"' | '\'' | '\\' | '#'));
    if !needs_quotes {
        return Ok(escaped);
    }
    let mut quoted = String::with_capacity(escaped.len() + 2);
    quoted.push('"');
    for ch in escaped.chars() {
        if matches!(ch, '"' | '\\') {
            quoted.push('\\');
        }
        quoted.push(ch);
    }
    quoted.push('"');
    Ok(quoted)
}

fn ssh_config_identity_file(path: &Path) -> Result<String> {
    let text = path
        .to_str()
        .with_context(|| format!("密钥路径不是有效 UTF-8: {}", path.display()))?;
    if text.contains("${") {
        bail!("密钥路径包含 OpenSSH 环境变量表达式（${{...}}），无法写入 ~/.ssh/config");
    }
    ssh_config_value("密钥路径", text)
}

fn has_host_alias(config: &str, alias: &str) -> bool {
    config.lines().any(|line| {
        let Some(rest) = line.strip_prefix("Host") else {
            return false;
        };
        rest.chars().next().is_some_and(char::is_whitespace) && rest.trim_start() == alias
    })
}

fn declares_host_alias(config: &str, alias: &str) -> bool {
    config.lines().any(|line| {
        let line = line.trim_start();
        let keyword_end = line
            .find(|ch: char| ch.is_whitespace() || ch == '=')
            .unwrap_or(line.len());
        let (keyword, rest) = line.split_at(keyword_end);
        if !keyword.eq_ignore_ascii_case("host") {
            return false;
        }
        let rest = rest.trim_start();
        let rest = rest.strip_prefix('=').unwrap_or(rest);
        rest.split_whitespace()
            .take_while(|part| !part.starts_with('#'))
            .any(|pattern| {
                pattern
                    .strip_prefix('"')
                    .and_then(|pattern| pattern.strip_suffix('"'))
                    .unwrap_or(pattern)
                    == alias
            })
    })
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
#[path = "cli_ssh_test.rs"]
mod tests;
