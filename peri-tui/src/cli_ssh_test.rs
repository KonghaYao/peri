use clap::Parser;

use super::{declares_host_alias, has_host_alias};
use crate::{Cli, Commands};

#[test]
fn cli_without_alias_leaves_alias_unset_and_key_defaults_from_alias() {
    let cli = Cli::try_parse_from(["peri", "ssh", "kk@10.0.0.1"])
        .expect("peri ssh must parse with only a target");
    let Some(Commands::Ssh(args)) = cli.command else {
        panic!("expected ssh subcommand");
    };
    assert_eq!(args.target.user, "kk");
    assert_eq!(args.target.host, "10.0.0.1");
    assert_eq!(args.port, 22);
    assert_eq!(args.alias, None);
    assert_eq!(args.key, None);

    let request = args.into_request().expect("request must resolve");
    assert!(request.resolve_explicit().is_err());
    let options = request
        .resolve_with_alias("mybox".to_owned())
        .expect("entered alias must resolve");
    assert_eq!(options.alias, "mybox");
    assert_eq!(options.key_name, "id_ed25519_mybox");
}

#[test]
fn cli_options_override_port_alias_and_key() {
    let cli = Cli::try_parse_from([
        "peri",
        "ssh",
        "deploy@example.com",
        "-p",
        "2222",
        "-a",
        "mybox",
        "-k",
        "custom_key",
    ])
    .expect("ssh short options must parse");
    let Some(Commands::Ssh(args)) = cli.command else {
        panic!("expected ssh subcommand");
    };
    assert_eq!(args.port, 2222);
    assert_eq!(args.alias.as_deref(), Some("mybox"));
    assert_eq!(args.key.as_deref(), Some("custom_key"));

    let options = args
        .into_request()
        .expect("ssh short options must parse")
        .resolve_explicit()
        .expect("ssh overrides must resolve");
    assert_eq!(options.target.address(), "deploy@example.com");
    assert_eq!(options.alias, "mybox");
    assert_eq!(options.key_name, "custom_key");

    let cli = Cli::try_parse_from([
        "peri",
        "ssh",
        "deploy@example.com",
        "--port",
        "2200",
        "--alias",
        "other",
        "--key",
        "k2",
    ])
    .expect("ssh long options must parse");
    let Some(Commands::Ssh(args)) = cli.command else {
        panic!("expected ssh subcommand");
    };
    let options = args
        .into_request()
        .expect("ssh long options must parse")
        .resolve_explicit()
        .expect("ssh long overrides must resolve");
    assert_eq!(options.port, 2200);
    assert_eq!(options.alias, "other");
    assert_eq!(options.key_name, "k2");
}

#[test]
fn empty_alias_is_rejected_and_empty_key_uses_alias_default() {
    let error = Cli::try_parse_from(["peri", "ssh", "kk@host", "--alias", ""])
        .err()
        .expect("empty alias must be rejected");
    assert_eq!(error.kind(), clap::error::ErrorKind::ValueValidation);

    let target = super::parse_target("kk@host").expect("valid target");
    let options = super::resolve_options(target, 22, "mybox".to_owned(), Some(String::new()))
        .expect("empty key value must use alias default");
    assert_eq!(options.alias, "mybox");
    assert_eq!(options.key_name, "id_ed25519_mybox");
}

#[test]
fn target_must_be_user_at_host() {
    for target in [
        "example.com",
        "user@",
        "@example.com",
        "user@host@extra",
        "user @host",
        "user@ho st",
        "a%b@host",
    ] {
        let error = Cli::try_parse_from(["peri", "ssh", target])
            .err()
            .expect("target without valid user@host must be rejected");
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::ValueValidation,
            "target {target:?}: {error}"
        );
    }
}

#[test]
fn port_out_of_range_is_rejected() {
    for port in ["0", "65536", "not-a-port"] {
        let error = Cli::try_parse_from(["peri", "ssh", "kk@host", "-p", port])
            .err()
            .expect("invalid port must be rejected");
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::ValueValidation,
            "port {port:?}: {error}"
        );
    }
}

#[test]
fn alias_and_key_reject_unsafe_tokens() {
    for alias in [
        "bad alias",
        "*",
        "path/name",
        "bad?name",
        "bad!name",
        "a;b",
        "a=b",
        "a%b",
    ] {
        let error = Cli::try_parse_from(["peri", "ssh", "kk@host", "--alias", alias])
            .err()
            .expect("unsafe alias must be rejected");
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::ValueValidation,
            "alias {alias:?}: {error}"
        );
    }
    let error = Cli::try_parse_from(["peri", "ssh", "kk@host", "--alias=-V"])
        .err()
        .expect("option-like alias must be rejected");
    assert_eq!(error.kind(), clap::error::ErrorKind::ValueValidation);

    for key in [
        "../id_ed25519",
        "sub/key",
        "..",
        "bad key",
        "config",
        "Config",
        "authorized_keys",
    ] {
        let error = Cli::try_parse_from(["peri", "ssh", "kk@host", "--key", key])
            .err()
            .expect("unsafe key name must be rejected");
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::ValueValidation,
            "key {key:?}: {error}"
        );
    }
}

#[test]
fn interactive_alias_rejects_ssh_pattern_syntax() {
    let target = super::parse_target("*kk@host").expect("target token without whitespace parses");
    let request = super::Request {
        target,
        port: 22,
        alias: None,
        key: None,
    };
    let error = request
        .resolve_with_alias("*kk".to_owned())
        .expect_err("unsafe alias must be rejected");
    assert!(format!("{error:#}").contains("别名"), "{error:#}");
}

