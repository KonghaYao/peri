//! Model-visible instructions shared by ordinary continuation and timed recovery.

/// Render a recorded objective and the event that woke this session. The preceding
/// conversation (or its compact summary) already carries task history and evidence.
pub fn render_goal_reminder(objective: &str, wake_context: &str) -> String {
    // Even XML-escaped text must fit the canonical wire budget with recovery details.
    const MAX_OBJECTIVE_CHARS: usize = 8_000;
    let (objective, suffix) = match objective.char_indices().nth(MAX_OBJECTIVE_CHARS) {
        Some((end, _)) => (
            &objective[..end],
            "… [truncated; use goal action get for the full objective]",
        ),
        None => (objective, ""),
    };
    format!(
        "<goal-message>\n\
         Automatic reminder from Peri to continue the user's existing task.\n\
         Recorded objective: {objective}{suffix}\n\
         {wake_context}\n\
         Follow the user's latest instructions, including any pause or change of scope. \
         Use the conversation or compact summary and recent results to choose the action for this turn:\n\
         - Work can advance: do the first unfinished step now. If one route is blocked, advance any other authorized work. \
         If progress is uncertain, inspect the relevant artifact or receipt.\n\
         - Outcome verified: call `goal` with {{\"action\":\"complete\"}} now, even if you already reported success. \
         Count a plan or status note only when it is the requested deliverable.\n\
         - All remaining work blocked: call `goal` with action `block` now. Give the concrete reason and a resume_hint \
         naming the check and next step, even if you already reported the blocker.\n\
         For either state change, find `goal` with ToolSearch if needed and call it through ToolInvoke. \
         A text reply alone leaves the goal active.\n\
         </goal-message>"
    )
}
