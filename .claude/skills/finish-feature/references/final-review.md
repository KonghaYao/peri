# Final Review and Finish

Every deliverable's review has completed with a `PASS ` result, or its residual findings are
parked with rulings at the fix-round cap ([fix-loop.md](fix-loop.md)). The integration gate is
met; now review the branch as a whole and finish. The Coordinator cannot run git, read files, or
write files: every check below that needs tools is done by a dispatched subagent and reported
back.

## 1. Finish the Plan's Own Closing Sections

The plan may have closing sections after the last Task section (for example verification or
cleanup steps). The Coordinator cannot read the plan, so publish/dispatch a small tool-equipped
subagent:

- **Board:** a `kind=implementation` task with the shared `resource` label and `needs` the last
  completed task in the chain, or a fresh ordinary subagent in no-Board mode. Tell it to read the
  plan file's closing sections (everything after the last Task section), run every check they
  name comparing each `Expected:` line, and report every command and outcome. It must not treat
  notes about writing or handing off the plan (self-review, entering execution) as steps.
- If a check fails, treat it as a fix-loop finding: post the failure evidence and relevant rulings
  to the implementation task that owns the affected change (normally the last completed
  implementation task; never a new replacement fix task), `revise` that task at its reviewed
  epoch, and wait for the revised implementation and its invalidated review chain to complete;
  then re-run the closing check and record the new outcome (reuse the existing closing-check task
  through the normal Board controls when its state allows). In no-Board mode dispatch the fix
  subagent and check subagent as usual. The worker fixing the failure follows
  `implementer-prompt.md`.
- Record each check and its outcome for the final reviewer.

## 2. Collect Rulings and Deferred Minors

Collect every decision taken on the user's behalf and every deferred minor before assembling the
final review. There is no shared scratch file to read; recover the record from the Board and your
dispatch context:

- rulings recorded via `BoardReport` on the plan's tasks (preflight, breaker adjudications, plan
  readings, context rulings) — every line starting `Ruling:`;
- `BoardReport` evidence on the plan's tasks: deferred minors (`minor (deferred)`), fix-round
  summaries, parked findings;
- the `PASS` review results' deferred Minor findings and out-of-scope observations;
- in no-Board mode, the rulings, deferred minors, and findings carried in dispatch context and
  returned results.

Read them through `BoardStatus` (`view=tasks` for the task list, `view=thread` for a task's
replies and reports, `view=result` paged for long results). The two lists — rulings and deferred
minors — are exhaustive. A decision that lives only in your head dies on compaction.

## 3. The Whole-Branch Review

The whole-branch final reviewer is read-only (Read, Glob, Grep) and cannot run git; there is no
diff package. It reads the plan, spec, and actual worktree files and checks them against the
results and context supplied in its task/dispatch text and dependency evidence.

1. **Establish the commit facts.** `MERGE_BASE` is the base commit the planner recorded for the
   run (the commit execution started from). The current head is the head commit named in the
   latest completed implementation result, or dispatch a tool-equipped subagent to report
   `git rev-parse HEAD` (and the branch base if needed) when the latest result is not
   authoritative.
2. **Compose the final-review context.** Fill the final-review task text (or dispatch message)
   with:
   - the absolute path to `<skill-dir>/final-reviewer-prompt.md` (read first; a worker that
     cannot read it submits `blocked` and the Coordinator uses the skill-dir fallback — the
     Coordinator cannot inline file content),
   - plan path, spec/design doc path (from the plan where known, or `none`), worktree path,
     `MERGE_BASE`, and `HEAD`,
   - the deliverable/task outcomes (Task IDs/names, accepted review outcomes, parked
     findings),
   - the complete deferred-minors list, the complete rulings list, and the closing-check
     results collected above,
   - the read-only boundary and the `PASS `/`FAIL ` result contract.
   Keep the task text within 10,000 UTF-16 units; never drop a ruling or deferred minor. Where
   the lists are too long for one text, rely on completed dependency results (`needs`) to carry
   them.
3. **Publish/dispatch the final review.** In Board mode publish its own `BoardPlan` (stable
   `requestId`, for example `<plan-slug>-final-review`) with one `kind=review` task, the plan's
   shared `resource` label, and `needs` set to the last completed task that transitively waits
   on all earlier work — normally the last deliverable's accepted review task (same task across
   fix rounds); if that review was parked at the cap, the last completed implementation task.
   As space allows within Board's 20-entry `needs` limit, also include earlier completed
   deliverable review task IDs (and the planner/closing-check task if useful) so their full
   results ride dependency evidence into the final reviewer. Do not include blocked reviews as
   prerequisites.
   In no-Board mode dispatch a fresh independent read-only final-review subagent with the same
   context.
   The task text restates the `PASS `/`FAIL ` contract and the plan path: a `PASS ` completed
   result approves; a `FAIL ` is submitted as status `blocked`.