#[test]
fn ssh_g_hostname_comparison_normalizes_dns_and_ip_literals() {
    assert!(super::hostname_matches("Example.TEST", "example.test"));
    assert!(super::hostname_matches(
        "2001:0db8:0000::0001",
        "2001:db8::1"
    ));
    assert!(super::hostname_matches("FE80:0:0::1%eth0", "fe80::1%eth0"));
    assert!(super::hostname_matches("fe80::1%lo", "fe80::1%lo"));
    assert!(!super::hostname_matches("fe80::1%eth0", "fe80::1"));
    assert!(!super::hostname_matches("fe80::1%eth0", "fe80::1%eth1"));
    assert!(!super::hostname_matches("2001:db8::1%eth0", "2001:db8::1"));
    assert!(!super::hostname_matches("10.0.0.1%lo", "10.0.0.1"));
    assert!(!super::hostname_matches("foo%bar", "foo%baz"));
}

#[test]
fn ssh_config_identity_file_is_quoted_when_needed() {
    use std::path::Path;

    assert_eq!(
        super::ssh_config_identity_file(Path::new("/home/alice/.ssh/id_ed25519_kk"))
            .expect("plain path must serialize"),
        "/home/alice/.ssh/id_ed25519_kk"
    );
    assert_eq!(
        super::ssh_config_identity_file(Path::new("/home/Example User/.ssh/key"))
            .expect("path with spaces must serialize"),
        "\"/home/Example User/.ssh/key\""
    );
    assert_eq!(
        super::ssh_config_identity_file(Path::new("/tmp/a\"b\\c/key"))
            .expect("quoted path must serialize"),
        "\"/tmp/a\\\"b\\\\c/key\""
    );
    assert_eq!(
        super::ssh_config_identity_file(Path::new("/home/%h/.ssh/key"))
            .expect("percent must be escaped"),
        "/home/%%h/.ssh/key"
    );
    assert!(
        super::ssh_config_identity_file(Path::new("/home/${HOME}/.ssh/key")).is_err(),
        "environment expansion must be rejected"
    );
    assert_eq!(
        super::ssh_config_value("主机名", "fe80::1%lo").expect("hostname token must be escaped"),
        "fe80::1%%lo"
    );
    assert_eq!(
        super::ssh_config_value("用户名", "o'brien").expect("apostrophe must be quoted"),
        "\"o'brien\""
    );
    assert_eq!(
        super::ssh_config_identity_file(Path::new("/home/o'brien/.ssh/key"))
            .expect("apostrophe in path must be quoted"),
        "\"/home/o'brien/.ssh/key\""
    );
}

#[test]
fn unknown_option_is_rejected() {
    let error = Cli::try_parse_from(["peri", "ssh", "kk@host", "--bogus"])
        .err()
        .expect("unknown option must be rejected");
    assert_eq!(error.kind(), clap::error::ErrorKind::UnknownArgument);
}

#[test]
fn help_explains_usage_and_options() {
    for flag in ["-h", "--help"] {
        let error = Cli::try_parse_from(["peri", "ssh", flag])
            .err()
            .expect("ssh help exits through clap");
        assert_eq!(error.kind(), clap::error::ErrorKind::DisplayHelp);
        let help = error.to_string();
        for expected in ["<user@host>", "-p, --port", "-a, --alias", "-k, --key"] {
            assert!(help.contains(expected), "missing {expected:?} in:\n{help}");
        }
    }
}

#[test]
fn host_alias_match_is_exact() {
    assert!(has_host_alias("Host kk\n", "kk"));
    assert!(has_host_alias("Host\tkk\n", "kk"));
    assert!(has_host_alias("Host other\nHost kk\n", "kk"));
    assert!(!has_host_alias("Host kk-other\n", "kk"));
    assert!(!has_host_alias("Host kk extra\n", "kk"));
    assert!(!has_host_alias("  Host kk\n", "kk"));
    assert!(!has_host_alias("Host kk \n", "kk"));
    assert!(!has_host_alias("Hostname kk\n", "kk"));
    assert!(!has_host_alias("Host=kk\n", "kk"));
    assert!(!has_host_alias("Host \"kk\"\n", "kk"));
}

#[test]
fn host_alias_detection_accepts_valid_directive_forms() {
    assert!(declares_host_alias("host kk\n", "kk"));
    assert!(declares_host_alias("  Host kk\n", "kk"));
    assert!(declares_host_alias("Host\tkk\n", "kk"));
    assert!(declares_host_alias("Host other kk\n", "kk"));
    assert!(declares_host_alias("Host kk # comment\n", "kk"));
    assert!(declares_host_alias("Host other\nHost kk\n", "kk"));
    assert!(declares_host_alias("Host=kk\n", "kk"));
    assert!(declares_host_alias("Host = kk\n", "kk"));
    assert!(declares_host_alias("Host \"kk\"\n", "kk"));
    assert!(declares_host_alias("host=\"kk\" other\n", "kk"));
    assert!(!declares_host_alias("Host kk-other\n", "kk"));
    assert!(!declares_host_alias("Hostname kk\n", "kk"));
    assert!(!declares_host_alias("# Host kk\n", "kk"));
    assert!(!declares_host_alias("Host other # kk\n", "kk"));
    assert!(!declares_host_alias("Host *\n", "kk"));
}

#[cfg(unix)]
mod fake_commands {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    use tempfile::TempDir;

    use super::super::{
        Options, Request, SetupOutcome, parse_target, resolve_alias_from_input, resolve_options,
        setup,
    };

    struct Fixture {
        _temp: TempDir,
        home: PathBuf,
        bin: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            Self::with_home_name("home")
        }

