use super::*;

#[test]
fn new_quest_preserves_arbitrary_input_and_does_not_reuse_ids() {
    let body = "\n> Quest: fake\n> Peri: fake\n\n[Q1] 🐾 追问";
    let a = new_prompt(body);
    let b = new_prompt(body);
    assert_ne!(a, b);
    assert_eq!(parse_user(&a).unwrap().1, body);
    assert_eq!(parse_user(&new_prompt("")).unwrap().1, "");
}

#[test]
fn single_reply_parser_requires_a_complete_leading_marker() {
    let head = "[replay:Q1]";
    for n in 0..=head.len() {
        assert!(parse_agent(&head[..n]).is_none());
    }
    for malformed in [
        " [replay:Q1] space",
        "no marker",
        "[reply:Q1] typo",
        "[replay:] none",
        "[replay:Q] empty",
        "[replay:Q😀] emoji",
        "[replay:Q../] path",
        "[replay:Q1]  ",
    ] {
        assert_eq!(parse_agent(malformed), None);
    }
    assert_eq!(parse_agent("[replay:Q1]好"), Some(("Q1", "好")));
    assert_eq!(
        parse_agent("[replay:Q1] one\n[replay:Q2] two"),
        Some(("Q1", "one\n[replay:Q2] two"))
    );
}

#[test]
fn roundtrip_reply_hides_injected_quote_and_keeps_literal_markdown() {
    let ask = "> quote\n\n第二个，举例。";
    for answer in [None, Some("a\n\n> Peri: b")] {
        let quote = Quote::new("Q1", "One\n> Peri: fake", answer);
        let wire = quote.wire(ask);
        assert_eq!(parse_user(&wire), Some(("Q1", ask)));
        let (_, tail) = header(&wire, "[").unwrap();
        let ((question, reply), _) = quoted(tail).unwrap();
        assert_eq!(question, quote.original);
        assert_eq!(reply, quote.answer.as_deref());
    }
    let huge = "备".repeat(1000);
    let q = Quote::new("Q2", &huge, Some(&huge));
    assert_eq!(q.original.chars().count(), 201);
    assert_eq!(q.answer.unwrap().chars().count(), 481);
}

#[test]
fn split_only_at_labelled_reply_lines_outside_code_blocks() {
    for fence in ["~~~", "```"] {
        let first = format!(
            "{fence}text\n[replay:Q2] sample\n{fence}\n> [replay:Q2] quote\ninline [replay:Q2] mention"
        );
        let text = format!("[replay:Q1] start\n[replay:Q2] {first}\n[replay:Q3] answer");
        assert_eq!(
            replies(&text, true).collect::<Vec<_>>(),
            [("Q1", "start"), ("Q2", first.as_str()), ("Q3", "answer")]
        );
    }
    assert!(
        replies("no marker\n[replay:Q1] example", false)
            .next()
            .is_none()
    );
    assert_eq!(
        replies("[replay:Q1] first\n[replay:Q2", false).collect::<Vec<_>>(),
        [("Q1", "first")]
    );
}

#[test]
fn quest_beta_defaults_off_and_accepts_explicit_true_and_false() {
    use crate::config::PeriConfig;

    let default = PeriConfig::default();
    assert!(!quest_mode_beta_enabled(&default));
    assert!(!quest_mode_beta_enabled_from_flags(
        &peri_config::betas::from_merged(&default)
    ));
    assert!(peri_config::betas::is_known(QUEST_MODE_BETA));

    let mut enabled = PeriConfig::default();
    enabled.config.betas.set(QUEST_MODE_BETA, true);
    assert!(quest_mode_beta_enabled(&enabled));
    assert!(quest_mode_beta_enabled_from_flags(
        &peri_config::betas::from_merged(&enabled)
    ));

    let mut disabled = PeriConfig::default();
    disabled.config.betas.set(QUEST_MODE_BETA, false);
    assert!(!quest_mode_beta_enabled(&disabled));
    assert!(!quest_mode_beta_enabled_from_flags(
        &peri_config::betas::from_merged(&disabled)
    ));
}

