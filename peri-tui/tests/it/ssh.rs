//! `peri ssh` 进程级验证：隔离 HOME 与 PATH，不触碰真实 ssh 或主目录。

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;

const KEYGEN_BODY: &str = r#"key=""
comment=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    -f) key="$2"; shift 2 ;;
    -C) comment="$2"; shift 2 ;;
    *) shift ;;
  esac
done
if [ -n "$key" ] && [ ! -f "$key" ]; then
  printf 'FAKE PRIVATE KEY\n' > "$key"
  printf 'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFAKE %s\n' "$comment" > "$key.pub"
fi
exit 0"#;

const SSH_BODY: &str = r#"config=""
if [ "${1:-}" = "-F" ]; then
  config="${2:-}"
  shift 2
fi
if [ "${1:-}" = "-G" ]; then
  if [ -n "$config" ] && [ -f "$config" ]; then
    while IFS= read -r line || [ -n "$line" ]; do
      printf '%s\n' "$line"
    done < "$config" > "$HOME/.fake_ssh_last_config"
  fi
  alias=""
  for arg in "$@"; do alias="$arg"; done
  if [ -f "$HOME/.fake_ssh_g_exit" ]; then
    IFS= read -r code < "$HOME/.fake_ssh_g_exit"
    exit "$code"
  fi
  output="$HOME/.fake_ssh_g_output"
  if [ -n "$alias" ] && [ -f "$HOME/.fake_ssh_g_output.$alias" ]; then
    output="$HOME/.fake_ssh_g_output.$alias"
  fi
  if [ -f "$output" ]; then
    while IFS= read -r line || [ -n "$line" ]; do
      printf '%s\n' "$line"
    done < "$output"
  fi
  exit 0
fi
if [ -f "$HOME/.fake_ssh_probe_exit" ]; then
  IFS= read -r code < "$HOME/.fake_ssh_probe_exit"
  exit "$code"
fi
exit 0"#;

struct Fixture {
    _temp: TempDir,
    home: PathBuf,
    bin: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = TempDir::new().expect("create isolated temp directory");
        let home = temp.path().join("home");
        let bin = temp.path().join("bin");
        fs::create_dir_all(&home).expect("create isolated home");
        fs::create_dir_all(&bin).expect("create fake bin directory");
        let fixture = Self {
            _temp: temp,
            home,
            bin,
        };
        fixture.install("ssh-keygen", KEYGEN_BODY);
        fixture.install_exit("ssh-copy-id", 0);
        fixture.install("ssh", SSH_BODY);
        fixture.set_ssh_g_output("hostname example.test\nuser deploy\nport 22\n");
        fixture
    }

    fn set_ssh_g_output(&self, output: &str) {
        fs::write(self.home.join(".fake_ssh_g_output"), output).expect("write fake ssh -G output");
    }

    fn set_ssh_g_output_for(&self, alias: &str, output: &str) {
        fs::write(
            self.home.join(format!(".fake_ssh_g_output.{alias}")),
            output,
        )
        .expect("write fake ssh -G output for alias");
    }

    fn set_ssh_g_exit(&self, code: i32) {
        fs::write(self.home.join(".fake_ssh_g_exit"), format!("{code}\n"))
            .expect("write fake ssh -G exit code");
    }

    fn set_probe_exit(&self, code: i32) {
        fs::write(self.home.join(".fake_ssh_probe_exit"), format!("{code}\n"))
            .expect("write fake ssh probe exit code");
    }

    fn install(&self, name: &str, body: &str) {
        let log_path = self.bin.join("invocations.log");
        let log = shell_quote(&log_path.to_string_lossy());
        let script = format!(
            "#!/bin/sh\nset -eu\n{{ printf '{name}'; for arg in \"$@\"; do printf ' [%s]' \"$arg\"; done; printf '\\n'; }} >> {log}\n{body}\n"
        );
        let path = self.bin.join(name);
        fs::write(&path, script).expect("write fake executable");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755))
            .expect("mark fake executable");
    }

    fn fail(&self, name: &str, code: i32) {
        self.install_exit(name, code);
    }

    fn install_exit(&self, name: &str, code: i32) {
        self.install(name, &format!("exit {code}"));
    }

    fn run_raw(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_peri"))
            .current_dir(&self.home)
            .env("HOME", &self.home)
            .env("PATH", &self.bin)
            .env_remove("PERI_CONFIG_FILE")
            .env_remove("OSC7577_TOKEN")
            .args(args)
            .output()
            .expect("run peri with isolated environment")
    }

    fn run_raw_with_tty_input(&self, args: &[&str], input: &str) -> Output {
        use std::fs::File;
        use std::io::Write;
        use std::os::fd::{FromRawFd, OwnedFd};
        use std::process::Stdio;

        let mut master_fd = -1;
        let mut slave_fd = -1;
        // SAFETY: openpty writes two fresh descriptors on success; the pointers are valid stack slots.
        let opened = unsafe {
            libc::openpty(
                &mut master_fd,
                &mut slave_fd,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        assert_eq!(opened, 0, "openpty: {}", std::io::Error::last_os_error());
        // SAFETY: openpty returned fresh descriptors, each owned exactly once.
        let master = unsafe { OwnedFd::from_raw_fd(master_fd) };
        // SAFETY: openpty returned fresh descriptors, each owned exactly once.
        let slave = unsafe { OwnedFd::from_raw_fd(slave_fd) };
        let mut command = Command::new(env!("CARGO_BIN_EXE_peri"));
        command
            .current_dir(&self.home)
            .env("HOME", &self.home)
            .env("PATH", &self.bin)
            .env_remove("PERI_CONFIG_FILE")
            .env_remove("OSC7577_TOKEN")
            .args(args)
            .stdin(Stdio::from(File::from(slave)))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let child = command
            .spawn()
            .expect("run peri with isolated environment and pty stdin");
        drop(command);
        let mut master = File::from(master);
        master.write_all(input.as_bytes()).expect("write pty input");
        master.write_all(&[0x04]).expect("write pty EOF");
        child
            .wait_with_output()
            .expect("wait for peri with pty stdin")
    }

    fn run(&self, args: &[&str]) -> Output {
        let mut full_args = vec!["ssh"];
        full_args.extend_from_slice(args);
        self.run_raw(&full_args)
    }

    fn run_with_tty_input(&self, args: &[&str], input: &str) -> Output {
        let mut full_args = vec!["ssh"];
        full_args.extend_from_slice(args);
        self.run_raw_with_tty_input(&full_args, input)
    }

    fn log(&self) -> String {
        fs::read_to_string(self.bin.join("invocations.log")).unwrap_or_default()
    }

    fn last_ssh_config(&self) -> String {
        fs::read_to_string(self.home.join(".fake_ssh_last_config"))
            .expect("fake ssh must capture -F config")
    }
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path)
        .expect("fixture path must have metadata")
        .permissions()
        .mode()
        & 0o777
}