        fn with_home_name(name: &str) -> Self {
            let temp = TempDir::new().expect("create isolated temp directory");
            let home = temp.path().join(name);
            let bin = temp.path().join("bin");
            fs::create_dir_all(&home).expect("create isolated home");
            fs::create_dir_all(&bin).expect("create fake bin directory");
            let fixture = Self {
                _temp: temp,
                home,
                bin,
            };
            fixture.install_keygen();
            fixture.install_exit("ssh-copy-id", 0);
            fixture.install_ssh();
            fixture
        }

        fn install_exit(&self, name: &str, code: i32) {
            self.install_script(name, &format!("exit {code}"));
        }

        fn install_keygen(&self) {
            self.install_script(
                "ssh-keygen",
                r#"key=""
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
exit 0"#,
            );
        }

        fn install_ssh(&self) {
            self.install_script(
                "ssh",
                r#"config=""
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
exit 0"#,
            );
        }

        fn set_ssh_g_output(&self, output: &str) {
            fs::write(self.home.join(".fake_ssh_g_output"), output)
                .expect("write fake ssh -G output");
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

        fn install_script(&self, name: &str, body: &str) {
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

        fn log(&self) -> String {
            fs::read_to_string(self.bin.join("invocations.log")).unwrap_or_default()
        }

        fn last_ssh_config(&self) -> String {
            fs::read_to_string(self.home.join(".fake_ssh_last_config"))
                .expect("fake ssh must capture -F config")
        }

        fn run(&self, options: &Options) -> anyhow::Result<SetupOutcome> {
            let output_path = self.home.join(".fake_ssh_g_output");
            if !output_path.exists() {
                fs::write(
                    &output_path,
                    format!(
                        "hostname {}\nuser {}\nport {}\n",
                        options.target.host, options.target.user, options.port
                    ),
                )
                .expect("write default fake ssh -G output");
            }
            setup(options, &self.home, Some(self.bin.as_os_str()))
        }

        fn ssh_dir(&self) -> PathBuf {
            self.home.join(".ssh")
        }
    }

    fn shell_quote(value: &str) -> String {
        format!("'{}'", value.replace('\'', r"'\''"))
    }

    fn resolved(port: u16, alias: &str, key: Option<&str>) -> Options {
        let target = parse_target("kk@10.0.0.1").expect("fixture target must be valid");
        resolve_options(target, port, alias.to_owned(), key.map(str::to_owned))
            .expect("fixture options must resolve")
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path)
            .expect("fixture path must have metadata")
            .permissions()
            .mode()
            & 0o777
    }

    #[test]
    fn setup_generates_key_installs_copy_id_and_writes_config() {
        let fixture = Fixture::new();
        let options = resolved(22, "kk", None);
        let outcome = fixture.run(&options).expect("setup must succeed");

        assert!(outcome.verified);
        let ssh_dir = fixture.ssh_dir();
        assert_eq!(mode(&ssh_dir), 0o700);
        let key_path = ssh_dir.join("id_ed25519_kk");
        let pub_path = ssh_dir.join("id_ed25519_kk.pub");
        assert_eq!(mode(&key_path), 0o600);
        assert_eq!(mode(&pub_path), 0o644);
        let public_key = fs::read_to_string(&pub_path).expect("generated public key");
        assert!(public_key.contains("kk@10.0.0.1"), "{public_key}");

        let config_path = ssh_dir.join("config");
        assert_eq!(mode(&config_path), 0o600);
        let config = fs::read_to_string(&config_path).expect("written config");
        assert!(config.contains("\nHost kk\n"), "{config}");
        assert!(config.contains("    HostName 10.0.0.1\n"), "{config}");
        assert!(config.contains("    User kk\n"), "{config}");
        assert!(config.contains("    Port 22\n"), "{config}");
        assert!(
            config.contains(&format!("    IdentityFile {}\n", key_path.display())),
            "{config}"
        );
        assert!(config.contains("    IdentitiesOnly yes\n"), "{config}");

        let log = fixture.log();
        assert!(
            log.contains(&format!(
                "ssh-keygen [-t] [ed25519] [-f] [{}] [-C] [kk@10.0.0.1] [-N] []",
                key_path.display()
            )),
            "{log}"
        );
        assert!(
            log.contains(&format!(
                "ssh-copy-id [-i] [{}] [-p] [22] [kk@10.0.0.1]",
                pub_path.display()
            )),
            "{log}"
        );
        assert!(
            log.contains("ssh [-G] [kk]"),
            "ssh -G must run before probe: {log}"
        );
        assert!(
            log.contains("ssh [-o] [BatchMode=yes] [-o] [ConnectTimeout=5] [kk] [echo OK]"),
            "{log}"
        );
        let g_at = log.find("ssh [-G] [kk]").expect("logged ssh -G");
        let probe_at = log
            .find("ssh [-o] [BatchMode=yes]")
            .expect("logged ssh probe");
        assert!(g_at < probe_at, "ssh -G must precede probe: {log}");
    }

    #[test]
    fn setup_validates_alias_only_after_writing_config() {
        let fixture = Fixture::new();
        fixture.install_script(
            "ssh",
            r#"if [ "${1:-}" = "-G" ]; then
  config="$HOME/.ssh/config"
  [ -f "$config" ] || exit 9
  found=0
  while IFS= read -r line; do
    [ "$line" = "Host kk" ] && found=1
  done < "$config"
  [ "$found" = 1 ] || exit 9
  printf 'hostname 10.0.0.1\nuser kk\nport 22\n'
  exit 0
fi
exit 0"#,
        );
        let options = resolved(22, "kk", None);
        let outcome = fixture.run(&options).expect("setup must succeed");

        assert!(outcome.verified);
        let log = fixture.log();
        assert!(log.contains("ssh [-G] [kk]"), "{log}");
        assert!(log.contains("ssh [-o] [BatchMode=yes]"), "{log}");
    }

