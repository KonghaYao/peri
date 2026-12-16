//! CLI 参数解析集成测试

use clap::Parser;
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "peri")]
struct TestCli {
    #[arg(short = 'p', long = "print")]
    print: Option<Option<String>>,
    #[arg(long = "output-format", visible_alias = "outputFormat")]
    output_format: Option<String>,
    #[arg(long = "max-turns", visible_alias = "maxTurns")]
    max_turns: Option<u32>,
    #[arg(long = "bare")]
    bare: bool,
    #[arg(long = "permission-mode", visible_alias = "permissionMode")]
    permission_mode: Option<String>,
    #[arg(long = "dangerously-skip-permissions")]
    skip_permissions: bool,
    #[arg(long = "model")]
    model: Option<String>,
    #[arg(long = "effort")]
    effort: Option<String>,
    #[arg(short = 'c', long = "continue")]
    cont: bool,
    #[arg(short = 'r', long = "resume")]
    resume: Option<Option<String>>,
    #[arg(long = "session-id", visible_alias = "sessionId")]
    session_id: Option<String>,
    #[arg(short = 'n', long = "name")]
    session_name: Option<String>,
    #[arg(long = "no-session-persistence")]
    no_session_persistence: bool,
    #[arg(long = "allowedTools", visible_alias = "allowed-tools")]
    allowed_tools: Option<Vec<String>>,
    #[arg(long = "disallowedTools", visible_alias = "disallowed-tools")]
    disallowed_tools: Option<Vec<String>>,
    #[arg(long = "settings")]
    settings: Option<String>,
    #[arg(long = "config-file", visible_alias = "configFile")]
    config_file: Option<PathBuf>,
    #[arg(long = "db-path", visible_alias = "dbPath")]
    db_path: Option<PathBuf>,
    #[arg(long = "session-store", visible_alias = "sessionStore")]
    session_store: Option<String>,
    #[arg(
        long = "session-store-token-env",
        visible_alias = "sessionStoreTokenEnv"
    )]
    session_store_token_env: Option<String>,
    #[arg(long = "session-store-engine", visible_alias = "sessionStoreEngine")]
    session_store_engine: Option<String>,
}

#[test]
fn test_print_with_prompt() {
    let cli = TestCli::try_parse_from(["peri", "-p", "hello world"]);
    assert!(cli.is_ok());
    let cli = cli.expect("print with prompt: the unwrap fixture operation uses valid inputs");
    assert_eq!(cli.print, Some(Some("hello world".to_string())));
}

#[test]
fn test_print_without_prompt() {
    let cli = TestCli::try_parse_from(["peri", "-p"]);
    assert!(cli.is_ok());
    let cli = cli.expect("print without prompt: the unwrap fixture operation uses valid inputs");
    assert_eq!(cli.print, Some(None));
}

#[test]
fn test_output_format_aliases() {
    let cli = TestCli::try_parse_from(["peri", "--output-format", "json"]);
    assert!(cli.is_ok());
    let cli = TestCli::try_parse_from(["peri", "--outputFormat", "json"]);
    assert!(cli.is_ok());
}

#[test]
fn test_permission_mode_aliases() {
    let cli = TestCli::try_parse_from(["peri", "--permission-mode", "bypass"]);
    assert!(cli.is_ok());
    let cli = TestCli::try_parse_from(["peri", "--permissionMode", "bypass"]);
    assert!(cli.is_ok());
}

#[test]
fn test_allowed_tools() {
    let cli = TestCli::try_parse_from(["peri", "--allowedTools", "Bash", "--allowedTools", "Edit"]);
    assert!(cli.is_ok());
    let cli = cli.expect("allowed tools: the unwrap fixture operation uses valid inputs");
    assert_eq!(
        cli.allowed_tools,
        Some(vec!["Bash".to_string(), "Edit".to_string()])
    );
}

#[test]
fn test_resume_with_value() {
    let cli = TestCli::try_parse_from(["peri", "-r", "abc-123"]);
    assert!(cli.is_ok());
    let cli = cli.expect("resume with value: the unwrap fixture operation uses valid inputs");
    assert_eq!(cli.resume, Some(Some("abc-123".to_string())));
}

