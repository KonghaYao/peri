//! One-shot, read-only session commands. The CLI never restores a running agent.
use std::io::{self, IsTerminal};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use super::session_export::{ExportCancelled, ExportProgress, ExportReport, export_session};
use anyhow::{Context, Result};
use clap::{CommandFactory, Subcommand};
use peri_acp_types::session_store::SessionStoreDeployment;
use uuid::Uuid;

use super::{Cli, Commands, cli_args, cli_meta, startup::read_only_deployment};

#[derive(Subcommand)]
pub(super) enum SessionAction {
    /// 将会话及所有层级子会话导出到一个 JSONL 文件
    ///
    /// 只读取快照建立时已提交的数据。消息和工具输出可能含敏感信息，分享前请检查。
    Export {
        /// 导出起点的完整 UUID。指定子会话时，只导出它和它的后代
        #[arg(value_parser = parse_session_id)]
        session_id: String,
        /// 输出文件路径，默认保存到 ~/.peri/exports/，不覆盖已有文件
        #[arg(short, long, value_name = "FILE")]
        output: Option<PathBuf>,
        /// 额外保存继承快照，可能包含来自子树外的父会话正文并增大文件
        #[arg(long)]
        include_inherited: bool,
    },
}

fn parse_session_id(value: &str) -> Result<String, &'static str> {
    Uuid::parse_str(value).map_err(|_| "session ID must be a UUID")?;
    // The persisted key is text. Normalizing a valid UUID can change the lookup.
    Ok(value.to_owned())
}

pub(super) fn run_before_configuration(cli: Cli) -> Result<()> {
    let deployment = read_only_deployment(&cli).unwrap_or_else(|message| {
        Cli::command()
            .error(clap::error::ErrorKind::ArgumentConflict, message)
            .exit()
    });
    let Some(Commands::Session { action }) = cli.command else {
        anyhow::bail!("expected a session command");
    };
    // Drop the runtime before taking an explicit process exit on cancellation.
    let result = cli_args::build_runtime()?.block_on(run_export(deployment, action));
    match result {
        Ok(report) => {
            println!("{}", summary(&report));
            Ok(())
        }
        Err(error) if error.is::<ExportCancelled>() => {
            eprintln!("已取消导出。");
            std::process::exit(130);
        }
        Err(error) => {
            eprintln!("导出失败。{}", terminal_text(&format!("{error:#}")));
            std::process::exit(1);
        }
    }
}

async fn run_export(
    deployment: SessionStoreDeployment,
    action: SessionAction,
) -> Result<ExportReport> {
    let SessionAction::Export {
        session_id,
        output,
        include_inherited,
    } = action;
    let interrupt = tokio::signal::ctrl_c();
    tokio::pin!(interrupt);
    let sessions = tokio::select! {
        biased;
        signal = &mut interrupt => {
            signal.context("无法监听 Ctrl+C")?;
            return Err(ExportCancelled.into());
        }
        sessions = cli_meta::open_read_only_sessions(&deployment) => sessions?,
    };
    eprintln!("导出文件可能含敏感消息和工具输出，分享前请检查。按 Ctrl+C 取消。");
    if include_inherited {
        eprintln!("已启用继承快照，文件可能包含所选子树之外的父会话正文。");
    }
    let progress = Arc::new(ExportProgress::default());
    let export = export_session(
        sessions,
        session_id,
        output,
        include_inherited,
        progress.clone(),
    );
    monitor_export(export, interrupt, &progress).await
}

async fn monitor_export(
    export: impl Future<Output = Result<ExportReport>>,
    interrupt: impl Future<Output = io::Result<()>>,
    progress: &ExportProgress,
) -> Result<ExportReport> {
    let interactive = io::stderr().is_terminal();
    tokio::pin!(export, interrupt);
    loop {
        tokio::select! {
            biased;
            result = &mut export => return result,
            signal = &mut interrupt => {
                // Keep polling until the writer has released its snapshot and removed
                // the temporary file. A publish that already won the race is success.
                match signal {
                    Ok(()) => progress.cancel(),
                    Err(error) => eprintln!("无法监听 Ctrl+C，继续导出。{error}"),
                }
                return export.await;
            }
            _ = peri_time::sleep(Duration::from_secs(1)), if interactive => {
                eprintln!("正在导出… {} 个会话，{} 条消息，{} 字节",
                    progress.threads(), progress.messages(), progress.bytes());
            }
        }
    }
}

/// Preserve copyable paths (including Windows separators) while keeping untrusted
/// file names and store diagnostics from injecting terminal controls.
fn terminal_text(text: &str) -> String {
    let mut rendered = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch.is_control() {
            rendered.extend(ch.escape_debug());
        } else {
            rendered.push(ch);
        }
    }
    rendered
}

fn summary(report: &ExportReport) -> String {
    format!(
        "已导出 {}（含 {} 个子会话，{} 条自有消息，{} 字节，耗时 {:.2?}）。仅含快照建立时已提交的数据。",
        terminal_text(&report.path.to_string_lossy()),
        report.threads.saturating_sub(1),
        report.messages,
        report.bytes,
        report.elapsed,
    )
}

#[cfg(test)]
#[path = "cli_session_test.rs"]
mod tests;
