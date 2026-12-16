use std::future::ready;
use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::Parser;
use peri_acp_types::session_resources::AccessMode;
use peri_acp_types::session_store::SessionStoreLocator;

use super::{
    Cli, Commands, ExportCancelled, ExportProgress, ExportReport, SessionAction, monitor_export,
    read_only_deployment, summary,
};

const UUID: &str = "550E8400-E29B-41D4-A716-446655440000";

#[test]
fn export_defaults_to_private_path_without_inherited_data() {
    let cli = Cli::try_parse_from(["peri", "session", "export", UUID])
        .expect("the minimal session export command must parse");
    let deployment = read_only_deployment(&cli).expect("the default store must be valid");
    assert_eq!(deployment.access(), AccessMode::ReadOnly);
    assert_eq!(deployment.locator(), &SessionStoreLocator::Default);
    let Some(Commands::Session {
        action:
            SessionAction::Export {
                session_id,
                output: None,
                include_inherited: false,
            },
    }) = cli.command
    else {
        panic!("unexpected default session export arguments");
    };
    assert_eq!(session_id, UUID, "stored UUID spelling must be preserved");
}

#[test]
fn export_accepts_target_and_inherited_opt_in() {
    let cli = Cli::try_parse_from([
        "peri",
        "--db-path",
        "a.db",
        "session",
        "export",
        UUID,
        "-o",
        "全树 导出.jsonl",
        "--include-inherited",
    ])
    .expect("the explicit export command must parse");
    let deployment = read_only_deployment(&cli).expect("the named store must be valid");
    assert_eq!(deployment.access(), AccessMode::ReadOnly);
    assert_eq!(
        deployment.locator(),
        &SessionStoreLocator::LocalPath(PathBuf::from("a.db"))
    );
    let Some(Commands::Session {
        action:
            SessionAction::Export {
                output: Some(path),
                include_inherited: true,
                ..
            },
    }) = cli.command
    else {
        panic!("explicit output and inherited opt-in must survive parsing");
    };
    assert_eq!(path, Path::new("全树 导出.jsonl"));
}

#[test]
fn remote_export_keeps_the_selected_store_read_only() {
    let cli = Cli::try_parse_from([
        "peri",
        "--session-store",
        "env:PERI_TEST_DB",
        "--session-store-token-env",
        "PERI_TEST_PASSWORD",
        "session",
        "export",
        UUID,
    ])
    .expect("the remote store selector must parse");
    let deployment =
        read_only_deployment(&cli).expect("the locator need not resolve at parse time");
    assert_eq!(deployment.access(), AccessMode::ReadOnly);
    assert_eq!(
        deployment.locator(),
        &SessionStoreLocator::Locator("env:PERI_TEST_DB".into())
    );
    assert_eq!(deployment.credential_env_name(), Some("PERI_TEST_PASSWORD"));
}

#[test]
fn session_export_requires_an_explicit_valid_id() {
    for args in [
        vec!["peri", "session", "export"],
        vec!["peri", "session", "export", "latest"],
        vec!["peri", "session", "export", "--include-inherited"],
    ] {
        assert!(Cli::try_parse_from(&args).is_err(), "accepted {args:?}");
    }
}

#[test]
fn export_rejects_startup_and_conflicting_store_options() {
    for options in [
        &["--setup"][..],
        &["--model", "example"],
        &["--settings", "{}"],
        &["--resume", UUID],
        &["--db-path", "a.db", "--session-store", "b.db"],
    ] {
        let mut args = vec!["peri"];
        args.extend_from_slice(options);
        args.extend(["session", "export", UUID]);
        let cli = Cli::try_parse_from(args).expect("flag combinations reach startup validation");
        assert!(read_only_deployment(&cli).is_err(), "accepted {options:?}");
    }
}

#[tokio::test]
async fn interrupt_does_not_drop_cleanup_or_hide_cancellation() {
    let progress = ExportProgress::default();
    let mut released = false;
    let export = async {
        tokio::task::yield_now().await;
        assert!(progress.is_cancelled());
        released = true;
        Err(ExportCancelled.into())
    };
    let error = monitor_export(export, ready(Ok(())), &progress)
        .await
        .expect_err("the cancelled export must fail");
    assert!(error.is::<ExportCancelled>());
    assert!(released, "interrupt returned before cleanup");
}

#[tokio::test]
async fn interrupt_does_not_mask_a_concurrent_write_error() {
    let progress = ExportProgress::default();
    let export = async {
        tokio::task::yield_now().await;
        anyhow::bail!("disk full")
    };
    let error = monitor_export(export, ready(Ok(())), &progress)
        .await
        .expect_err("the write failure must survive the interrupt");
    assert_eq!(error.to_string(), "disk full");
}

#[test]
fn summary_distinguishes_the_root_from_descendants_and_escapes_controls() {
    let output = summary(&ExportReport {
        path: "测试\n导出.jsonl".into(),
        threads: 3,
        messages: 18,
        bytes: 9876,
        elapsed: Duration::from_millis(200),
    });
    assert_eq!(output.lines().count(), 1);
    assert!(output.contains("测试\\n导出.jsonl"));
    assert!(output.contains("2 个子会话"));
    assert!(output.contains("18 条自有消息"));
    assert!(output.contains("9876 字节"));
    assert!(output.contains("快照建立时已提交"));
}

#[test]
fn terminal_diagnostics_keep_paths_copyable_without_control_sequences() {
    let line = super::terminal_text("C:\\exports\\case '1'.jsonl\u{1b}[31m\r");
    assert_eq!(line, r"C:\exports\case '1'.jsonl\u{1b}[31m\r");
}
