---
name: finish-feature
description: Complete a feature request through planning, implementation, independent review, bounded repair and whole-branch verification.
---

# Finish Feature

Complete the user's entire feature request in the authorized worktree. The main session owns
the acceptance criteria, dispatches work and reports the result. Use a fresh subagent for an
individual assignment. For dependent stages inside a deliverable, use the Workflow tool in a session
authorized to launch Workflow. Give each stage one owner: if a Workflow owns it, the main
session waits for that run and does not dispatch a duplicate. Serialize writes, git operations
and the reviews that consume them on a shared worktree.

## Plan and permissions

1. Pass the full request, spec path, worktree or branch preference, acceptance criteria and Git
   authorization to a planner. Give it [planner-prompt.md](planner-prompt.md). Use a role authorized to read the repository and write the requested plan. Resolve role
   files relative to this skill's actual location and provide readable paths to workers.
2. The planner checks the branch, base SHA, existing changes, task interfaces, acceptance
   coverage and conflicts before returning a plan. The default plan path is
   `./.peri/plans/YYYY-MM-DD-<feature-name>.md` in the selected worktree. Respect a user-specified
   path. Preserve unrelated changes. Inspect overlap before assigning a writable path.
3. Read the returned task list, preflight findings, rulings and closing checks. Each task must
   have an independently checkable deliverable, direct dependencies, write scope and expected
   evidence. Record each interpretation as `Ruling: <decision> — <reason> — <cost if wrong>`.
   Carry it into affected assignments and the final review.
4. Verify the selected roles have their required tools in this session. Keep going through ordinary decisions. Ask for a user decision when every path would guess
   at the requested outcome, or when an irreversible, security-sensitive or externally visible
   action needs authorization. Reuse authorization already given. Share with each worker the
   precise boundary for committing, pushing, publishing, merging or deleting a branch.

## Implement and verify

- Give the implementer [implementer-prompt.md](implementer-prompt.md), the worktree, plan path,
  Task ID, base revision, applicable spec and rulings, scope, commands and deliverable. Wait for
  the result and reconcile its revision, changed paths, tests and actual outcome. If commits
  were not authorized, use the inspected working diff and file identities as the revision
  under review. Serialize mutations until that review finishes.
- For each completed implementation dispatch an independent reviewer using the instructions
  below. Supply the complete implementation result and direct dependency evidence. A worker's
  private conversation is not an input available to the next worker. Track the task, worker
  or run identity, artifact revision, status, findings and receipts in the session. After an
  interruption reconcile the recorded identities and worktree before launching new work.
- A nonterminal, missing or conflicting execution result leaves that deliverable open.
  [Handling incomplete assignments](references/handling-reports.md) covers blockers, failures
  and cancellation. Apply [unverified items](references/cannot-verify.md) before accepting a
  report with missing evidence.
- A rejected review enters the [fix loop](references/fix-loop.md). Allow at most five scoped
  fix/re-review rounds per plan task. Accept a task only on a concrete `PASS ` for its current
  revision. Record any parked exception separately from the review verdict.

## Independent task review

The reviewer receives a read-only assignment with Read, Glob and Grep. Enforce that tool
boundary using the actual role definition and supported tool policy. Give the reviewer the
plan, spec, Task ID, global constraints, review focus, exact worktree, revisions, changed
files, test commands and outputs, rulings and known risks. Have it inspect the actual files
for specification compliance, unintended changes, interfaces, quality and test coverage.
Require evidence for each acceptance item. If a check requires a command, a tool-equipped
worker runs it and returns the output for the reviewer.

Return `PASS <specific evidence>` or `FAIL <open findings>`. Every finding names severity,
file and line, the observed problem and the unmet requirement. Distinguish missing evidence
from a reproduced failure. Self-review, a worker's completion notification or a PASS from an
older revision cannot release the next dependent stage.

## Close the feature

Follow [final-review.md](references/final-review.md) for the plan's closing checks, an
independent whole-branch review and at most one final fix wave. Provide the branch and exact
revisions (or the inspected uncommitted changes), task-by-task results, verification commands
and outcomes, all rulings and deferred minors, parked failures and unverified items. A
dependent blocked by an unresolved requirement remains blocked. Perform only the delivery
actions the user authorized.
