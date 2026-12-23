# The Fix Loop

This file is the detailed reference for the fix loop summarized in `SKILL.md`. The Coordinator
executes the loop from `SKILL.md` and does not read this file; workers and maintainers may use it
for the full rationale and examples.

A Board review task that settles `blocked` with a result that does not start with `PASS `
(normally `FAIL <defects>`; a `completed` review result without the `PASS ` prefix also settles
as `blocked`) is a rejected review. In no-Board mode, any review result that does not begin with
`PASS ` is a rejected review.

## Before the Loop Starts

Two kinds of findings leave the loop immediately:

- **Minor findings:** attach a `BoardReport` to the review task (`Task <N>: minor (deferred):
  <one-liner>`) and list them for the final whole-branch review (in no-Board mode keep them in
  your running record and pass them into the final-review dispatch). A roll-up nobody reads is a
  silent discard. Minor findings never enter the loop.
- **Plan-mandated findings** (or any finding that conflicts with the plan's text): rule on it.
  Weigh the finding against the plan text, decide with the spec as the binding authority, and
  record the ruling with `BoardReport` on the affected task (and post it to that task thread /
  carry it in the next work instruction) before acting. Do not dismiss the finding because the
  plan mandates it, and do not publish a fix that contradicts the plan without a recorded ruling.

Everything else enters the loop: spec compliance `❌`, any Critical or Important finding, any
unverified item you confirmed is a real gap.

## Board Mechanics of One Round

A fix round **revises the existing implementation task and unblocks its blocked review task**.
Do not create a replacement implementation/fix task or a new scoped re-review task; do not
overwrite task text or unblock a completed review. **Five rounds maximum per task.**

Board binds one persistent worker session to each task: `revise` resumes the implementation
task's own session and history, and `unblock` resumes the review task's own reviewer session behind
its `needs`. Public findings, rulings, and results travel through the task thread and Board
results; never inject one session's private history into another.

For round `R` (1–5):

1. **Read the review result in full.** Use `BoardStatus` (`view=tasks` for state and epoch;
   `view=result` with `taskId` and `epoch` and cursor paging for a long result). Extract every
   open Critical/Important finding and spec gap, with its `file:line` evidence, verbatim. Include
   any previous round's still-open findings that the latest review left open. Do not summarize
   away a defect.
2. **Record `FIX_BASE`.** It is the head commit the rejected review saw: the head named in the
   reviewed implementation result (the review is read-only, so HEAD did not move). Tell the
   implementation task its base and require the resumed worker to verify `git rev-parse HEAD`
   equals `FIX_BASE` before changing anything; on a mismatch it must submit `blocked`, not fix
   blindly.
3. **Revise the same implementation task.** Re-read `impl-N` via `BoardStatus` to confirm its id,
   current epoch, and that the reviewed epoch is still current. Call `BoardControl` `revise`
   (`task_update` `{id, action: "revise", epoch: <reviewed epoch>, reason: "..."}`) on that same
   task with a concrete reason. If `revise` is unavailable, rejected (for example a stale epoch),
   or the task's persistent session cannot resume, report it; never create a replacement task to
   bypass it.
   - **Findings and instruction:** post them to the **same implementation task thread** with
     `BoardReport`/reply. The host injects the newest five replies (each up to 1200 characters) as
     untrusted context into the resumed worker's prompt; keep the operative instruction and a
     concise summary in those newest replies, point the worker to the full thread for the complete
     findings, and post multiple replies if needed. Never drop a finding. Include:
     "Fix round R for Task N (`<name>`), plan `<plan path>`." the absolute path to
     `<skill-dir>/implementer-prompt.md` (read first), plan path + Task ID/name, worktree path,
     `FIX_BASE`, relevant rulings, and the open findings verbatim as mandatory requirements. Say:
     fix every finding or submit `blocked` with specifics; verify HEAD equals `FIX_BASE`; re-run
     tests covering amended code; commit; submit a `BoardSubmit` result with base/head commits,
     changed files, covering test commands/output, what changed, and each finding's disposition.
     The resumed worker keeps its own session history; do not inject the reviewer's private
     history.
   - There is no split-round mechanism: the same `impl-N` task stays the single implementation
     task for Task N, so findings that exceed one reply stay in the task thread (and completed
     dependency results) and never become new serial fix tasks.
4. **Unblock the same blocked review task (`review-N`).** Immediately after revising `impl-N`, post
   the round inputs to the same review task thread, then call `BoardControl` `unblock`
   (`task_update` `{id, action: "unblock"}`) on that same task (never unblock a completed review and
   never create a new re-review task). Include the absolute path to
   `<skill-dir>/re-review-prompt.md` (read first), "Scoped re-review round R for Task N
   (`<name>`), plan `<plan path>`", plan path + Task ID/name, worktree path, round `R`, `FIX_BASE`
   (the revised implementation result in the review task's `needs` carries the new head), the
   complete open findings from the rejected review verbatim (or a pointer to the thread where they
   are recorded), and relevant rulings. State the read-only boundary (Read/Glob/Grep only; no
   shell, git, or tests), the scope (verify each finding ADDRESSED/NOT ADDRESSED and check the fix
   scope for new Critical/Important breakage; do not re-review untouched code), and the result
   contract (`PASS ` completed or `FAIL ` blocked). The unblocked review task waits behind its
   `needs` (`impl-N`) until the revised implementation completes, then resumes its own reviewer
   session and rechecks.
5. **Wait for the revised implementation, then read the review result** via
   `BoardStatus`/notification (page long results). Handle a `blocked` or `failed` implementation
   attempt with [handling-reports.md](handling-reports.md) inside this round; the round completes
   only when that same implementation task completes and the same review task rechecks it. Do not
   publish a second implementation task for the same work.
   - **`PASS ` (completed):** the deliverable is accepted. The same review task ID remains in the
     downstream `needs` chain, so its completion releases the next task without adding a new task.
     Record the round summary with `BoardReport` on the same review task. Done with this task.
   - **`FAIL ` (blocked again):** the same review task is blocked again; the new open findings are
     the next round's input. New Critical/Important breakage in the fix scope joins the open
     findings list. Out-of-scope observations are non-blocking: append them as deferred minors
     (`BoardReport` on the review task) and carry them to the final review; they never extend the
     loop. Summarize the round with a `BoardReport` on the review task:
     `Task <N>: fix round <R>/5 (<X> addressed, <Y> open — <finding one-liners>; commits <a7>..<b7>)`.
     The review task's thread is the round record; count rounds from those reports and the task
     history via `BoardStatus` `view=thread` rather than trusting memory. The next round revises
     the same implementation task and unblocks the same review task again.
6. **No-Board mode.** The same round cap and evidence gate apply: dispatch a fresh fix
   subagent with the findings/rulings/result context directly in its dispatch instruction, wait
   for its result, then dispatch a fresh independent read-only re-review subagent with the
   findings and the fix result pasted into its dispatch. Accept only a `PASS ` result; otherwise
   the open findings feed the next round.

Never edit code or fix findings in the Coordinator session: the Coordinator does not edit code,
and an unreviewed fix skips the gate. Every fix goes through the same implementation task
(revised) and its review task (unblocked/rechecked).

## The Breaker

When round 5's review still leaves findings open, stop revising the implementation task and
unblocking its review. Adjudicate each open finding yourself — you hold the planner's structured
result and the cross-task context the reviewer lacks (the Coordinator cannot read the plan file),
and the spec is the binding authority:

- **The reviewer is wrong, or the point is contestable:** park it. Attach a `BoardReport` to
  the review task (in no-Board mode record it in your context and pass it to the final review):
  `Task <N>: parked — <finding> — Ruling: <why the code stands> — <what it costs if wrong>`.
  The final whole-branch review sees both sides.
- **Real, but nothing downstream builds on it:** park it the same way with a ruling that says
  it is real and deferred.
- **Real and load-bearing** — a later task builds on it, or it reveals a plan defect: rule on
  the smallest change that unblocks the dependent work, record the ruling with `BoardReport`,
  and post it to the affected task thread (a short pointer in the newest replies is enough).
  Parking a structural failure silently lets every dependent task build on it. Stop only when the
  defect leaves every path forward a guess (a stop condition from the top of `SKILL.md`).

Adjudicate only at the cap. Adjudicating earlier to end a loop is pre-judging with a different
name. Every adjudication is a `BoardReport` and a carried ruling in the final report — a silent
discard is forbidden.

**Releasing the chain after a parked review.** A review task that ended `blocked` stays blocked;
the Board only completes a review task when its result starts with `PASS `. Do not create a new
re-review task to bypass it. If the next implementation task is waiting on that blocked review
and its findings are parked at the cap, update its complete `needs` list with `BoardControl`
`needs` to drop the blocked review task while keeping the implementation task ID (and any
completed implementation task IDs). A waiting task whose remaining `needs` are all completed
becomes ready on that update. Record the ruling and the released `needs` change with
`BoardReport`. If the parked review is the last deliverable's, the final whole-branch review
depends on the last completed implementation task instead of the blocked review, and its task
text includes the parked findings verbatim so it can inspect them.
