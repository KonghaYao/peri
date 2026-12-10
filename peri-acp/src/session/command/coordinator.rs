//! `/coordinator`：用户控制的会话级模式开关（设计 §6）。
//!
//! 命令始终注册；`kanban-v1` 未开启时 handler 返回 `kanban_disabled`，命令投影
//! 再由宿主过滤。模式只影响后续 turn，反馈走 UI，不写入会话历史。

use std::sync::Arc;

use async_trait::async_trait;
use peri_acp_types::command::ArgsSchema;
use peri_acp_types::command::{ArgKind, ArgSpec};
use peri_acp_types::coordinator::CoordinatorMode;
use peri_acp_types::event::ExecutorEvent;
use tracing::warn;

use super::{
    CommandContext, CommandFeedback, CommandHandler, CommandOutcome, CommandResult,
    FeedbackChannel, FeedbackLevel, PromptStopReason,
};

/// `core:coordinator` handler。
#[derive(Default)]
pub struct CoordinatorCommand;

impl CoordinatorCommand {
    pub const DESCRIPTION: &'static str =
        "Toggle coordinator mode (Kanban / Agent / AskUserQuestion / Skills)";
    pub const ALIASES: &'static [&'static str] = &[];

    #[must_use]
    pub fn args_schema() -> ArgsSchema {
        ArgsSchema {
            positionals: vec![ArgSpec {
                name: "state".to_string(),
                required: false,
                kind: ArgKind::Choice(vec!["on".to_string(), "off".to_string()]),
                description: Some("omit to toggle; `on` or `off` to set explicitly".to_string()),
            }],
            ..Default::default()
        }
    }
}

fn done(ctx: CommandContext, level: FeedbackLevel, message: String) -> CommandOutcome {
    CommandOutcome::Done(CommandResult {
        messages: ctx.history,
        stop_reason: PromptStopReason::EndTurn,
        feedback: Some(CommandFeedback {
            level,
            message,
            channel: FeedbackChannel::UiOnly,
        }),
    })
}

fn disabled(ctx: CommandContext) -> CommandOutcome {
    done(
        ctx,
        FeedbackLevel::Error,
        "coordinator 不可用：kanban_disabled（kanban-v1 beta flag 未开启）".to_string(),
    )
}

#[async_trait]
impl CommandHandler for CoordinatorCommand {
    async fn execute(&self, ctx: CommandContext) -> CommandOutcome {
        let Some(mode) = ctx.dep::<Arc<CoordinatorMode>>() else {
            // RPC 路径与无会话上下文：没有会话状态就不允许伪造开关。
            return disabled(ctx);
        };
        if !mode.beta_enabled() {
            return disabled(ctx);
        }

        let requested = ctx.args.trim().to_string();
        let active = match requested.as_str() {
            "" => mode.toggle(),
            "on" => {
                mode.set_active(true);
                true
            }
            "off" => {
                mode.set_active(false);
                false
            }
            other => {
                return done(
                    ctx,
                    FeedbackLevel::Error,
                    format!("用法: /coordinator [on|off]，收到: {other}"),
                );
            }
        };

        let state = if active { "开启" } else { "关闭" };
        // 模式是会话内内存态，TUI 需要它来切换 footer 看板摘要；本命令与 rewind
        // 同模式，直接发射状态事件，反馈仍只经 CommandFeedback。
        if let Err(error) = ctx
            .event_sink
            .push_event(
                &ctx.session_id,
                &ExecutorEvent::CoordinatorMode { active },
                0,
            )
            .await
        {
            warn!(
                session_id = %ctx.session_id,
                error = %error,
                "coordinator mode event send failed"
            );
        }
        done(
            ctx,
            FeedbackLevel::Info,
            format!("Coordinator 模式已{state}；下个 turn 生效。"),
        )
    }
}

#[cfg(test)]
#[path = "coordinator_test.rs"]
mod tests;
