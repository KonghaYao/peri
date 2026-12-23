# Handling a Board Task That Is Not Completed

Board implementation/support tasks (planner, implementations, closing-check tasks) settle as
`completed`, `blocked`, or `failed`. Reviews are handled by the fix loop when they settle `blocked`
with a non-`PASS` result; this file covers implementation and support tasks and review tasks that
`failed` or were blocked by lease expiry. In no-Board mode, apply the same logic to ordinary
subagent results.

First read the whole picture from the Board: `BoardStatus` with `view=tasks` and
`planId=<requestId>` gives the task's state, `reason`, `result`, and `epoch`; `view=result` with
`taskId` and `epoch` pages a long result; `view=thread` with `taskId` shows replies and
`BoardReport` evidence. The Coordinator cannot run git; when the result is unclear or the task
may have left partial work, dispatch a tool-equipped subagent (or a small `kind=implementation`
task for the side-effect audit) to inspect `git log`, `git status --short`, and the worktree and
report back.

**Completed with concerns.** The work is done and the review task is already released. The
implementer's full result is dependency evidence for the review task (Board `needs`), so the
concern is visible to the gate. If the concern reports something the review cannot see (for
example a question about scope), record a ruling via `BoardReport` on the task, post it to that
task thread, and carry it in the next dispatch; route it into the fix loop when the review
confirms a defect. Do not ignore a correctness concern just because the status says completed.

Each Board task owns one persistent worker session. `unblock`, `reopen`, and `revise` resume that
same task's session, history, and Agent ID; a new task starts a new session with empty history. Keep
the task ID for the same work: create a replacement task only after a task was canceled (terminal)
or when the objective genuinely changes.

**Blocked (planner, implementation, or support task).** The worker could not finish or asked for
input. Assess the blocker and change something before retrying — never just unblock and hope:

1. **Missing context:** post the missing context to the **same task thread** (`BoardReport`/reply).
   The host injects the newest five replies, each up to 1200 characters, into the resumed worker's
   prompt as untrusted context, and the worker can read the full thread. Keep the operative
   instruction in those newest replies and point the worker to the full thread; for substantial
   context, also make it a completed dependency result when available. Then call `BoardControl`
   `unblock` (`task_update` `{id, action: "unblock"}`) on the **same** task. Do not publish a
   replacement task to carry context.
2. **Ambiguous, contradictory, or wrong plan text:** rule on the correction with the spec as the
   binding authority; record the ruling via `BoardReport` on the same task (`Ruling: … — … — …`),
   post it to that task thread, and carry it into the affected workers' context/dispatch. Then
   `unblock` the same task with a concise `BoardMessage`/reply pointing to the ruling. Every
   affected worker must receive the ruling in its own task/thread context; never inject private
   session history.
3. **Task too large or unclear:** rule on how to narrow the remaining work and post the concrete
   instruction to the same task thread; if the objective genuinely changes, rule and create a new
   task only for the genuinely new scope, keeping the shared `resource` label and dependencies
   consistent rather than resending the same text unchanged.
4. **Environment or permission problem:** fix what you can within the approved scope; if it needs
   a decision or permission only the user can give (one of the stop conditions), stop and ask.
   Otherwise record the ruling, post the concrete instruction to the same task thread, and
   `unblock` the same task.

If `unblock`/`reopen`/`revise` or the task's persistent-session recovery fails (for example a
corrupt or missing task binding), report that recovery failure; do not silently create a
replacement task to bypass it.

**Failed (implementation/support task, or a review task that failed).** The run failed rather than
asking. Reconcile side effects before retrying:

- Dispatch a tool-equipped subagent (or a small reconciliation task for the side-effect audit) to
  inspect the worktree (`git log`, `git status --short`) and the task thread. A failed run may have
  left uncommitted or partial edits.
- If the state is understood and clean enough for a new attempt, post the findings and a concise
  instruction to the same task thread describing what you found, then call `BoardControl`
  `reopen` (`task_update` `{id, action: "reopen"}`) on the failed task (only `failed` tasks
  reopen; the task becomes ready for another attempt in the same persistent session). Do not
  publish a replacement task with updated context.
- If partial changes must be cleaned up or completed first, post the concrete reconciliation
  instruction to the same task thread before reopening; the resumed worker keeps the context of
  what it left behind. If the side effects are unknown or irreversible, stop (stop condition) and
  report.
- A failed **review** task is reopened the same way only after you understand the failure; its own
  reviewer session resumes. A review that settled `blocked` with `FAIL ` is not a failed run — use
  [fix-loop.md](fix-loop.md): revise the implementation task and unblock that same blocked review
  task.

**Blocked by lease expiry.** The host blocks a task whose claim expired on an uncommitted
attempt with a reason such as `Lease expired. Check partial changes and stopped execution
before unblocking.` Treat it like an uncertain failed run: have a tool-equipped subagent inspect
the worktree for partial changes, reconcile or rule, post the concrete instruction to the same task
thread, then `unblock` deliberately. Never unblock an expired lease blindly.

**Canceled.** A task canceled with `cancelPlan` or `cancel` is terminal and will not run again.
A replacement task is allowed here (or for a genuinely new objective): if the work is still needed
for the request, publish one, carry the needed public context in its task text (within 10,000
UTF-16 units), and update dependents' complete `needs` lists; a new task starts a new worker session
with empty history. Otherwise record why it was canceled in the final report.

Whatever the cause, write down what changed between attempts — a retry with no new information
is a wasted attempt. In Board mode record the change with `BoardReport` and in the task thread so
it survives compaction; in no-Board mode carry it in the next dispatch.