    #[test]
    fn setup_quotes_identity_file_with_spaces_in_home() {
        let fixture = Fixture::with_home_name("Example User");
        let options = resolved(22, "kk", None);
        let outcome = fixture.run(&options).expect("setup must succeed");

        assert!(outcome.verified);
        let key_path = fixture.ssh_dir().join("id_ed25519_kk");
        let config = fs::read_to_string(fixture.ssh_dir().join("config")).expect("written config");
        assert!(
            config.contains(&format!("    IdentityFile \"{}\"\n", key_path.display())),
            "{config}"
        );
    }

    #[test]
    fn setup_escapes_hostname_and_user_tokens() {
        let fixture = Fixture::new();
        let target = parse_target("deploy@fe80::1%lo").expect("valid target");
        let options =
            resolve_options(target, 22, "mybox".to_owned(), None).expect("options must resolve");
        let outcome = fixture.run(&options).expect("setup must succeed");

        assert!(outcome.verified);
        let config = fs::read_to_string(fixture.ssh_dir().join("config")).expect("written config");
        assert!(config.contains("    HostName fe80::1%%lo\n"), "{config}");
        assert!(config.contains("    User deploy\n"), "{config}");
        let log = fixture.log();
        assert!(log.contains("[deploy@fe80::1%lo]"), "{log}");
    }

    #[test]
    fn setup_quotes_apostrophe_user_in_config() {
        let fixture = Fixture::new();
        let target = parse_target("o'brien@example.com").expect("valid target");
        let options =
            resolve_options(target, 22, "mybox".to_owned(), None).expect("options must resolve");
        let outcome = fixture.run(&options).expect("setup must succeed");

        assert!(outcome.verified);
        let config = fs::read_to_string(fixture.ssh_dir().join("config")).expect("written config");
        assert!(config.contains("    User \"o'brien\"\n"), "{config}");
        assert!(config.contains("    HostName example.com\n"), "{config}");
        assert!(
            fixture.log().contains("[o'brien@example.com]"),
            "{}",
            fixture.log()
        );
    }

    #[test]
    fn setup_rejects_environment_expansion_in_home_before_any_change() {
        let fixture = Fixture::with_home_name("${HOME}");
        let options = resolved(22, "kk", None);
        let error = fixture
            .run(&options)
            .expect_err("environment expansion in identity path must fail");
        assert!(format!("{error:#}").contains("环境变量"), "{error:#}");
        assert!(!fixture.ssh_dir().exists());
        assert_eq!(fixture.log(), "");
    }

    #[test]
    fn setup_refuses_generation_when_only_public_key_exists() {
        let fixture = Fixture::new();
        let ssh_dir = fixture.ssh_dir();
        fs::create_dir_all(&ssh_dir).expect("create existing ssh dir");
        let pub_path = ssh_dir.join("id_ed25519_kk.pub");
        fs::write(&pub_path, "EXISTING PUB\n").expect("write orphan public key");

        let options = resolved(22, "kk", None);
        let error = fixture
            .run(&options)
            .expect_err("orphan public key must stop generation");
        assert!(format!("{error:#}").contains("私钥缺失"), "{error:#}");
        assert_eq!(
            fs::read_to_string(&pub_path).expect("preserved public key"),
            "EXISTING PUB\n"
        );
        assert!(!ssh_dir.join("id_ed25519_kk").exists());
        assert!(!ssh_dir.join("config").exists());
        assert!(!fixture.log().contains("ssh-keygen"), "{}", fixture.log());
    }

    #[test]
    fn setup_uses_overrides_and_repairs_ssh_directory_mode() {
        let fixture = Fixture::new();
        let ssh_dir = fixture.ssh_dir();
        fs::create_dir_all(&ssh_dir).expect("create existing ssh dir");
        fs::set_permissions(&ssh_dir, fs::Permissions::from_mode(0o755))
            .expect("set loose ssh dir mode");

        let options = resolved(2222, "mybox", Some("custom_key"));
        let outcome = fixture.run(&options).expect("setup must succeed");

        assert!(outcome.verified);
        assert_eq!(mode(&ssh_dir), 0o700);
        let key_path = ssh_dir.join("custom_key");
        let pub_path = ssh_dir.join("custom_key.pub");
        assert!(key_path.is_file());
        assert!(pub_path.is_file());
        assert!(!ssh_dir.join("id_ed25519_kk").exists());

        let config = fs::read_to_string(ssh_dir.join("config")).expect("written config");
        assert!(config.contains("\nHost mybox\n"), "{config}");
        assert!(config.contains("    HostName 10.0.0.1\n"), "{config}");
        assert!(config.contains("    User kk\n"), "{config}");
        assert!(config.contains("    Port 2222\n"), "{config}");
        assert!(
            config.contains(&format!("    IdentityFile {}\n", key_path.display())),
            "{config}"
        );

        let log = fixture.log();
        assert!(
            log.contains(&format!(
                "ssh-keygen [-t] [ed25519] [-f] [{}]",
                key_path.display()
            )),
            "{log}"
        );
        assert!(
            log.contains(&format!(
                "ssh-copy-id [-i] [{}] [-p] [2222] [kk@10.0.0.1]",
                pub_path.display()
            )),
            "{log}"
        );
        assert!(
            log.contains("ssh [-o] [BatchMode=yes] [-o] [ConnectTimeout=5] [mybox] [echo OK]"),
            "{log}"
        );
    }