#[test]
fn ssh_command_sets_up_key_config_and_verifies_login() {
    let fixture = Fixture::new();
    fixture.set_ssh_g_output("hostname example.test\nuser deploy\nport 2222\n");
    let output = fixture.run(&[
        "deploy@example.test",
        "-p",
        "2222",
        "-a",
        "mybox",
        "-k",
        "custom_key",
    ]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains("==> 目标: deploy@example.test:2222"),
        "{stdout}"
    );
    assert!(!stdout.contains("请输入这台机器的别名"), "{stdout}");
    assert!(stdout.contains("==> 别名: mybox"), "{stdout}");
    assert!(stdout.contains("==> 1. 准备 ~/.ssh 目录"), "{stdout}");
    assert!(stdout.contains("==> 2. 生成密钥"), "{stdout}");
    assert!(stdout.contains("==> 3. 安装公钥到远程服务器"), "{stdout}");
    assert!(stdout.contains("==> 4. 写入 ~/.ssh/config"), "{stdout}");
    assert!(stdout.contains("==> 5. 测试免密登录"), "{stdout}");
    assert!(stdout.contains("已写入 Host mybox"), "{stdout}");
    assert!(
        stdout.contains("✅ 成功！现在可以直接: ssh mybox"),
        "{stdout}"
    );

    let ssh_dir = fixture.home.join(".ssh");
    assert_eq!(mode(&ssh_dir), 0o700);
    let key = ssh_dir.join("custom_key");
    assert_eq!(mode(&key), 0o600);
    assert_eq!(mode(&ssh_dir.join("custom_key.pub")), 0o644);
    let config_path = ssh_dir.join("config");
    assert_eq!(mode(&config_path), 0o600);
    let config = fs::read_to_string(&config_path).expect("written ssh config");
    assert!(
        config.contains("Host mybox\n    HostName example.test\n    User deploy\n    Port 2222\n"),
        "{config}"
    );
    assert!(
        config.contains(&format!("    IdentityFile {}\n", key.display())),
        "{config}"
    );
    assert!(config.contains("    IdentitiesOnly yes\n"), "{config}");

    let log = fixture.log();
    assert!(log.contains("ssh-keygen [-t] [ed25519]"), "{log}");
    assert!(log.contains("[-C] [deploy@example.test]"), "{log}");
    assert!(log.contains("[-N] []"), "{log}");
    assert!(log.contains("ssh-copy-id [-i]"), "{log}");
    assert!(log.contains("[-p] [2222] [deploy@example.test]"), "{log}");
    assert!(log.contains("ssh [-G] [mybox]"), "{log}");
    assert!(
        log.contains("ssh [-o] [BatchMode=yes] [-o] [ConnectTimeout=5] [mybox] [echo OK]"),
        "{log}"
    );
    let g_at = log.find("ssh [-G] [mybox]").expect("logged ssh -G");
    let probe_at = log
        .find("ssh [-o] [BatchMode=yes]")
        .expect("logged ssh probe");
    assert!(g_at < probe_at, "ssh -G must precede probe: {log}");
}

