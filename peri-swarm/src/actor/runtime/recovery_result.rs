//! Recovery 结果分类：只保留稳定原因标签，不把存储细节带进公开 Turn 错误。

use peri_acp_types::recovery::RecoveryView;
use serde_json::Value;

use super::ChildError;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum RecoveryVerdict {
    /// 根 thread 将由宿主续跑；Turn 保持 waiting。
    Recovered,
    /// 报告里没有可恢复的根工作。
    NoRootWork,
    /// 恢复阻断/失败/根被跳过；`reason` 是稳定的分类标签。
    Failed { reason: String, blocked: bool },
}

impl RecoveryVerdict {
    pub(super) fn reason(&self) -> &str {
        match self {
            Self::Recovered => "recovered",
            Self::NoRootWork => "no_recoverable_root",
            Self::Failed { reason, .. } => reason,
        }
    }

    pub(super) fn blocked(&self) -> bool {
        matches!(self, Self::Failed { blocked: true, .. })
    }
}

pub(super) fn classify_recovery(recovery: Option<&RecoveryView>, root: &str) -> RecoveryVerdict {
    let Some(view) = recovery else {
        return RecoveryVerdict::NoRootWork;
    };
    if view.execution_blocked {
        let reason = view
            .error
            .as_ref()
            .map(|failure| format!("execution_blocked:{}", failure.kind.as_str()))
            .unwrap_or_else(|| "execution_blocked".to_owned());
        return RecoveryVerdict::Failed {
            reason,
            blocked: true,
        };
    }
    if let Some(failure) = view.error.as_ref() {
        return RecoveryVerdict::Failed {
            reason: format!("recovery_error:{}", failure.kind.as_str()),
            blocked: false,
        };
    }
    if let Some(failure) = view
        .failures
        .iter()
        .find(|failure| failure.thread_id == root)
    {
        return RecoveryVerdict::Failed {
            reason: format!("root_failed:{}", failure.kind.as_str()),
            blocked: false,
        };
    }
    if let Some(skip) = view.skipped.iter().find(|skip| skip.thread_id == root) {
        return RecoveryVerdict::Failed {
            reason: format!("root_skipped:{}", skip.reason.as_str()),
            blocked: false,
        };
    }
    if view.recovered.iter().any(|thread| thread == root) {
        return RecoveryVerdict::Recovered;
    }
    RecoveryVerdict::NoRootWork
}

/// 解析 `session/resume` 的恢复元数据；阻断分类留给调用方按稳定原因结算。
pub(super) fn check_recovery_result(response: &Value) -> Result<Option<RecoveryView>, ChildError> {
    let Some(meta) = response.pointer("/_meta/peri.recovery") else {
        return Ok(None);
    };
    serde_json::from_value(meta.clone())
        .map(Some)
        .map_err(|error| ChildError::Local(format!("invalid ACP recovery result: {error}")))
}

#[cfg(test)]
mod tests {
    use peri_acp_types::recovery::{
        RecoveryErrorKind, RecoveryFailureView, RecoverySkipReason, RecoverySkipView, RecoveryView,
        RecoveryViewStatus,
    };

    use super::{classify_recovery, RecoveryVerdict};

    fn view() -> RecoveryView {
        RecoveryView {
            status: RecoveryViewStatus::Ok,
            root_thread_id: Some("root".to_owned()),
            entered_thread_id: "root".to_owned(),
            recovered: Vec::new(),
            reused: Vec::new(),
            skipped: Vec::new(),
            failures: Vec::new(),
            error: None,
            execution_blocked: false,
        }
    }

    fn failure(thread: &str, kind: RecoveryErrorKind, blocked: bool) -> RecoveryFailureView {
        RecoveryFailureView {
            thread_id: thread.to_owned(),
            kind,
            detail: "storage detail must never reach the public error".to_owned(),
            execution_blocked: blocked,
        }
    }

    #[test]
    fn recovery_recovered_root_waits_for_continuation_and_failed_blocked_skipped_root_fails_turn() {
        let mut recovered = view();
        recovered.recovered = vec!["root".to_owned()];
        assert_eq!(
            classify_recovery(Some(&recovered), "root"),
            RecoveryVerdict::Recovered
        );

        let mut other_only = view();
        other_only.recovered = vec!["child".to_owned()];
        assert_eq!(
            classify_recovery(Some(&other_only), "root"),
            RecoveryVerdict::NoRootWork
        );
        assert_eq!(classify_recovery(None, "root"), RecoveryVerdict::NoRootWork);

        let mut blocked = view();
        blocked.status = RecoveryViewStatus::Failed;
        blocked.execution_blocked = true;
        blocked.error = Some(failure("root", RecoveryErrorKind::Corrupt, true));
        let verdict = classify_recovery(Some(&blocked), "root");
        assert_eq!(
            verdict,
            RecoveryVerdict::Failed {
                reason: "execution_blocked:corrupt".to_owned(),
                blocked: true,
            }
        );
        assert!(verdict.blocked());

        let mut root_failed = view();
        root_failed.failures = vec![failure("root", RecoveryErrorKind::ReadOnly, false)];
        assert_eq!(
            classify_recovery(Some(&root_failed), "root"),
            RecoveryVerdict::Failed {
                reason: "root_failed:read_only".to_owned(),
                blocked: false,
            }
        );

        let mut skipped = view();
        skipped.skipped = vec![RecoverySkipView {
            thread_id: "root".to_owned(),
            reason: RecoverySkipReason::AssemblyFailed,
        }];
        assert_eq!(
            classify_recovery(Some(&skipped), "root"),
            RecoveryVerdict::Failed {
                reason: "root_skipped:assembly_failed".to_owned(),
                blocked: false,
            }
        );

        let mut error_only = view();
        error_only.error = Some(failure("root", RecoveryErrorKind::Unavailable, false));
        assert_eq!(
            classify_recovery(Some(&error_only), "root"),
            RecoveryVerdict::Failed {
                reason: "recovery_error:unavailable".to_owned(),
                blocked: false,
            }
        );

        // root recovered with an unrelated child failure still waits.
        let mut child_failure = recovered.clone();
        child_failure.failures = vec![failure("child", RecoveryErrorKind::Corrupt, false)];
        assert_eq!(
            classify_recovery(Some(&child_failure), "root"),
            RecoveryVerdict::Recovered
        );
    }
}
