# Unverified Items

A review can return a `PASS` with an **Unverified** section, or a `FAIL` that names what
evidence is missing. Unverified items are requirements or claims the reviewer could not confirm
from the plan, the worktree files, the dependency results, and the implementer's reported test
evidence — for example external behavior, a dependency's runtime state, or something only a
command could show. Reviewers are read-only (Read, Glob, Grep) and cannot run shell, git, or
tests.

A reviewer that cannot verify an **acceptance requirement** must return `FAIL`, not `PASS`: the
task review gate is only passed when every acceptance check is verified. Unverified items that
accompany a `PASS` are therefore non-blocking notes on things outside the task's acceptance
criteria.

Resolve every unverified item yourself anyway before treating the deliverable as done. The
Coordinator holds the planner's structured result and cross-task context the reviewer lacks (it
cannot read the plan file), but cannot run commands: dispatch a tool-equipped subagent (planner,
implementer/fix, or an ordinary tool-equipped subagent) to check the worktree or run the named
check and report back.

- If the item is not a real gap (the evidence exists elsewhere or the requirement does not
  apply), record a short `Ruling:` via `BoardReport` on the affected task, post it to that task
  thread, and carry it in the next task/dispatch text and final report (in no-Board mode record
  it in the running context and pass it to the final review).
- If you find a real gap, treat it as a failed spec review and enter the fix loop
  ([fix-loop.md](fix-loop.md)). Check the reviewed epoch is still current and `revise` the
  completed implementation task with the concrete gap, posting the finding to that task's thread.
  A review task that already settled `completed` with `PASS` is never unblocked or rewritten:
  `revise` invalidates completed checks and they wait behind their `needs` until the revised
  implementation completes, then the same review task re-queues and rechecks in its own session.
  If the review is `blocked`, revise the implementation and then `unblock` that same blocked
  review task. Never create a replacement fix or re-review task; gate downstream work (or the
  final review) on the same review task completing `PASS `.