#[test]
fn ssh_command_exits_nonzero_and_prints_hint_when_probe_fails() {
    let fixture = Fixture::new();
    fixture.set_probe_exit(255);
    let output = fixture.run(&["deploy@example.test", "--alias", "mybox"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(1),
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(stdout.contains("免密登录未成功"), "{stdout}");
    assert!(stdout.contains("ssh -v mybox"), "{stdout}");
    let config = fs::read_to_string(fixture.home.join(".ssh/config")).expect("config exists");
    assert!(config.contains("Host mybox"), "{config}");
}

#[test]
fn ssh_command_reports_copy_id_failure_and_skips_config() {
    let fixture = Fixture::new();
    fixture.fail("ssh-copy-id", 7);
    let output = fixture.run(&["deploy@example.test", "--alias", "deploy"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "stderr:\n{stderr}");
    assert!(stderr.contains("ssh-copy-id"), "{stderr}");
    assert!(stderr.contains('7'), "{stderr}");
    assert!(!fixture.home.join(".ssh/config").exists());
    assert!(fixture.home.join(".ssh/id_ed25519_deploy").is_file());
    let log = fixture.log();
    assert!(!log.contains("ssh [-G]"), "{log}");
    assert!(!log.contains("ssh [-o]"), "{log}");
}

#[test]
fn ssh_command_rejects_ssh_g_conflict_and_restores_config() {
    let fixture = Fixture::new();
    fixture.set_ssh_g_output("hostname old.example\nuser deploy\nport 22\n");
    let output = fixture.run(&["deploy@example.test", "--alias", "mybox"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(1),
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(stderr.contains("不一致"), "{stderr}");
    assert!(stderr.contains("old.example"), "{stderr}");
    assert!(stderr.contains("example.test"), "{stderr}");
    assert!(!fixture.home.join(".ssh/config").exists());
    let log = fixture.log();
    assert!(log.contains("ssh [-G] [mybox]"), "{log}");
    assert!(!log.contains("ssh [-o]"), "{log}");
}

#[test]
fn ssh_command_rejects_unverified_ipv6_zone() {
    let fixture = Fixture::new();
    fixture.set_ssh_g_output("hostname fe80::1\nuser deploy\nport 22\n");
    let output = fixture.run(&["deploy@fe80::1%eth0", "--alias", "mybox"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(1),
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(stderr.contains("HostName"), "{stderr}");
    assert!(stderr.contains("fe80::1%eth0"), "{stderr}");
    assert!(stderr.contains("fe80::1"), "{stderr}");
    assert!(!fixture.home.join(".ssh/config").exists());
    let log = fixture.log();
    assert!(log.contains("ssh [-G] [mybox]"), "{log}");
    assert!(!log.contains("ssh [-o]"), "{log}");
}

#[test]
fn ssh_command_rejects_existing_host_conflict_without_modifying_config() {
    let fixture = Fixture::new();
    let ssh_dir = fixture.home.join(".ssh");
    fs::create_dir_all(&ssh_dir).expect("create ssh dir");
    let config_path = ssh_dir.join("config");
    let original = "# keep\nHost mybox\n    HostName keep.example\n";
    fs::write(&config_path, original).expect("write existing config");
    fixture.set_ssh_g_output("hostname keep.example\nuser deploy\nport 22\n");
    let output = fixture.run(&["deploy@example.test", "--alias", "mybox"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(1),
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(stderr.contains("keep.example"), "{stderr}");
    assert_eq!(
        fs::read_to_string(&config_path).expect("preserved config"),
        original
    );
    let log = fixture.log();
    assert!(log.contains("ssh [-G] [mybox]"), "{log}");
    assert!(!log.contains("ssh [-o]"), "{log}");
}

#[test]
fn ssh_command_reports_malformed_ssh_g_output() {
    let fixture = Fixture::new();
    fixture.set_ssh_g_output("hostname example.test\nuser deploy\n");
    let output = fixture.run(&["deploy@example.test", "--alias", "mybox"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(1),
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(stderr.contains("ssh -G"), "{stderr}");
    assert!(stderr.contains("port"), "{stderr}");
    assert!(!fixture.home.join(".ssh/config").exists());
    let log = fixture.log();
    assert!(log.contains("ssh [-G] [mybox]"), "{log}");
    assert!(!log.contains("ssh [-o]"), "{log}");
}

#[test]
fn ssh_command_reports_ssh_g_failure() {
    let fixture = Fixture::new();
    fixture.set_ssh_g_exit(255);
    let output = fixture.run(&["deploy@example.test", "--alias", "mybox"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(1),
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(stderr.contains("ssh -G"), "{stderr}");
    assert!(stderr.contains("255"), "{stderr}");
    assert!(!fixture.home.join(".ssh/config").exists());
    let log = fixture.log();
    assert!(log.contains("ssh [-G] [mybox]"), "{log}");
    assert!(!log.contains("ssh [-o]"), "{log}");
}

#[test]
fn ssh_command_rejects_missing_at_before_touching_home() {
    let fixture = Fixture::new();
    let output = fixture.run(&["example.test"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "stderr:\n{stderr}");
    assert!(stderr.contains("user@host"), "{stderr}");
    assert!(
        output.stdout.is_empty(),
        "stdout: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(!fixture.home.join(".ssh").exists());
}

#[test]
fn ssh_command_rejects_unknown_option() {
    let fixture = Fixture::new();
    let output = fixture.run(&["deploy@example.test", "--bogus"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "stderr:\n{stderr}");
    assert!(stderr.contains("--bogus"), "{stderr}");
    assert!(!fixture.home.join(".ssh").exists());
}

#[test]
fn ssh_command_rejects_unsafe_alias_before_touching_home() {
    let fixture = Fixture::new();
    let output = fixture.run(&["deploy@example.test", "--alias", "*"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "stderr:\n{stderr}");
    assert!(stderr.contains("别名"), "{stderr}");
    assert!(!fixture.home.join(".ssh").exists());
}

#[test]
fn ssh_command_rejects_print_conflict_before_setup() {
    let fixture = Fixture::new();
    let output = fixture.run_raw(&["--print=x", "ssh", "deploy@example.test"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "stderr:\n{stderr}");
    assert!(
        stderr.contains("--print cannot be used with a subcommand"),
        "{stderr}"
    );
    assert!(!fixture.home.join(".ssh").exists());
}

#[test]
fn ssh_command_help_lists_usage_and_options() {
    let fixture = Fixture::new();
    for flag in ["-h", "--help"] {
        let output = fixture.run(&[flag]);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "flag {flag}, stderr:\n{stderr}");
        assert!(stdout.contains("Usage: peri ssh"), "{stdout}");
        assert!(stdout.contains("-p, --port"), "{stdout}");
        assert!(stdout.contains("-a, --alias"), "{stdout}");
        assert!(stdout.contains("-k, --key"), "{stdout}");
        assert!(stdout.contains("<user@host>"), "{stdout}");
        assert!(!fixture.home.join(".ssh").exists());
    }
}

#[test]
fn ssh_command_prompts_for_alias_and_retries_invalid_input() {
    let fixture = Fixture::new();
    fixture.set_ssh_g_output("hostname example.test\nuser deploy\nport 2222\n");
    let output = fixture.run_with_tty_input(
        &["deploy@example.test", "-p", "2222"],
        "\n   \n-bad\nbad alias\nmybox\n",
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(stdout.contains("请输入这台机器的别名"), "{stdout}");
    assert!(stdout.contains("别名不能为空"), "{stdout}");
    assert!(stdout.contains("不能以 '-' 开头"), "{stdout}");
    assert!(stdout.contains("不能包含空白"), "{stdout}");
    assert!(stdout.contains("==> 别名: mybox"), "{stdout}");
    assert!(stdout.contains("已写入 Host mybox"), "{stdout}");
    assert!(
        stdout.contains("✅ 成功！现在可以直接: ssh mybox"),
        "{stdout}"
    );

    let ssh_dir = fixture.home.join(".ssh");
    assert!(ssh_dir.join("id_ed25519_mybox").is_file());
    assert!(!ssh_dir.join("id_ed25519_deploy").exists());
    let config = fs::read_to_string(ssh_dir.join("config")).expect("written config");
    assert!(
        config.contains("Host mybox\n    HostName example.test\n    User deploy\n    Port 2222\n"),
        "{config}"
    );
    let captured = fixture.last_ssh_config();
    assert!(captured.contains("Host mybox\n"), "{captured}");
    assert!(captured.contains("HostName example.test\n"), "{captured}");
    assert!(captured.contains("User deploy\n"), "{captured}");
    assert!(captured.contains("Port 2222\n"), "{captured}");

    let log = fixture.log();
    assert!(log.contains("id_ed25519_mybox"), "{log}");
    assert!(log.contains("ssh-copy-id"), "{log}");
    assert!(log.contains("ssh [-F]"), "{log}");
    assert!(log.contains("[-G] [mybox]"), "{log}");
    assert!(
        log.contains("ssh [-o] [BatchMode=yes] [-o] [ConnectTimeout=5] [mybox] [echo OK]"),
        "{log}"
    );
}

#[test]
fn ssh_command_reprompts_when_interactive_alias_conflicts() {
    let fixture = Fixture::new();
    let ssh_dir = fixture.home.join(".ssh");
    fs::create_dir_all(&ssh_dir).expect("create ssh dir");
    let config_path = ssh_dir.join("config");
    let original = "# keep\n  host taken # existing\n    HostName keep.example\n    User deploy\n    Port 22\n";
    fs::write(&config_path, original).expect("write existing config");
    fixture.set_ssh_g_output("hostname example.test\nuser deploy\nport 22\n");
    fixture.set_ssh_g_output_for("conflict", "hostname old.example\nuser deploy\nport 22\n");

    let output = fixture.run_with_tty_input(&["deploy@example.test"], "taken\nconflict\nmybox\n");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(stdout.contains("已存在"), "{stdout}");
    assert!(stdout.contains("old.example"), "{stdout}");
    assert!(stdout.contains("已写入 Host mybox"), "{stdout}");
    let config = fs::read_to_string(&config_path).expect("updated config");
    assert!(config.starts_with(original), "{config}");
    assert!(config.contains("\nHost mybox\n"), "{config}");
    assert!(
        !config.contains("Host taken\n    HostName example.test"),
        "{config}"
    );
    let captured = fixture.last_ssh_config();
    assert!(captured.starts_with(original), "{captured}");
    assert!(captured.contains("Host mybox\n"), "{captured}");
    assert!(captured.contains("HostName example.test\n"), "{captured}");
    assert!(captured.contains("User deploy\n"), "{captured}");
    assert!(captured.contains("Port 22\n"), "{captured}");

    let log = fixture.log();
    assert!(!log.contains("[-G] [taken]"), "{log}");
    assert!(log.contains("[-G] [conflict]"), "{log}");
    assert!(log.contains("[-G] [mybox]"), "{log}");
    assert!(log.contains("id_ed25519_mybox"), "{log}");
    assert!(!log.contains("id_ed25519_taken"), "{log}");
    assert!(!log.contains("id_ed25519_conflict"), "{log}");
}

#[test]
fn ssh_command_rejects_conflicting_alias_on_eof_without_touching_home() {
    let fixture = Fixture::new();
    let ssh_dir = fixture.home.join(".ssh");
    fs::create_dir_all(&ssh_dir).expect("create ssh dir");
    let config_path = ssh_dir.join("config");
    let original = "# keep\nHost taken\n    HostName keep.example\n";
    fs::write(&config_path, original).expect("write existing config");

    let output = fixture.run_with_tty_input(&["deploy@example.test"], "taken\n");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(1),
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(stdout.contains("已存在"), "{stdout}");
    assert!(stderr.contains("未输入别名"), "{stderr}");
    assert_eq!(
        fs::read_to_string(&config_path).expect("preserved config"),
        original
    );
    let log = fixture.log();
    assert!(!log.contains("ssh-keygen"), "{log}");
    assert!(!log.contains("ssh-copy-id"), "{log}");
    assert!(!log.contains("ssh [-G] [taken]"), "{log}");
}

#[test]
fn ssh_command_requires_alias_when_stdin_is_not_terminal() {
    let fixture = Fixture::new();
    let output = fixture.run(&["deploy@example.test"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(1),
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(stderr.contains("不是交互终端"), "{stderr}");
    assert!(stderr.contains("--alias <name>"), "{stderr}");
    assert!(!stdout.contains("请输入这台机器的别名"), "{stdout}");
    assert!(!fixture.home.join(".ssh").exists());
    assert!(fixture.log().is_empty(), "{}", fixture.log());
}