#[test]
fn test_resume_without_value() {
    let cli = TestCli::try_parse_from(["peri", "-r"]);
    assert!(cli.is_ok());
    let cli = cli.expect("resume without value: the unwrap fixture operation uses valid inputs");
    assert_eq!(cli.resume, Some(None));
}

#[test]
fn test_meta_session_nested_grammar() {
    let cli = Cli::try_parse_from([
        "peri",
        "--db-path",
        "/tmp/threads.db",
        "meta",
        "session",
        "550e8400-e29b-41d4-a716-446655440000",
        "--json",
    ])
    .expect("meta session nested grammar: the fixture command-line arguments must parse");
    assert_eq!(cli.db_path, Some(PathBuf::from("/tmp/threads.db")));
    let Some(Commands::Meta {
        action: MetaAction::Session { session_id, json },
    }) = cli.command
    else {
        panic!("expected meta session command");
    };
    assert_eq!(session_id, "550e8400-e29b-41d4-a716-446655440000");
    assert!(json);
}

#[test]
fn test_meta_session_requires_explicit_id() {
    assert!(Cli::try_parse_from(["peri", "meta", "session"]).is_err());
}

#[test]
fn test_meta_rejects_unknown_expansions() {
    assert!(
        Cli::try_parse_from([
            "peri",
            "meta",
            "session",
            "550e8400-e29b-41d4-a716-446655440000",
            "--include",
            "messages",
        ])
        .is_err()
    );
    assert!(Cli::try_parse_from(["peri", "meta", "list"]).is_err());
}

#[test]
fn test_print_conflicts_with_meta() {
    let cli = Cli::try_parse_from([
        "peri",
        "--print=prompt",
        "meta",
        "session",
        "550e8400-e29b-41d4-a716-446655440000",
    ])
    .expect("print conflicts with meta: the fixture command-line arguments must parse");
    assert!(super::validate_cli(&cli).is_err());
}

#[test]
fn test_meta_rejects_every_unrelated_top_level_option() {
    let cases: &[&[&str]] = &[
        &["--print=prompt"],
        &["--output-format", "json"],
        &["--max-turns", "1"],
        &["--bare"],
        &["--permission-mode", "default"],
        &["--dangerously-skip-permissions"],
        &["--model", "sonnet"],
        &["--effort", "high"],
        &["--continue"],
        &["--resume=session"],
        &["--session-id", "550e8400-e29b-41d4-a716-446655440000"],
        &["--name", "name"],
        &["--no-session-persistence"],
        &["--allowedTools", "Bash"],
        &["--disallowedTools", "Edit"],
        &["--settings", "{}"],
        &["--config-file", "/tmp/settings.json"],
    ];

    for unrelated in cases {
        let mut args = vec!["peri"];
        args.extend_from_slice(unrelated);
        args.extend_from_slice(&["meta", "session", "550e8400-e29b-41d4-a716-446655440000"]);
        let cli = Cli::try_parse_from(args).expect("meta rejects every unrelated top level option: the fixture command-line arguments must parse");
        assert!(
            super::validate_cli(&cli).is_err(),
            "Meta accepted unrelated option: {unrelated:?}"
        );
    }
}