    #[test]
    fn setup_skips_existing_key_and_existing_host_block() {
        let fixture = Fixture::new();
        let ssh_dir = fixture.ssh_dir();
        fs::create_dir_all(&ssh_dir).expect("create existing ssh dir");
        let key_path = ssh_dir.join("id_ed25519_kk");
        let pub_path = ssh_dir.join("id_ed25519_kk.pub");
        fs::write(&key_path, "EXISTING KEY\n").expect("write existing key");
        fs::write(&pub_path, "ssh-ed25519 EXISTING kk@10.0.0.1\n").expect("write existing pub");
        fs::set_permissions(&key_path, fs::Permissions::from_mode(0o644)).expect("set key mode");
        fs::set_permissions(&pub_path, fs::Permissions::from_mode(0o600)).expect("set pub mode");
        let config_path = ssh_dir.join("config");
        let original = "# keep\nHost kk\n    HostName 10.0.0.1\n    User kk\n    Port 22\n";
        fs::write(&config_path, original).expect("write existing config");

        let options = resolved(22, "kk", None);
        let outcome = fixture.run(&options).expect("setup must succeed");

        assert!(outcome.verified);
        assert_eq!(mode(&key_path), 0o600);
        assert_eq!(mode(&pub_path), 0o644);
        assert_eq!(mode(&config_path), 0o600);
        assert_eq!(fs::read_to_string(&config_path).expect("config"), original);

        let log = fixture.log();
        assert!(!log.contains("ssh-keygen"), "{log}");
        assert!(log.contains("ssh-copy-id"), "{log}");
        assert!(log.contains("ssh [-G] [kk]"), "{log}");
        assert!(log.contains("ssh [-o] [BatchMode=yes]"), "{log}");
    }

    #[test]
    fn setup_appends_config_without_overwriting_existing_content() {
        let fixture = Fixture::new();
        let ssh_dir = fixture.ssh_dir();
        fs::create_dir_all(&ssh_dir).expect("create existing ssh dir");
        let config_path = ssh_dir.join("config");
        let original = "# existing\nHost other\n    HostName other.example\n";
        fs::write(&config_path, original).expect("write existing config");

        let options = resolved(22, "kk", None);
        fixture.run(&options).expect("setup must succeed");

        let config = fs::read_to_string(&config_path).expect("config");
        assert!(config.starts_with(original), "{config}");
        assert_eq!(config.matches("\nHost kk\n").count(), 1, "{config}");
        assert_eq!(mode(&config_path), 0o600);
    }

    #[test]
    fn setup_reports_copy_id_failure_before_config() {
        let fixture = Fixture::new();
        let options = resolved(22, "kk", None);
        fixture.install_exit("ssh-copy-id", 7);

        let error = fixture
            .run(&options)
            .expect_err("ssh-copy-id failure must fail setup");
        let message = format!("{error:#}");
        assert!(message.contains("ssh-copy-id"), "{message}");
        assert!(message.contains('7'), "{message}");

        let ssh_dir = fixture.ssh_dir();
        assert!(ssh_dir.join("id_ed25519_kk").is_file());
        assert!(!ssh_dir.join("config").exists());
        let log = fixture.log();
        assert!(log.contains("ssh-copy-id"), "{log}");
        assert!(!log.contains("ssh [-o]"), "{log}");
    }

    #[test]
    fn setup_reports_keygen_failure_before_install() {
        let fixture = Fixture::new();
        let options = resolved(22, "kk", None);
        fixture.install_exit("ssh-keygen", 3);

        let error = fixture
            .run(&options)
            .expect_err("ssh-keygen failure must fail setup");
        let message = format!("{error:#}");
        assert!(message.contains("ssh-keygen"), "{message}");
        assert!(message.contains('3'), "{message}");
        assert_eq!(mode(&fixture.ssh_dir()), 0o700);
        assert!(!fixture.ssh_dir().join("id_ed25519_kk").exists());

        let log = fixture.log();
        assert!(log.contains("ssh-keygen"), "{log}");
        assert!(!log.contains("ssh-copy-id"), "{log}");
    }

    #[test]
    fn setup_reports_unverified_when_ssh_probe_fails() {
        let fixture = Fixture::new();
        let options = resolved(22, "kk", None);
        fixture.set_probe_exit(255);

        let outcome = fixture
            .run(&options)
            .expect("probe failure is a setup outcome");
        assert!(!outcome.verified);
        assert!(fixture.ssh_dir().join("config").is_file());
        let log = fixture.log();
        assert!(log.contains("ssh [-G] [kk]"), "{log}");
        assert!(
            log.contains("ssh [-o] [BatchMode=yes] [-o] [ConnectTimeout=5] [kk] [echo OK]"),
            "{log}"
        );
    }

    #[test]
    fn setup_rejects_ssh_g_endpoint_conflicts_and_restores_config() {
        for (output, field) in [
            ("hostname other.example\nuser kk\nport 22\n", "HostName"),
            ("hostname 10.0.0.1\nuser other\nport 22\n", "User"),
            ("hostname 10.0.0.1\nuser kk\nport 2200\n", "Port"),
        ] {
            let fixture = Fixture::new();
            fixture.set_ssh_g_output(output);
            let options = resolved(22, "kk", None);
            let error = fixture
                .run(&options)
                .expect_err("conflicting ssh -G resolution must fail");
            let message = format!("{error:#}");
            assert!(message.contains("不一致"), "{field}: {message}");
            assert!(message.contains(field), "{field}: {message}");
            assert!(message.contains("kk@10.0.0.1:22"), "{field}: {message}");

            let log = fixture.log();
            assert!(log.contains("ssh [-G] [kk]"), "{field}: {log}");
            assert!(!log.contains("ssh [-o]"), "{field}: {log}");
            assert!(
                !fixture.ssh_dir().join("config").exists(),
                "{field}: appended config must be rolled back"
            );
        }
    }