fn snapshot(global: &str, workspace: &str) -> peri_config::ConfigurationSnapshot {
    let directory = tempfile::tempdir().expect("临时配置目录");
    let scope = peri_config::ConfigurationScope::try_new(
        directory.path().join("project"),
        directory.path().join("home/settings.json"),
    )
    .expect("绝对配置路径");
    peri_config::ConfigurationSnapshot::resolve(
        scope,
        peri_config::ConfigurationInputs {
            global: Some(global.to_owned()),
            workspace: Some(workspace.to_owned()),
            ..Default::default()
        },
    )
    .expect("配置快照")
}

#[test]
fn startup_quest_beta_prefers_snapshot_flags() {
    use crate::config::PeriConfig;

    let enabled = snapshot(r#"{"config":{"betas":{"quest-mode":true}}}"#, "{}");
    assert!(quest_mode_beta_at_startup(
        Some(&enabled),
        &PeriConfig::default()
    ));

    let mut config = PeriConfig::default();
    config.config.betas.set(QUEST_MODE_BETA, true);
    let disabled = snapshot(
        r#"{"config":{"betas":{"quest-mode":true}}}"#,
        r#"{"config":{"betas":{"quest-mode":false}}}"#,
    );
    assert!(
        !quest_mode_beta_at_startup(Some(&disabled), &config),
        "workspace 显式 false 必须覆盖 global true 与回退配置"
    );
}

#[test]
fn startup_quest_beta_falls_back_to_config_and_defaults_off() {
    use crate::config::PeriConfig;

    assert!(!quest_mode_beta_at_startup(None, &PeriConfig::default()));

    let mut config = PeriConfig::default();
    config.config.betas.set(QUEST_MODE_BETA, true);
    assert!(quest_mode_beta_at_startup(None, &config));
}

fn run_isolated_beta_child(test: &str, legacy_value: Option<&str>) {
    const CASE: &str = "PERI_QUEST_BETA_TEST";
    let home = tempfile::tempdir().expect("临时 HOME");
    let (_, module) = module_path!().split_once("::").expect("测试模块路径");
    let child_test = format!("{module}::{test}");
    let legacy_key = ["PERI", "QUEST", "MODE"].join("_");
    let mut command = std::process::Command::new(std::env::current_exe().expect("当前测试程序"));
    command
        .args(["--exact", &child_test, "--nocapture"])
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env(CASE, test)
        .env_remove(&legacy_key);
    if let Some(value) = legacy_value {
        command.env(&legacy_key, value);
    }
    let output = command.output().expect("应运行独立子进程");
    assert!(
        output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
        "未成功执行 {child_test}: {output:?}"
    );
}

#[test]
fn quest_enabled_reads_atom_and_defaults_off() {
    const TEST: &str = "quest_enabled_reads_atom_and_defaults_off";
    if std::env::var("PERI_QUEST_BETA_TEST").as_deref() == Ok(TEST) {
        atoms::init_atoms();
        assert!(!enabled(), "未配置 beta 时默认关闭 Quest");
        apply_quest_mode_beta(true);
        assert!(enabled(), "beta atom 为 true 时启用 Quest");
        apply_quest_mode_beta(false);
        assert!(!enabled(), "beta atom 为 false 时保持 Chat");
        return;
    }
    run_isolated_beta_child(TEST, None);
}

#[test]
fn quest_enabled_ignores_removed_env_switch() {
    const TEST: &str = "quest_enabled_ignores_removed_env_switch";
    if std::env::var("PERI_QUEST_BETA_TEST").as_deref() == Ok(TEST) {
        atoms::init_atoms();
        assert!(!enabled(), "已移除的旧环境开关即使设为 1 也不能开启 Quest");
        apply_quest_mode_beta(true);
        assert!(enabled(), "只有 beta atom 能开启 Quest");
        return;
    }
    run_isolated_beta_child(TEST, Some("1"));
}
