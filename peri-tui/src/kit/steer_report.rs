//! 致命执行失败后的输入结算报告。

use fluent_bundle::FluentValue;
use peri_acp_types::session::UserInput;

/// 致命执行失败的结算报告：用户可见的失败反馈按两类语义分别统计。
#[derive(Clone, Debug, Default)]
pub(crate) struct FatalSubmissionReport {
    /// 确定未发出的输入，已放回原稿恢复队列。
    pub(crate) not_sent: Vec<UserInput>,
    /// 结果未知的输入，完整请求仍保留在 `unsettled`。
    pub(crate) uncertain: Vec<UserInput>,
}

impl FatalSubmissionReport {
    /// 测试断言用：报告是否未结算任何输入。
    #[cfg(test)]
    #[must_use]
    pub(crate) fn is_empty(&self) -> bool {
        self.not_sent.is_empty() && self.uncertain.is_empty()
    }

    /// 失败反馈文案：失败不能通过清空输入来“结束”，必须说明输入去向。
    pub(crate) fn notice(&self) -> Option<String> {
        let count_value = |count: usize| FluentValue::from(count as u64);
        match (self.not_sent.len(), self.uncertain.len()) {
            (0, 0) => None,
            (count, 0) => Some(crate::i18n::tr_args(
                "steer-fatal-not-sent",
                &[("count".into(), count_value(count))],
            )),
            (0, count) => Some(crate::i18n::tr_args(
                "steer-fatal-uncertain",
                &[("count".into(), count_value(count))],
            )),
            (not_sent, uncertain) => Some(crate::i18n::tr_args(
                "steer-fatal-mixed",
                &[
                    ("not_sent".into(), count_value(not_sent)),
                    ("uncertain".into(), count_value(uncertain)),
                ],
            )),
        }
    }
}
