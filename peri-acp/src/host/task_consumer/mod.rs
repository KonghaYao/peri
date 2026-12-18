//! 任务消费者共享原语：统一 Workflow / Board 消费者的重试、调度与取消语义。

pub(crate) mod jobs;
pub(crate) mod retry;
pub(crate) mod runner;