#[test]
fn test_argv_meta_detection_respects_top_level_subcommand_position() {
    let ordinary_cases: &[&[&str]] = &[
        &["-p", "meta", "--help"],
        &["--print", "meta", "--help"],
        &["-r", "meta", "--help"],
        &["--resume", "meta", "--help"],
        &["--model", "meta"],
        &["--model", "meta", "--definitely-invalid"],
        &["--model", "meta", "--settings"],
        &["--model", "meta", "--effort"],
        &[
            "--db-path",
            "meta",
            "session",
            "550e8400-e29b-41d4-a716-446655440000",
        ],
        &[
            "--definitely-invalid",
            "value",
            "meta",
            "session",
            "550e8400-e29b-41d4-a716-446655440000",
        ],
        &[
            "--help",
            "meta",
            "session",
            "550e8400-e29b-41d4-a716-446655440000",
        ],
        &["-p", "meta", "value"],
        &["--resume", "meta", "value"],
    ];
    for ordinary in ordinary_cases {
        let mut args = vec![OsString::from("peri")];
        args.extend(ordinary.iter().map(OsString::from));
        assert!(
            !super::argv_requests_meta(&args, &Cli::try_parse_from(&args)),
            "ordinary argv was classified as Meta: {ordinary:?}"
        );
    }

    let meta_cases: &[&[&str]] = &[
        &[
            "--db-path",
            "threads.db",
            "meta",
            "session",
            "550e8400-e29b-41d4-a716-446655440000",
        ],
        &["meta", "session"],
        &["meta", "list"],
        &[
            "-p",
            "meta",
            "session",
            "550e8400-e29b-41d4-a716-446655440000",
        ],
        &[
            "--print",
            "meta",
            "session",
            "550e8400-e29b-41d4-a716-446655440000",
        ],
        &[
            "-r",
            "meta",
            "session",
            "550e8400-e29b-41d4-a716-446655440000",
        ],
        &[
            "--resume",
            "meta",
            "session",
            "550e8400-e29b-41d4-a716-446655440000",
        ],
        &[
            "--definitely-invalid",
            "meta",
            "session",
            "550e8400-e29b-41d4-a716-446655440000",
            "--json",
        ],
        &[
            "--db-path",
            "--definitely-invalid",
            "meta",
            "session",
            "550e8400-e29b-41d4-a716-446655440000",
            "--json",
        ],
        &[
            "--bare",
            "--unknown",
            "meta",
            "session",
            "550e8400-e29b-41d4-a716-446655440000",
        ],
    ];
    for meta in meta_cases {
        let mut args = vec![OsString::from("peri")];
        args.extend(meta.iter().map(OsString::from));
        assert!(
            super::argv_requests_meta(&args, &Cli::try_parse_from(&args)),
            "Meta argv was not classified as Meta: {meta:?}"
        );
    }

    let other_command = [
        OsString::from("peri"),
        OsString::from("acp"),
        OsString::from("--model"),
        OsString::from("meta"),
    ];
    assert!(!super::argv_requests_meta(
        &other_command,
        &Cli::try_parse_from(&other_command)
    ));
}

#[test]
fn test_combined_model_effort() {
    let cli = TestCli::try_parse_from(["peri", "--model", "sonnet", "--effort", "high"]);
    assert!(cli.is_ok());
    let cli = cli.expect("combined model effort: the unwrap fixture operation uses valid inputs");
    assert_eq!(cli.model, Some("sonnet".to_string()));
    assert_eq!(cli.effort, Some("high".to_string()));
}

#[test]
fn test_disallowed_tools_alias() {
    let cli = TestCli::try_parse_from(["peri", "--disallowed-tools", "WebFetch"]);
    assert!(cli.is_ok());
    let cli = cli.expect("disallowed tools alias: the unwrap fixture operation uses valid inputs");
    assert_eq!(cli.disallowed_tools, Some(vec!["WebFetch".to_string()]));
}

use super::Cli;
use super::Commands;
use super::MetaAction;
use super::OsString;

// ─── 全局配置/数据库路径参数（Slice C1）─────────────────────────────────────

#[test]
fn test_config_file_flag_parses() {
    let cli = TestCli::try_parse_from(["peri", "--config-file", "/tmp/cfg.json"])
        .expect("config file flag parses: the fixture command-line arguments must parse");
    assert_eq!(cli.config_file, Some(PathBuf::from("/tmp/cfg.json")));
}

#[test]
fn test_config_file_alias_parses() {
    let cli = TestCli::try_parse_from(["peri", "--configFile", "/tmp/cfg.json"])
        .expect("config file alias parses: the fixture command-line arguments must parse");
    assert_eq!(cli.config_file, Some(PathBuf::from("/tmp/cfg.json")));
}