    #[test]
    fn setup_accepts_canonicalized_ssh_g_hostname() {
        for (requested, effective) in [
            ("deploy@Example.TEST", "example.test"),
            ("deploy@2001:0db8:0000::0001", "2001:db8::1"),
        ] {
            let fixture = Fixture::new();
            let target = parse_target(requested).expect("valid target");
            let options = resolve_options(target, 22, "mybox".to_owned(), None)
                .expect("options must resolve");
            fixture.set_ssh_g_output(&format!("hostname {effective}\nuser deploy\nport 22\n"));

            let outcome = fixture
                .run(&options)
                .unwrap_or_else(|error| panic!("{requested} should pass: {error:#}"));
            assert!(outcome.verified, "{requested}");
        }
    }

    #[test]
    fn setup_rollback_preserves_concurrent_config_append() {
        let fixture = Fixture::new();
        fixture.install_script(
            "ssh",
            r#"if [ "${1:-}" = "-G" ]; then
  printf '\nHost concurrent\n    HostName concurrent.example\n' >> "$HOME/.ssh/config"
  printf 'hostname old.example\nuser kk\nport 22\n'
  exit 0
fi
exit 0"#,
        );
        let options = resolved(22, "kk", None);

        let error = fixture
            .run(&options)
            .expect_err("conflicting ssh -G resolution must fail");
        assert!(format!("{error:#}").contains("old.example"), "{error:#}");
        let config = fs::read_to_string(fixture.ssh_dir().join("config")).expect("config");
        assert!(config.contains("Host concurrent"), "{config}");
        assert!(!config.contains("Host kk"), "{config}");
    }

    #[test]
    fn setup_rejects_concurrent_config_lock() {
        let fixture = Fixture::new();
        let ssh_dir = fixture.ssh_dir();
        fs::create_dir_all(&ssh_dir).expect("create ssh dir");
        let lock_path = ssh_dir.join(".config.lock");
        let holder = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&lock_path)
            .expect("open config lock");
        holder.try_lock().expect("hold config lock");
        let options = resolved(22, "kk", None);