4. **Wait for the result.** Read the task state and result through `BoardStatus` (page long
   results with `view=result`, `taskId`, `epoch`) or the subagent's returned result.

- **`PASS ` (completed):** go to Finish.
- **`FAIL ` (blocked):** run the single whole-branch fix wave below.

### The Single Fix Wave

If the whole-branch review returns findings, there is **one** fix wave, not one fixer per
finding; reuse the existing tasks and persistent sessions rather than creating replacement tasks:

1. **Record `FIX_BASE`**: the head the final review saw (the `HEAD` supplied to it; the review
   is read-only). Tell the revised implementation task to verify `git rev-parse HEAD` equals
   `FIX_BASE` and submit `blocked` on mismatch.
2. **Revise the implementation task that produced `FIX_BASE`** — normally the last completed
   implementation task, or the specific implementation task owning the affected files when the
   findings name earlier work; never revise a completed review task. Re-read that task to confirm
   the reviewed epoch is current and call `BoardControl` `revise` (`task_update` `{id, action:
   "revise", epoch, reason}`) on that same task. Post the complete findings for that task,
   `FIX_BASE`, relevant rulings, plan path, worktree path, and the absolute path to
   `<skill-dir>/implementer-prompt.md` (read first) to its task thread; the host injects the
   newest five replies (each up to 1200 characters), so keep the operative instruction there and
   point the worker to the full thread. The resumed worker fixes every finding (or submits
   `blocked`), re-runs the covering tests, commits, and submits a result with base/head commits,
   changed files, test commands/output, and per-finding dispositions. If findings span multiple
   implementation tasks, revise each owning task with its subset, keeping write tasks serial
   through the shared `resource` label and dependencies. If `revise` is unavailable or session
   recovery fails, report it; do not create a replacement fix task. Handle a `blocked`/`failed`
   task with [handling-reports.md](handling-reports.md).
3. **Recheck in the same final-review task.** Immediately after revising the implementation,
   re-read the blocked final-review task, post `FIX_BASE`, relevant rulings, complete findings,
   and the scoped recheck instruction to that task's thread (the new head is in the public
   revised implementation/review results), then call `BoardControl` `unblock` (`task_update`
   `{id, action: "unblock"}`) on that same task. This single whole-branch fix wave has no second
   wave, so use round `1`: include `Round: fix round 1 (1–5)` in the thread instruction and the
   `re-review-prompt.md` inputs. It waits behind its `needs`: any affected completed review tasks
   re-queue and recheck after the revised implementation first; then it resumes its own reviewer
   session and follows `re-review-prompt.md` for the fix scope: verdict each finding
   ADDRESSED/NOT ADDRESSED and check the fix scope for new Critical/Important breakage. A `PASS `
   completed result approves; a `FAIL ` is submitted blocked. Never unblock a completed review and
   never create a new scoped re-review task.
4. There is no second fix wave. After the final review's recheck:
   - **`PASS `:** go to Finish.
   - **Residual findings:** adjudicate them with the breaker rules in
     [fix-loop.md](fix-loop.md) — rule and record via `BoardReport` and carry into the final
     report; park real non-load-bearing findings with a ruling; rule on load-bearing ones and
     say what you decided. Only the four stop conditions from `SKILL.md` stop you here. Any
     residual load-bearing findings surface to the user in the final report; the final-review task
     may remain `blocked` with the residual findings recorded — never fake a `PASS`.
   In no-Board mode, dispatch one fix subagent (or serial fix subagents if findings overflow)
   with `implementer-prompt.md` and the same findings/FIX_BASE/rulings, then a fresh independent
   read-only scoped re-review subagent with `re-review-prompt.md` and the same outcome rule.

## 4. Finish

1. **Collect the record** (again, after the final fix wave — do not use a stale list):
   - every ruling, in the order you made them, each with what it costs if wrong, under
     **"Rulings I made"**;
   - every deferred minor under **"Deferred minors"**.
   Both lists are exhaustive: recover them from `BoardStatus` (tasks/thread/results) and your
   dispatch context so nothing is lost to compaction. This is the only place the decisions taken
   on the user's behalf reach them; they read it and rework whatever you got wrong.
2. **Deliver the final report:** what was delivered; the task/review outcomes (including
   parked findings, if any); the branch name; commit range; how to verify (tests/checks that ran
   and their evidence); deferred minors; rulings; unverified items and remaining risks. Lead with
   the outcome, then the reasons. Do not invent results or hide a failed check.
3. **Do not merge, push, publish, or delete the branch.** Those are stop conditions unless the
   user explicitly authorized them. Leave the branch for the user to review and merge.
4. **No cleanup is needed.** There is no plan scratch directory to delete; the plan
   file in `./.peri/plans/` stays where it is, and git history, Board records, and dispatch
   results are the record.