#[test]
fn test_config_file_equals_form_parses() {
    let cli = TestCli::try_parse_from(["peri", "--config-file=/tmp/cfg.json"])
        .expect("config file equals form parses: the fixture command-line arguments must parse");
    assert_eq!(cli.config_file, Some(PathBuf::from("/tmp/cfg.json")));
}

#[test]
fn test_config_file_camel_equals_form_parses() {
    let cli = TestCli::try_parse_from(["peri", "--configFile=/tmp/cfg.json"]).expect(
        "config file camel equals form parses: the fixture command-line arguments must parse",
    );
    assert_eq!(cli.config_file, Some(PathBuf::from("/tmp/cfg.json")));
}

#[test]
fn test_db_path_flag_parses() {
    let cli = TestCli::try_parse_from(["peri", "--db-path", "/tmp/threads.db"])
        .expect("db path flag parses: the fixture command-line arguments must parse");
    assert_eq!(cli.db_path, Some(PathBuf::from("/tmp/threads.db")));
}

#[test]
fn test_db_path_alias_parses() {
    let cli = TestCli::try_parse_from(["peri", "--dbPath", "/tmp/threads.db"])
        .expect("db path alias parses: the fixture command-line arguments must parse");
    assert_eq!(cli.db_path, Some(PathBuf::from("/tmp/threads.db")));
}

#[test]
fn test_config_file_missing_value_errors() {
    assert!(TestCli::try_parse_from(["peri", "--config-file"]).is_err());
}

#[test]
fn test_db_path_missing_value_errors() {
    assert!(TestCli::try_parse_from(["peri", "--db-path"]).is_err());
}

#[test]
fn test_config_file_and_db_path_combined() {
    let cli = TestCli::try_parse_from([
        "peri",
        "--config-file",
        "/tmp/cfg.json",
        "--db-path",
        "/tmp/threads.db",
    ])
    .expect("config file and db path combined: the fixture command-line arguments must parse");
    assert_eq!(cli.config_file, Some(PathBuf::from("/tmp/cfg.json")));
    assert_eq!(cli.db_path, Some(PathBuf::from("/tmp/threads.db")));
}

#[test]
fn test_real_cli_parses_config_and_db_flags() {
    // 直测真实 Cli（防 TestCli 镜像漂移）
    let cli = Cli::try_parse_from([
        "peri",
        "--config-file=/tmp/cfg.json",
        "--db-path",
        "/tmp/threads.db",
    ])
    .expect("real cli parses config and db flags: the fixture command-line arguments must parse");
    assert_eq!(cli.config_file, Some(PathBuf::from("/tmp/cfg.json")));
    assert_eq!(cli.db_path, Some(PathBuf::from("/tmp/threads.db")));
}

#[test]
fn test_session_store_flags_parse() {
    let cli = TestCli::try_parse_from([
        "peri",
        "--session-store",
        "env:DATABASE_URL",
        "--session-store-token-env",
        "PERI_PG_PASSWORD",
        "--session-store-engine",
        "postgres",
    ])
    .expect("session store flags parse: the fixture command-line arguments must parse");
    assert_eq!(cli.session_store.as_deref(), Some("env:DATABASE_URL"));
    assert_eq!(
        cli.session_store_token_env.as_deref(),
        Some("PERI_PG_PASSWORD")
    );
    assert_eq!(cli.session_store_engine.as_deref(), Some("postgres"));
}

#[test]
fn test_session_store_camel_aliases_parse() {
    let cli = TestCli::try_parse_from([
        "peri",
        "--sessionStore",
        "/tmp/threads.db",
        "--sessionStoreTokenEnv",
        "PERI_TEST_TOKEN",
        "--sessionStoreEngine",
        "postgresql",
    ])
    .expect("session store camel aliases parse: the fixture command-line arguments must parse");
    assert_eq!(cli.session_store.as_deref(), Some("/tmp/threads.db"));
    assert_eq!(
        cli.session_store_token_env.as_deref(),
        Some("PERI_TEST_TOKEN")
    );
    assert_eq!(cli.session_store_engine.as_deref(), Some("postgresql"));
}