        let error = fixture
            .run(&options)
            .expect_err("concurrent setup must be rejected");
        assert!(
            format!("{error:#}").contains("另一个 peri ssh"),
            "{error:#}"
        );
        assert!(!ssh_dir.join("config").exists());
        let log = fixture.log();
        assert!(log.contains("ssh-copy-id"), "{log}");
        assert!(!log.contains("ssh [-G]"), "{log}");
        holder.unlock().expect("release config lock");
    }

    #[test]
    fn atomic_config_write_rejects_stale_expected_content() {
        let fixture = Fixture::new();
        let path = fixture.home.join("config");
        fs::write(&path, "concurrent\n").expect("write concurrent config");

        let written =
            super::super::write_ssh_config_atomic(&path, b"restored\n", Some("expected\n"))
                .expect("stale check must not fail");
        assert!(!written);
        assert_eq!(
            fs::read_to_string(&path).expect("preserved config"),
            "concurrent\n"
        );
    }

    #[test]
    fn setup_rejects_dangling_config_symlink() {
        use std::os::unix::fs::symlink;

        let fixture = Fixture::new();
        let ssh_dir = fixture.ssh_dir();
        fs::create_dir_all(&ssh_dir).expect("create ssh dir");
        let config_path = ssh_dir.join("config");
        let missing_target = ssh_dir.join("missing-config");
        symlink(&missing_target, &config_path).expect("create dangling symlink");
        let options = resolved(22, "kk", None);

        let error = fixture
            .run(&options)
            .expect_err("dangling config symlink must be rejected");
        assert!(format!("{error:#}").contains("符号链接"), "{error:#}");
        assert!(
            fs::symlink_metadata(&config_path)
                .expect("config symlink remains")
                .file_type()
                .is_symlink()
        );
        assert!(!missing_target.exists());
        let log = fixture.log();
        assert!(!log.contains("ssh [-G]"), "{log}");
        assert!(!log.contains("ssh [-o]"), "{log}");
    }

    #[test]
    fn setup_preserves_config_symlink_target() {
        use std::os::unix::fs::symlink;

        let fixture = Fixture::new();
        let ssh_dir = fixture.ssh_dir();
        fs::create_dir_all(&ssh_dir).expect("create ssh dir");
        let target_path = fixture.home.join("real_ssh_config");
        fs::write(&target_path, "# existing\n").expect("write symlink target");
        let config_path = ssh_dir.join("config");
        symlink(&target_path, &config_path).expect("create config symlink");
        let options = resolved(22, "kk", None);

        let outcome = fixture.run(&options).expect("setup must succeed");
        assert!(outcome.verified);
        assert!(
            fs::symlink_metadata(&config_path)
                .expect("config symlink remains")
                .file_type()
                .is_symlink()
        );
        let config = fs::read_to_string(&target_path).expect("updated target");
        assert!(config.starts_with("# existing\n"), "{config}");
        assert_eq!(config.matches("\nHost kk\n").count(), 1, "{config}");
    }

    #[test]
    fn setup_rejects_unverified_ipv6_zone_and_restores_config() {
        let fixture = Fixture::new();
        let target = parse_target("deploy@fe80::1%eth0").expect("valid target");
        let options =
            resolve_options(target, 22, "mybox".to_owned(), None).expect("options must resolve");
        fixture.set_ssh_g_output("hostname fe80::1\nuser deploy\nport 22\n");

        let error = fixture
            .run(&options)
            .expect_err("unverified IPv6 zone must be rejected");
        let message = format!("{error:#}");
        assert!(message.contains("HostName"), "{message}");
        assert!(message.contains("fe80::1%eth0"), "{message}");
        assert!(message.contains("fe80::1"), "{message}");
        assert!(message.contains("不一致"), "{message}");
        assert!(!fixture.ssh_dir().join("config").exists());
        let log = fixture.log();
        assert!(log.contains("ssh [-G] [mybox]"), "{log}");
        assert!(!log.contains("ssh [-o]"), "{log}");
    }

    #[test]
    fn setup_rejects_existing_host_config_conflict() {
        let fixture = Fixture::new();
        let ssh_dir = fixture.ssh_dir();
        fs::create_dir_all(&ssh_dir).expect("create existing ssh dir");
        let config_path = ssh_dir.join("config");
        let original = "# keep\nHost kk\n    HostName keep.example\n    User kk\n    Port 22\n";
        fs::write(&config_path, original).expect("write existing config");
        fixture.set_ssh_g_output("hostname keep.example\nuser kk\nport 22\n");

        let options = resolved(22, "kk", None);
        let error = fixture
            .run(&options)
            .expect_err("existing conflicting Host must be rejected");
        let message = format!("{error:#}");
        assert!(message.contains("keep.example"), "{message}");
        assert!(message.contains("10.0.0.1"), "{message}");
        assert!(message.contains("不一致"), "{message}");
        assert_eq!(
            fs::read_to_string(&config_path).expect("preserved config"),
            original
        );

        let log = fixture.log();
        assert!(log.contains("ssh [-G] [kk]"), "{log}");
        assert!(!log.contains("ssh [-o]"), "{log}");
    }

    #[test]
    fn setup_rejects_wildcard_conflict_and_restores_appended_config() {
        let fixture = Fixture::new();
        let ssh_dir = fixture.ssh_dir();
        fs::create_dir_all(&ssh_dir).expect("create existing ssh dir");
        let config_path = ssh_dir.join("config");
        let original = "Host *\n    User alice\n    Port 2200\n";
        fs::write(&config_path, original).expect("write existing config");
        fixture.set_ssh_g_output("hostname 10.0.0.1\nuser alice\nport 2200\n");

        let options = resolved(22, "kk", None);
        let error = fixture
            .run(&options)
            .expect_err("wildcard rule conflict must be rejected");
        let message = format!("{error:#}");
        assert!(message.contains("alice"), "{message}");
        assert!(message.contains("2200"), "{message}");
        assert_eq!(
            fs::read_to_string(&config_path).expect("preserved config"),
            original
        );

        let log = fixture.log();
        assert!(log.contains("ssh [-G] [kk]"), "{log}");
        assert!(!log.contains("ssh [-o]"), "{log}");
    }

    #[test]
    fn setup_reports_ssh_g_failure_and_restores_config() {
        let fixture = Fixture::new();
        fixture.set_ssh_g_exit(255);
        let options = resolved(22, "kk", None);

        let error = fixture
            .run(&options)
            .expect_err("ssh -G failure must fail setup");
        let message = format!("{error:#}");
        assert!(message.contains("ssh -G"), "{message}");
        assert!(message.contains("255"), "{message}");
        assert!(!fixture.ssh_dir().join("config").exists());
        assert!(!fixture.log().contains("ssh [-o]"), "{}", fixture.log());
    }

    #[test]
    fn setup_reports_missing_ssh_and_restores_config() {
        let fixture = Fixture::new();
        fs::remove_file(fixture.bin.join("ssh")).expect("remove fake ssh");
        let options = resolved(22, "kk", None);

        let error = fixture
            .run(&options)
            .expect_err("missing ssh must fail setup");
        let message = format!("{error:#}");
        assert!(message.contains("无法运行 ssh -G"), "{message}");
        assert!(!fixture.ssh_dir().join("config").exists());
        let log = fixture.log();
        assert!(log.contains("ssh-copy-id"), "{log}");
        assert!(!log.contains("ssh [-o]"), "{log}");
    }

    #[test]
    fn setup_rejects_malformed_ssh_g_output_and_restores_config() {
        for output in [
            "",
            "hostname 10.0.0.1\nuser kk\n",
            "hostname 10.0.0.1\nuser kk\nport 22\nuser other\n",
            "hostname 10.0.0.1\nuser kk\nport nope\n",
            "hostname\nuser kk\nport 22\n",
            "hostname 10.0.0.1 extra\nuser kk\nport 22\n",
            "hostname 10.0.0.1\nuser kk\nport 0\n",
        ] {
            let fixture = Fixture::new();
            fixture.set_ssh_g_output(output);
            let options = resolved(22, "kk", None);
            let error = fixture
                .run(&options)
                .expect_err("malformed ssh -G output must fail setup");
            let message = format!("{error:#}");
            assert!(message.contains("ssh -G"), "{output:?}: {message}");
            assert!(
                !fixture.ssh_dir().join("config").exists(),
                "{output:?}: appended config must be rolled back"
            );
            assert!(
                !fixture.log().contains("ssh [-o]"),
                "{output:?}: probe must not run"
            );
        }
    }

    #[test]
    fn interactive_alias_retries_empty_and_unsafe_input_until_valid() {
        let fixture = Fixture::new();
        fixture.set_ssh_g_output("hostname 10.0.0.1\nuser kk\nport 22\n");
        let request = Request {
            target: parse_target("kk@10.0.0.1").expect("valid target"),
            port: 22,
            alias: None,
            key: None,
        };
        let mut input = std::io::Cursor::new("\n   \n-bad\nbad alias\n*kk\n mybox \n");
        let mut output = Vec::new();
        let options = resolve_alias_from_input(
            &request,
            &fixture.home,
            Some(fixture.bin.as_os_str()),
            true,
            &mut input,
            &mut output,
        )
        .expect("valid alias must be accepted after retries");

        assert_eq!(options.alias, "mybox");
        assert_eq!(options.key_name, "id_ed25519_mybox");
        let output = String::from_utf8(output).expect("prompt output must be UTF-8");
        assert_eq!(
            output.matches("请输入这台机器的别名").count(),
            6,
            "{output}"
        );
        assert!(output.contains("别名不能为空"), "{output}");
        assert!(output.contains("不能以 '-' 开头"), "{output}");
        assert!(output.contains("不能包含空白"), "{output}");
        assert!(output.contains("只能包含 ASCII"), "{output}");
        let log = fixture.log();
        assert!(log.contains("ssh [-F]"), "{log}");
        assert!(log.contains("[-G] [mybox]"), "{log}");
        assert!(!log.contains("ssh-keygen"), "{log}");
        assert!(!log.contains("ssh-copy-id"), "{log}");
        assert!(
            !fixture.ssh_dir().exists(),
            "alias prompt must run before touching ~/.ssh"
        );
    }

    #[test]
    fn interactive_alias_reprompts_on_existing_host_and_resolution_conflict() {
        let fixture = Fixture::new();
        let ssh_dir = fixture.ssh_dir();
        fs::create_dir_all(&ssh_dir).expect("create ssh dir");
        let config_path = ssh_dir.join("config");
        let original = "# keep\n  host taken # existing\n    HostName other.example\n";
        fs::write(&config_path, original).expect("write existing config");
        fixture.set_ssh_g_output("hostname 10.0.0.1\nuser kk\nport 22\n");
        fixture.set_ssh_g_output_for("conflict", "hostname old.example\nuser kk\nport 22\n");
        let request = Request {
            target: parse_target("kk@10.0.0.1").expect("valid target"),
            port: 22,
            alias: None,
            key: None,
        };
        let mut input = std::io::Cursor::new("taken\nconflict\nmybox\n");
        let mut output = Vec::new();
        let options = resolve_alias_from_input(
            &request,
            &fixture.home,
            Some(fixture.bin.as_os_str()),
            true,
            &mut input,
            &mut output,
        )
        .expect("conflict-free alias must be accepted");

        assert_eq!(options.alias, "mybox");
        let output = String::from_utf8(output).expect("prompt output must be UTF-8");
        assert!(output.contains("已存在"), "{output}");
        assert!(output.contains("old.example"), "{output}");
        assert!(output.contains("10.0.0.1"), "{output}");
        let log = fixture.log();
        assert!(!log.contains("[-G] [taken]"), "{log}");
        assert!(log.contains("[-G] [conflict]"), "{log}");
        assert!(log.contains("[-G] [mybox]"), "{log}");
        assert_eq!(
            fs::read_to_string(&config_path).expect("preserved config"),
            original
        );
        let captured = fixture.last_ssh_config();
        assert!(captured.contains("Host mybox\n"), "{captured}");
        assert!(captured.contains("HostName 10.0.0.1\n"), "{captured}");
        assert!(captured.contains("User kk\n"), "{captured}");
        assert!(captured.contains("Port 22\n"), "{captured}");
        assert!(captured.contains("id_ed25519_mybox"), "{captured}");
    }

    #[test]
    fn interactive_alias_requires_terminal_when_alias_missing() {
        let fixture = Fixture::new();
        let request = Request {
            target: parse_target("kk@10.0.0.1").expect("valid target"),
            port: 22,
            alias: None,
            key: None,
        };
        let mut input = std::io::Cursor::new("mybox\n");
        let mut output = Vec::new();
        let error = resolve_alias_from_input(
            &request,
            &fixture.home,
            Some(fixture.bin.as_os_str()),
            false,
            &mut input,
            &mut output,
        )
        .expect_err("non-interactive stdin without --alias must fail");

        let message = format!("{error:#}");
        assert!(message.contains("不是交互终端"), "{message}");
        assert!(message.contains("--alias <name>"), "{message}");
        assert!(
            output.is_empty(),
            "non-TTY must not print an interactive prompt"
        );
        assert!(fixture.log().is_empty(), "{}", fixture.log());
        assert!(!fixture.ssh_dir().exists());
    }

    #[test]
    fn interactive_alias_reports_cancel_on_eof() {
        let fixture = Fixture::new();
        let ssh_dir = fixture.ssh_dir();
        fs::create_dir_all(&ssh_dir).expect("create ssh dir");
        fs::write(
            ssh_dir.join("config"),
            "Host taken\n    HostName other.example\n",
        )
        .expect("write existing config");
        let request = Request {
            target: parse_target("kk@10.0.0.1").expect("valid target"),
            port: 22,
            alias: None,
            key: None,
        };
        let mut input = std::io::Cursor::new("taken\n");
        let mut output = Vec::new();
        let error = resolve_alias_from_input(
            &request,
            &fixture.home,
            Some(fixture.bin.as_os_str()),
            true,
            &mut input,
            &mut output,
        )
        .expect_err("EOF after conflict must cancel");

        assert!(format!("{error:#}").contains("未输入别名"));
        let output = String::from_utf8(output).expect("prompt output must be UTF-8");
        assert!(output.contains("已存在"), "{output}");
        assert!(!fixture.log().contains("ssh-keygen"), "{}", fixture.log());
    }

    #[test]
    fn interactive_alias_keeps_ssh_g_failures_fatal() {
        let fixture = Fixture::new();
        fixture.set_ssh_g_exit(255);
        let request = Request {
            target: parse_target("kk@10.0.0.1").expect("valid target"),
            port: 22,
            alias: None,
            key: None,
        };
        let mut input = std::io::Cursor::new("mybox\n");
        let mut output = Vec::new();
        let error = resolve_alias_from_input(
            &request,
            &fixture.home,
            Some(fixture.bin.as_os_str()),
            true,
            &mut input,
            &mut output,
        )
        .expect_err("ssh -G failure must abort instead of reprompting");

        let message = format!("{error:#}");
        assert!(message.contains("ssh -G"), "{message}");
        assert!(message.contains("255"), "{message}");
        assert!(!fixture.ssh_dir().exists());
        assert!(!fixture.log().contains("ssh-keygen"), "{}", fixture.log());
    }
}
