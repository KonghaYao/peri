//! External MCP task observation.
//!
//! One module per responsibility: task creation hand-off
//! (`task_subscription`), input requests (`task_input`), notification streams
//! (`task_notifications`), and the polling cadence (`task_poll`).

#[path = "subscription_task_binding.rs"]
mod binding;

#[cfg(test)]
#[path = "subscription_tasks_test.rs"]
mod tests;

#[cfg(test)]
#[path = "monitor_subscription_test.rs"]
mod monitor_subscription_tests;

#[path = "subscription_tasks/task_input.rs"]
mod task_input;
#[path = "subscription_tasks/task_notifications.rs"]
mod task_notifications;
#[path = "subscription_tasks/task_poll.rs"]
mod task_poll;
#[path = "subscription_tasks/task_subscription.rs"]
mod task_subscription;

pub(crate) use task_input::TaskInteraction;
pub(crate) use task_subscription::ManagedTaskSubscription;