#[test]
fn test_session_store_missing_value_errors() {
    assert!(TestCli::try_parse_from(["peri", "--session-store"]).is_err());
    assert!(TestCli::try_parse_from(["peri", "--session-store-token-env"]).is_err());
    assert!(TestCli::try_parse_from(["peri", "--session-store-engine"]).is_err());
}

#[test]
fn test_real_cli_parses_session_store_flags() {
    // 直测真实 Cli（防 TestCli 镜像漂移）
    let cli = Cli::try_parse_from([
        "peri",
        "--session-store=env:DATABASE_URL",
        "--session-store-token-env=PERI_PG_PASSWORD",
        "--session-store-engine=postgres",
    ])
    .expect("real cli parses session store flags: the fixture command-line arguments must parse");
    assert_eq!(cli.session_store.as_deref(), Some("env:DATABASE_URL"));
    assert_eq!(
        cli.session_store_token_env.as_deref(),
        Some("PERI_PG_PASSWORD")
    );
    assert_eq!(cli.session_store_engine.as_deref(), Some("postgres"));
}

/// [回归测试] 退役的审批快捷参数不得再被真实 CLI 接受。
#[test]
fn test_removed_approve_flags_are_rejected() {
    for flag in ["-a", "--approve"] {
        let error = Cli::try_parse_from(["peri", flag])
            .err()
            .expect("removed flag accepted");
        assert_eq!(error.kind(), clap::error::ErrorKind::UnknownArgument);
    }
}

#[test]
fn test_real_cli_accepts_explicit_default_permission_mode() {
    let cli = Cli::try_parse_from(["peri", "--permission-mode", "default"]).expect("real cli accepts explicit default permission mode: the fixture command-line arguments must parse");
    assert_eq!(cli.permission_mode.as_deref(), Some("default"));
}

// ─── 会话选择参数的校验边界（P1-1 / P1-2）──────────────────────────────────

#[test]
fn resume_without_value_is_rejected_by_validation() {
    let cli = Cli::try_parse_from(["peri", "-r"]).expect("resume without value is rejected by validation: the fixture command-line arguments must parse");
    assert_eq!(cli.resume, Some(None), "解析仍接受可选值，校验负责拒绝");
    let error = super::validate_cli(&cli).expect_err("无值 -r 必须被拒绝");
    assert!(error.contains("--resume"), "{error}");
    assert!(error.contains("session ID"), "{error}");
}

#[test]
fn resume_with_empty_value_is_rejected() {
    let cases: &[&[&str]] = &[&["peri", "-r", ""], &["peri", "--resume="]];
    for args in cases {
        let cli = Cli::try_parse_from(*args).expect(
            "resume with empty value is rejected: the fixture command-line arguments must parse",
        );
        let error = super::validate_cli(&cli).expect_err("空会话 ID 必须被拒绝");
        assert!(error.contains("--resume"), "{error}");
        assert!(error.contains("non-empty"), "{error}");
    }
}

#[test]
fn print_rejects_resume_before_startup() {
    let cli = Cli::try_parse_from(["peri", "-p", "-r", "session-a"]).expect(
        "print rejects resume before startup: the fixture command-line arguments must parse",
    );
    let error = super::validate_cli(&cli).expect_err("print 模式不得静默忽略 -r");
    assert!(error.contains("print"), "{error}");
    assert!(error.contains("--resume"), "{error}");
}

#[test]
fn continue_with_resume_is_rejected() {
    let cli = Cli::try_parse_from(["peri", "-c", "-r", "session-a"])
        .expect("continue with resume is rejected: the fixture command-line arguments must parse");
    let error = super::validate_cli(&cli).expect_err("-c 与 -r 必须冲突");
    assert!(error.contains("--continue"), "{error}");
    assert!(error.contains("--resume"), "{error}");
}

#[test]
fn valid_resume_still_passes_validation() {
    let cli = Cli::try_parse_from(["peri", "-r", "session-a"]).expect(
        "valid resume still passes validation: the fixture command-line arguments must parse",
    );
    assert!(super::validate_cli(&cli).is_ok());
}
