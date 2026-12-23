---
name: finish-feature
description: Use when the user asks to finish a feature request — this skill completes one whole feature request, possibly split into many Plan Tasks and many implementation/review tasks (impl-N / review-N), never a single Board task. Dispatch a planner subagent to write the implementation plan, execute it through the Board when available (or ordinary subagent dispatch otherwise) with an independent review after every task, and finish with a whole-branch review.
---

# Finish Feature

Complete a whole feature request — never a single Board task: one request may span multiple Plan
Tasks and `impl-N`/`review-N` tasks. **Plan** with a **planner subagent** writing
`./.peri/plans/YYYY-MM-DD-<feature-name>.md` (user preference overrides default) inside the target
worktree, then **execute and review**: one implementer per Plan Task, an independent read-only review
per deliverable, the fix loop on rejected reviews, a whole-branch review, and the final report.
**Announce at start:** "I'm using the finish-feature skill to plan and finish this feature request."

**You are the Coordinator (host), not a worker.** You only dispatch subagents, wait for results, and
advance on evidence. Do not plan, write files, run git, read files, or edit code yourself — in Board
Coordinator mode you have only `SkillTool`, `DiscoverSkillsTool`, Board tools, `AskUserQuestion`,
`ToolSearch`/`ToolInvoke`, and `ReadContextArchive`: no Read, Glob, Grep, Write, or Bash. Everything
you must execute is in this file; you never read another file in this skill. Never treat a missing
tool as an excuse to do the work inline; dispatch it or report blocked.

| Worker | Prompt file | Dispatch mode |
|--------|-------------|---------------|
| Planner | `planner-prompt.md` | `kind=implementation` task or ordinary subagent |
| Implementer / fixer | `implementer-prompt.md` | `kind=implementation` task or ordinary subagent |
| Task reviewer | `task-reviewer-prompt.md` | `kind=review` task or independent read-only subagent |
| Scoped re-reviewer | `re-review-prompt.md` | `kind=review` task or independent read-only subagent |
| Final whole-branch reviewer | `final-reviewer-prompt.md` | `kind=review` task or independent read-only subagent |

## Skill Directory and Prompt Paths

The loaded skill body carries only a URI annotation such as `skill://project/finish-feature/SKILL.md`.
Resolve `<skill-dir>` from its scope: `skill://project/<name>/SKILL.md` →
`<project working dir>/.claude/skills/<name>/` (this repo: `/Users/mino/code/peri/.claude/skills/finish-feature/`);
`skill://user/<name>/SKILL.md` → `~/.claude/skills/<name>/`; any other
`skill://<scope>/<name>/SKILL.md` → that scope root's `skills/<name>/`, or the locate fallback if the
scope root is unknown. You cannot read, verify, or inline these files yourself. Every task text or
dispatch gives the **absolute** path `<skill-dir>/<prompt-file>` and tells the worker to read it first
and follow it; use the `skill_dir` the planner verifies once available, else the URI-derived candidate.

- **Planner verification:** the planner (has Read/Glob/Bash) confirms `<skill-dir>/planner-prompt.md`
  and its four sibling prompts exist and returns `skill_dir` (verified absolute path) plus the
  verified prompt-file list — or `skill_dir: unavailable` with the locations it checked.
- **Fallback when unavailable/unreadable:** a worker that cannot read its prompt path submits
  `blocked` naming that path instead of proceeding without role instructions. On that report or
  `skill_dir: unavailable`, dispatch a small tool-equipped worker (`kind=implementation` task or
  ordinary subagent) to locate the skill dir — check `<target worktree>/.claude/skills/finish-feature/`,
  `<project root>/.claude/skills/finish-feature/`, `~/.claude/skills/finish-feature/`, and configured
  skill roots, confirming `SKILL.md` frontmatter `name: finish-feature` — returning verified absolute
  prompt paths (content only if a prompt is reachable solely as content and fits 10,000 UTF-16 units).
  If the blocked task is the worker itself, post the verified path or content in the same task
  thread and `unblock` that same task; never create a replacement task. Never assume you can
  inline files yourself; never drop role requirements.

**Board tools:** `BoardPlan`, `BoardStatus`, `BoardControl`, `BoardReport`, `BoardMessage`,
`BoardMembers` (deferred: `ToolSearch` + `ToolInvoke`). Without the Board use ordinary subagent
dispatch; roles, gates, fix loop, and final review are the same.

**Stop conditions (only these four):** (1) an irreversible or destructive operation; (2) a
security-sensitive action; (3) a side effect outside this worktree that norms say to ask about first
(a merge, a push to a shared branch, a publish); (4) a plan so broken that every path forward is a
guess. Stop and ask the user; everything else is decided and recorded as a ruling.

**Continuous execution:** never pause between tasks to ask whether to continue — execute the plan to
the end.

**Rulings, not stalls.** Conflicts, ambiguities, plan defects, and a fix-round cap you would have
asked to exceed are yours to decide: the spec is the binding authority, the plan is its argument, and
your judgment settles what neither answers. You hold the planner's structured result and the
cross-task dispatch/review record — not the plan file itself. Record every ruling as
`Ruling: <what you decided> — <why> — <what it costs if wrong>` and carry it in the final report,
final review context, and affected task/dispatch text; in Board mode also attach it with
`BoardReport`. Workers get rulings from task text, task thread, dependency results, or dispatch
context — there is no rulings file. A wrong ruling costs visible rework; a stalled session costs the
user's day.

```mermaid
flowchart TD
    start["User feature request"] --> planner["planner subagent<br/>planner-prompt.md"]
    planner --> plan["Plan file<br/>./.peri/plans/YYYY-MM-DD-feature.md"]
    plan --> impl["implementer subagent: Task N<br/>implementer-prompt.md"]
    impl --> review["independent review: Task N<br/>task-reviewer-prompt.md"]
    review -->|PASS| more{"More Plan Tasks?"}
    more -->|yes| impl
    more -->|no| final["final whole-branch review<br/>final-reviewer-prompt.md"]
    review -->|FAIL| fix["revise implementation task: round R<br/>implementer-prompt.md"]
    fix --> rereview["unblock same review task<br/>re-review-prompt.md"]
    rereview -->|PASS| more
    rereview -->|FAIL, rounds 1-4| fix
    rereview -->|FAIL, round 5 cap| breaker["Coordinator ruling at cap"]
    breaker --> more
    final -->|PASS| finish["Deliver final report"]
    final -->|FAIL| wave["one fix wave: revise implementation<br/>then unblock final review"]
    wave --> finish
```

---

## Phase 1: Plan (Dispatch the Planner)

1. **Publish/dispatch the planner** with the user's feature request, spec/design doc path (if any),
   target worktree (or "current working tree"), plan path or preference, explicit authorizations
   (for example work on `main`), prior rulings, and the absolute path to `<skill-dir>/planner-prompt.md`.
   Tell it to read the prompt first, verify the skill directory and role prompt files, and report
   the verified `skill_dir` + prompt-file list.
   - **Board:** `BoardPlan` with one `kind=implementation` task key `planner`, shared `resource`
     label (for example `<plan-basename>-worktree`), stable `requestId` `<plan-slug>-planner`; task
     text ≤ 10,000 UTF-16 units (longer request: include spec/issue path and exact acceptance
     criteria). The planner runs the branch/worktree checks because you cannot run git:
     `git branch --show-current`; on `main`/`master` create `<plan-file-basename>` with
     `git switch -c <plan-file-basename>` unless the user explicitly authorized work on `main`;
     record `BASE` via `git rev-parse HEAD`; inspect `git status --short` and report unrelated
     uncommitted changes (never stash, clean, or commit them); return `blocked` with exact paths on a
     wrong/dirty tree or unresolved preflight conflict.
   - **No Board:** dispatch one ordinary planner subagent with the same context and prompt path.
2. **Wait for the planner result and read it.** Board: notification + `BoardStatus` (`view=tasks`;
   `view=result` with `taskId` and `epoch` paging long results; `view=thread` for reports). No-Board:
   the subagent result. It must give: plan path, spec path, target worktree, branch and branch-guard
   action, base commit SHA, working-tree state, ordered Task list (IDs and names), header check,
   preflight status/rows/rulings, risks, open questions, and verified `skill_dir` + prompt-file list
   (or `skill_dir: unavailable` with checked locations). Missing items or a `blocked`/`failed`
   planner → "Handling Non-Completed Tasks" below. Branch-guard failure, unrelated uncommitted
   changes, or a preflight conflict with no ruling → resolve with a recorded ruling or stop only
   under a stop condition; never publish implementation tasks into a dirty/wrong branch. Keep
   planner rulings and carry them into affected task texts or task threads and the final review.
3. **Continue directly into execution.** Do not ask approval of the plan, do not ask which execution
   method to use, and do not hand off to another skill. Stop only for a stop condition.

## Phase 2: Execute and Review

Both modes execute the same gate: one implementer per Plan Task in order, one independent read-only
review per deliverable, a fix loop on rejected reviews, then a final whole-branch review. The
Coordinator never edits code or fixes findings itself.

### Board Mode

- **Pipeline publication.** After the planner returns, publish the pipeline with `BoardPlan` under a
  stable `requestId` (for example `<plan-slug>-tasks`): per Plan Task N, one `kind=implementation`
  task key `impl-N` and one independent `kind=review` task key `review-N` with
  `needs: [{"key": "impl-N"}]`. Review tasks run with the read-only tool face (Read, Glob, Grep) and
  are never edited into implementation work.
- **Serial chain & resource.** `impl-1` has no prerequisites; for N > 1, `impl-N` needs
  `impl-(N-1)` and the accepted review task for Task N-1 (`review-(N-1)`), so two write tasks never
  run concurrently and the next task starts only after acceptance. Put the same non-empty `resource`
  label (for example `<plan-basename>-worktree`) on every planner, implementation, review, and
  final-review task; `kind` alone never serializes work. Fix rounds keep the same `impl-N` and
  `review-N` task IDs, so the chain stays intact.
- **Persistent workers and independence.** Each Board task owns one persistent worker session:
  `unblock`, `reopen`, and `revise` resume the same task's session, history, and Agent ID, while a
  new task starts a new session with empty history. Never use an implementation task's session as
  its reviewer: implementation and fix rounds resume the implementation task's own session, and
  review rounds resume the review task's own session. Leave tasks unassigned unless registered
  employees (`BoardMembers`, `for`) are needed; Board refuses an employee who completed a
  prerequisite, so add an independent member rather than weakening the review.
- **Task text context.** Workers read plan/spec/worktree files directly; there is no brief, report,
  diff package, rulings file, or instructions file. Compose each task text within 10,000 UTF-16
  units: absolute prompt file path under the verified `skill_dir` (unreadable path → worker submits
  `blocked` → locate fallback), plan path and Task ID/name, worktree path and relevant base/head
  commits, spec path, relevant rulings verbatim, prior-round context/findings, required result
  evidence, and the reviewer read-only boundary + `PASS `/`FAIL ` contract. If it would exceed 10,000
  units, drop background prose before any exact value, requirement, ruling, or finding; split work
  only where this skill says to.
- **Implementation task text** points to `implementer-prompt.md` first. The worker reads the plan's
  Global Constraints, Review Focus, `**Spec:**`, and Task N section, implements the task (or listed
  fix findings), runs/reports the named tests, commits on the current branch, self-reviews, and
  reports status, **base/head commit SHAs + subjects**, **changed files**, **test commands/results**
  (TDD RED/GREEN if required), what changed, and concerns. On a fix round include open findings
  verbatim and require finding dispositions.
- **Review task text** points to `task-reviewer-prompt.md` (initial review); before unblocking a
  rejected review for recheck, post the absolute path to `re-review-prompt.md` and the round inputs
  to the same review task thread. Dependency evidence is the completed implementation result
  injected by Board `needs`; verify claims against actual worktree files (Read/Glob/Grep only — no
  shell, git, tests); read the plan Task section, Global Constraints, Review Focus, spec, and
  rulings. PASS requires `status=completed` and result starting `PASS ` + non-blank evidence; FAIL
  is `status=blocked` with `FAIL ` + full findings. Board approves only a `completed` review
  starting `PASS `; anything else settles `blocked` and starts the fix loop.
- **Roles and gate.** Planner/implementer/closing-check tasks use `kind=implementation`
  (write/command tools); review/final-review tasks use `kind=review` (independent read-only worker,
  never an implementer). A `PASS ` review releases the next implementation task through the
  existing `needs`. A rejected review stays `blocked`: check the reviewed epoch is current,
  `revise` the same implementation task with that epoch and a concrete reason, then `unblock` that
  same blocked review task so both resume their own sessions. Never overwrite task text, edit
  instructions files, or unblock a completed review.

### No-Board Mode

Use the host's ordinary subagent/Agent dispatch; do not hardcode tool names. Dispatch the planner
first and wait (same role prompt path and context). For each Plan Task in order: dispatch a fresh
implementer subagent, wait, then dispatch a fresh **independent read-only** reviewer subagent
(restrict its tools to read-only if possible; otherwise instruct it to use only Read, Glob, Grep and
never edit, run shell, git, or tests); never reuse the implementer's session as reviewer. Each
dispatch carries the absolute role prompt path under the verified `skill_dir`, plan path, Task
ID/name, worktree path, base/head commits, spec path, relevant rulings, and the previous
task/review/fix results verbatim as needed, plus the same required result evidence and `PASS `/`FAIL `
rule; paste findings and rulings directly into the next dispatch (no Board dependency injection).
Keep implementations serial on the shared worktree; accept only a result beginning `PASS ` plus
non-blank concrete evidence, otherwise run the same fix loop with fresh fix and re-review dispatches
(round cap and breaker included). A no-Board reviewer cannot run git or shell either; it reads
plan/spec/worktree files and the dispatch evidence.

### Fix Loop

A Board review task that settles `blocked` with a result not starting with `PASS ` (normally
`FAIL <defects>`; a `completed` review result without the `PASS ` prefix also settles as `blocked`)
is a rejected review. No-Board: any review result not beginning with `PASS ` is rejected.

**Before the loop starts** two kinds of findings leave the loop immediately:

- **Minor findings:** `BoardReport` on the review task (`Task <N>: minor (deferred): <one-liner>`)
  and list them for the final whole-branch review (no-Board: running record + final-review
  dispatch). A roll-up nobody reads is a silent discard. Minor findings never enter the loop.
- **Plan-mandated or plan-conflicting findings:** rule with the spec as binding authority, record the
  ruling via `BoardReport` on the affected task (no-Board: record and carry in dispatch), and post
  it to that task thread / carry it in the next work instruction before acting. Never dismiss a
  finding because the plan mandates it, and never publish a fix contradicting the plan without a
  recorded ruling.

Everything else enters the loop: spec compliance `❌`, any Critical or Important finding, any
unverified item you confirmed is a real gap.

**Board mechanics of one round.** A fix round **reuses the same two Board tasks**: revise the
completed implementation task (`impl-N`, resuming its own worker session), then unblock the blocked
review task (`review-N`, resuming its own reviewer session). Do not create a replacement
implementation/fix task or a new re-review task; do not overwrite task text; do not unblock a
completed review. **Five rounds maximum per task.** Board releases a task and injects dependency
evidence only when every prerequisite is `completed`; a rejected review is `blocked` and waits
behind its `needs` once unblocked. For round `R` (1–5):

1. **Read the review result in full** via `BoardStatus` (`view=tasks` for state/epoch; `view=result`
   with `taskId`, `epoch`, cursor paging). Extract every open Critical/Important finding and spec gap
   with its `file:line` evidence verbatim, including previous rounds' still-open findings. Never
   summarize away a defect.
2. **Record `FIX_BASE`** — the head commit the rejected review saw: the head named in the reviewed
   implementation result (the review is read-only, HEAD did not move). Tell the implementation task
   its base and require the resumed worker to verify `git rev-parse HEAD` equals `FIX_BASE` before
   changing anything; on mismatch it must submit `blocked`, not fix blindly.
3. **Revise the same implementation task** (`impl-N`). Re-read it via `BoardStatus` to confirm its
   id, current epoch, and that the reviewed epoch is still current. Call `BoardControl` `revise`
   (`task_update` `{id, action: "revise", epoch: <reviewed epoch>, reason}`) on that task with a
   concrete reason. If `revise` is unavailable, rejected, or the task's persistent session cannot
   resume, report it — never create a replacement task to bypass it.
   - **Findings and instruction go in the same task thread:** post them with `BoardReport`/reply.
     The host injects the newest five replies (each up to 1200 characters) as untrusted context and
     the worker can read the full thread, so keep the operative instruction in those newest replies
     and point to the full findings; never drop a finding. Include the absolute path to
     `<skill-dir>/implementer-prompt.md` (read first), "Fix round R for Task N (`<name>`), plan
     `<plan path>`", plan path + Task ID/name, worktree path, `FIX_BASE`, relevant rulings, and the
     open findings verbatim as mandatory requirements. Say: fix every finding or submit `blocked`
     with specifics; verify HEAD equals `FIX_BASE`; re-run tests covering amended code; commit;
     submit a `BoardSubmit` result with base/head commits, changed files, covering test
     commands/output, what changed, and each finding's disposition. The resumed worker keeps its own
     session history; never inject the reviewer's private history.
4. **Unblock the same blocked review task** (`review-N`). Post the round inputs to its thread, then
   call `BoardControl` `unblock` (`task_update` `{id, action: "unblock"}`) on that same task
   immediately after revising the implementation (never unblock a completed review and never
   create a new review task). Include the absolute path to `<skill-dir>/re-review-prompt.md` (read
   first), "Scoped re-review round R for Task N (`<name>`), plan `<plan path>`", plan path + Task
   ID/name, worktree path, round `R`, `FIX_BASE` (the revised implementation result in the review
   task's `needs` carries the new head), complete open findings from the rejected review verbatim,
   and relevant rulings. State the read-only boundary (Read/Glob/Grep only; no shell, git, tests),
   the scope (verdict each finding ADDRESSED/NOT ADDRESSED and check the fix scope for new
   Critical/Important breakage; do not re-review untouched code), and the result contract (`PASS `
   completed or `FAIL ` blocked). The unblocked review task waits behind its `needs` (`impl-N`)
   until the revised implementation completes, then resumes its own reviewer session and rechecks.
5. **Wait for the revised implementation and then the review result**, handling `blocked`/`failed`
   attempts with "Handling Non-Completed Tasks" inside this round. The round completes only when
   the same implementation task completes and feeds its result to the same review task; never
   publish a second implementation task for the same work. Read the review result via
   `BoardStatus`/notification (page long results).
   - **`PASS ` (completed):** accepted. The same `review-N` task releases downstream tasks through
     the existing `needs` chain; no new review ID is needed. Record the round summary with
     `BoardReport` on the review task. Done with this task.
   - **`FAIL ` (blocked again):** the same review task is `blocked` again; new open findings are the
     next round's input, and new Critical/Important breakage in the fix scope joins the list.
     Out-of-scope observations are non-blocking: append as deferred minors (`BoardReport` on the
     review task) and carry to the final review; they never extend the loop. Summarize the round
     with `BoardReport` on the review task:
     `Task <N>: fix round <R>/5 (<X> addressed, <Y> open — <finding one-liners>; commits <a7>..<b7>)`.
     The review task's thread is the round record; count rounds from reports and task history via
     `BoardStatus` `view=thread`, not memory. Next round revises the same implementation task and
     unblocks the same review task again.
6. **No-Board mode.** Same cap and gate: dispatch a fresh fix subagent with findings/rulings/result
   context in its dispatch, wait, then a fresh independent read-only re-review subagent with the
   findings and fix result pasted in; accept only `PASS `, otherwise open findings feed the next
   round.

Never edit code or fix findings in the Coordinator session: the Coordinator does not edit code, and
an unreviewed fix skips the gate. Every fix goes through the same implementation task (revised) and
its review task (unblocked/rechecked).

**The breaker.** When round 5's review still leaves findings open, stop revising the implementation
task and unblocking its review. Adjudicate each open finding yourself — you hold the planner's
structured result and the cross-task context the reviewer lacks (you cannot read the plan file), and
the spec is the binding authority:

- **Reviewer wrong or point contestable:** park it; attach a `BoardReport` to the review task
  (no-Board: record and pass to the final review): `Task <N>: parked — <finding> — Ruling: <why the
  code stands> — <what it costs if wrong>`. The final whole-branch review sees both sides.
- **Real, but nothing downstream builds on it:** park it the same way with a ruling that it is real
  and deferred.
- **Real and load-bearing** (a later task builds on it, or it reveals a plan defect): rule on the
  smallest change that unblocks the dependent work, record the ruling with `BoardReport`, and post
  it to the affected task thread (a short pointer in the newest replies is enough). Parking a
  structural failure silently lets dependents build on it; stop only when every path forward is a
  guess (a stop condition).
- Adjudicate only at the cap; adjudicating earlier to end a loop is pre-judging with a different
  name. Every adjudication is a `BoardReport` and a carried ruling in the final report — a silent
  discard is forbidden.

**Releasing the chain after a parked review.** A review that ended `blocked` stays blocked unless a
later revision unblocks it and it completes with `PASS `; the Board only completes a review task
when its result starts with `PASS `. Do not create a new re-review task to bypass it. If the next
implementation task waits on that blocked review and the findings are parked at the cap, update its
complete `needs` list with `BoardControl` `needs` dropping the blocked review while keeping the
implementation task ID (and any completed implementation task IDs); a waiting task whose remaining
`needs` are all completed becomes ready. Record the ruling and the released `needs` change with
`BoardReport`. If the parked review is the last deliverable's, the final review depends on the last
completed implementation task instead of the blocked review, and its task text includes the parked
findings verbatim.

### Unverified Items After a PASS

A review can return `PASS ` with an **Unverified** section (or a `FAIL ` naming missing evidence).
Reviewers are read-only (Read, Glob, Grep) and cannot run shell, git, or tests; they verify from
plan, worktree files, dependency results, and the implementer's reported test evidence. A reviewer
that cannot verify an **acceptance requirement** must return `FAIL`, not `PASS`: the gate passes only
when every acceptance check is verified. Unverified items accompanying a `PASS` are non-blocking notes
outside the task's acceptance criteria — but resolve every one before treating the deliverable as
done. You hold the planner's structured result and cross-task context the reviewer lacks (not the
plan file), yet cannot run commands: dispatch a tool-equipped subagent (planner, implementer/fix, or
an ordinary tool-equipped subagent) to check the worktree or run the named check and report back.

- **Not a real gap** (evidence exists elsewhere or the requirement does not apply): record a short
  `Ruling:` via `BoardReport` on the affected task (no-Board: running context + final review), post
  it to that task thread, and carry it in the next dispatch text and final report.
- **Real gap:** treat it as a failed spec review and enter the fix loop: check the reviewed epoch
  is current, `revise` the completed implementation task with the concrete gap, and post the
  finding to its task thread. An accepted review task that already completed with `PASS` is never
  unblocked or reopened — `revise` invalidates completed checks and they wait behind their `needs`
  until the revised implementation completes, then the same review task re-queues and rechecks in
  its own session (if the review is `blocked`, revise the implementation and then `unblock` that
  same review task). Never create replacement fix or review tasks; gate downstream work (or the
  final review) on the same review task completing `PASS `.

### Handling Non-Completed Tasks

Implementation/support tasks (planner, implementations, closing-check tasks) settle as `completed`,
`blocked`, or `failed`. Reviews that settle `blocked` with non-`PASS` go to the fix loop; this
section covers implementation/support tasks and review tasks that `failed` or were blocked by lease
expiry. No-Board mode applies the same logic to ordinary subagent results. First read the whole
picture: `BoardStatus` with `view=tasks` and `planId=<requestId>` gives state, `reason`, `result`,
and `epoch`; `view=result` with `taskId` and `epoch` pages a long result; `view=thread` with
`taskId` shows replies and `BoardReport` evidence. You cannot run git; when the result is unclear or
a task may have left partial work, dispatch a tool-equipped subagent (or a small
`kind=implementation` task for the side-effect audit) to inspect `git log`, `git status --short`,
and the worktree and report back.

Each Board task owns one persistent worker session. `unblock`, `reopen`, and `revise` resume that
same task's session, history, and Agent ID; a new task starts a new session with empty history. Keep
the same task for the same work; create a replacement task only after a task was canceled (terminal)
or when the objective genuinely changes.

- **Completed with concerns.** The work is done and the review task is already released; the full
  result is dependency evidence for the review task (`needs`), so the concern is visible to the gate.
  If the concern reports something the review cannot see (for example a scope question), record a
  ruling via `BoardReport` on the same task, post it to that task thread, and carry it in the next
  dispatch; route it into the fix loop when the review confirms a defect. Never ignore a correctness
  concern because status says completed.
- **Blocked (planner/implementation/support task).** The worker could not finish or asked for input.
  Change something before retrying — never just unblock and hope:
  1. *Missing context:* post the missing context to the same task thread (`BoardReport`/reply); the
     host injects the newest five replies, each up to 1200 characters, into the resumed worker's
     prompt as untrusted context, and the worker can read the full thread. Keep the operative
     instruction in those newest replies and point the worker to the full thread evidence; for
     substantial context, also make it a completed dependency result when available. Then call
     `BoardControl` `unblock` (`task_update` `{id, action: "unblock"}`) on the **same** task. Do
     not publish a replacement task for blocked work.
  2. *Ambiguous, contradictory, or wrong plan text:* rule on the correction with the spec as binding
     authority; record `Ruling: … — … — …` via `BoardReport` on the same task, post it to that task
     thread, and carry it into the affected workers' context/dispatch; then `unblock` the same task
     with a concise `BoardMessage`/reply pointing to the ruling. Every affected worker must receive
     the ruling in its own task/thread context; never inject private session history.
  3. *Task too large or unclear:* rule on how to narrow the remaining work and post the concrete
     instruction to the same task thread; if the objective genuinely changes, rule and create new
     task(s) only for the genuinely new scope, keeping the shared `resource` label and dependencies
     consistent rather than resending the same text unchanged.
  4. *Environment or permission problem:* fix what you can within approved scope; if it needs a
     user-only decision or permission (a stop condition), stop and ask; otherwise rule, post the
     concrete instruction to the same task thread, and `unblock` the same task.
  If `unblock`/`reopen`/`revise` or the task's persistent-session recovery fails (for example a
  corrupt or missing task binding), report that recovery failure; do not silently create a
  replacement task to bypass it.
- **Failed (implementation/support task, or a review task that failed).** The run failed rather than
  asking; reconcile side effects before retrying. Dispatch a tool-equipped subagent (or small
  reconciliation task for the side-effect audit) to inspect the worktree (`git log`, `git status
  --short`) and task thread; a failed run may have left uncommitted or partial edits. If understood
  and clean enough for a new attempt, post the findings and concise instruction to the same task
  thread and call `BoardControl` `reopen` (`task_update` `{id, action: "reopen"}`) on the failed
  task (only `failed` tasks reopen; it becomes ready for another attempt in the same persistent
  session). Do not publish a replacement task with updated context. If partial changes must be
  cleaned up or completed first, post the concrete reconciliation instruction to the same task
  thread before reopening — the resumed worker keeps the context of what it left behind; if side
  effects are unknown or irreversible, stop (stop condition) and report. A failed **review** task
  is reopened the same way only after you understand the failure; its own reviewer session resumes.
  A review that settled `blocked` with `FAIL ` is not a failed run — use the fix loop to `revise`
  the implementation task and `unblock` that same blocked review task.
- **Blocked by lease expiry.** The host blocks a task whose claim expired on an uncommitted attempt
  with a reason such as `Lease expired. Check partial changes and stopped execution before
  unblocking.` Treat it like an uncertain failed run: have a tool-equipped subagent inspect the
  worktree for partial changes, reconcile or rule, post the concrete instruction to the same task
  thread, then `unblock` deliberately; never unblock an expired lease blindly.
- **Canceled.** A task canceled with `cancelPlan` or `cancel` is terminal and will not run again. A
  replacement task is allowed here (or for a genuinely new objective): if the work is still needed
  for the request, publish one, carry the needed public context in its task text (within 10,000
  UTF-16 units), and update dependents' complete `needs` lists; the new task starts a new worker
  session with empty history. Otherwise record why it was canceled in the final report.
- Whatever the cause, write down what changed between attempts — a retry with no new information is a
  wasted attempt. Board mode records with `BoardReport` and in the task thread so it survives
  compaction; no-Board mode carries it in the next dispatch.

### Final Review and Finish

When every deliverable's accepted review has completed with `PASS `, or residual findings are parked
with rulings at the cap, the integration gate is met. Every check below that needs tools is done by a
dispatched subagent and reported back; you cannot run git, read files, or write files.

1. **Finish the plan's own closing sections.** The plan may have closing sections after the last Task
   section (for example verification or cleanup steps). You cannot read the plan, so publish/dispatch
   a small tool-equipped subagent: a `kind=implementation` task with the shared `resource` label and
   `needs` the last completed task in the chain (the last accepted deliverable's review task if
   completed, otherwise the last completed implementation task), or a fresh ordinary subagent in
   no-Board mode. Tell it to read the plan file's closing sections (everything after the last Task
   section), run every check they name comparing each `Expected:` line, and report every command and
   outcome; it must not treat notes about writing or handing off the plan (self-review, entering
   execution) as steps. If a check fails, treat it as a fix-loop finding: post the failure evidence
   and relevant rulings to the implementation task that owns the affected change (normally the last
   completed implementation task; never a new replacement fix task), `revise` that task at its
   reviewed epoch, and wait for the revised implementation and its invalidated review chain to
   complete; then re-run the closing check and record the new outcome (reuse the existing
   closing-check task through the normal Board controls when its state allows). In no-Board mode
   dispatch the fix and check subagents as usual. Record each check and outcome for the final
   reviewer.
2. **Collect rulings and deferred minors.** Recover from the Board and your dispatch context (no
   shared scratch file): rulings recorded via `BoardReport` on the plan's tasks (preflight, breaker
   adjudications, plan readings, context rulings — every line starting `Ruling:`); `BoardReport`
   evidence on the plan's tasks (deferred minors `minor (deferred)`, fix-round summaries, parked
   findings); the `PASS ` review results' deferred Minor findings and out-of-scope observations;
   no-Board mode: rulings, deferred minors, and findings carried in dispatch context and returned
   results. Read them via `BoardStatus` (`view=tasks` for the task list, `view=thread` for replies
   and reports, `view=result` paged for long results). Both lists — rulings and deferred minors — are
   exhaustive; a decision that lives only in your head dies on compaction.
3. **The whole-branch review.** The final reviewer is read-only (Read, Glob, Grep), cannot run git,
   and there is no diff package; it reads the plan, spec, and actual worktree files and checks them
   against results and context supplied in its task/dispatch text and dependency evidence.
   - **Establish commit facts.** `MERGE_BASE` is the base commit the planner recorded for the run;
     current head is the head commit named in the latest completed implementation result, or
     dispatch a tool-equipped subagent to report `git rev-parse HEAD` (and branch base if needed)
     when that result is not authoritative.
   - **Compose the final-review context** in the task text (or dispatch): absolute path to
     `<skill-dir>/final-reviewer-prompt.md` (read first; unreadable path → worker submits `blocked`
     for the skill-dir fallback; never Coordinator inline), plan path, spec/design doc path (from the
     plan where known, or `none`), worktree path, `MERGE_BASE`, `HEAD`, deliverable outcomes (Task
     IDs/names, accepted review outcomes, parked findings), complete deferred-minors list,
     complete rulings list, closing-check results, and read-only boundary + `PASS `/`FAIL ` contract.
     Keep ≤ 10,000 UTF-16 units; never drop a ruling or deferred minor; where lists are too long for
     one text, rely on completed dependency results (`needs`).
   - **Publish/dispatch the final review.** Board mode: publish its own `BoardPlan` (stable
     `requestId`, for example `<plan-slug>-final-review`) with one `kind=review` task, the plan's
     shared `resource` label, and `needs` the last completed task that transitively waits on all
     earlier work — normally the last deliverable's accepted review task (the same task across fix
     rounds); if that review was parked at the cap, the last completed implementation task. As space
     allows within Board's 20-entry `needs` limit, include earlier completed deliverable review task
     IDs (and the planner/closing-check task if useful) so their full results ride dependency
     evidence into the final reviewer. Never include blocked reviews as prerequisites. No-Board:
     dispatch a fresh independent read-only final-review subagent with the same context. Task text
     restates the `PASS `/`FAIL ` contract and plan path: a `PASS ` completed result approves; a
     `FAIL ` is submitted as status `blocked`.
   - **Wait** via `BoardStatus` (page long results with `view=result`, `taskId`, `epoch`) or the
     subagent result. `PASS ` (completed) → Finish. `FAIL ` (blocked) → the single fix wave.
4. **The single fix wave.** If the whole-branch review returns findings, there is **one** fix wave,
   not one fixer per finding. Reuse the existing tasks and persistent worker sessions; never create
   replacement fix or re-review tasks:
   1. **Record `FIX_BASE`:** the `HEAD` supplied to the final review (the review is read-only). Tell
      the revised implementation task to verify `git rev-parse HEAD` equals `FIX_BASE` and submit
      `blocked` on mismatch.
   2. **Revise the implementation task that produced `FIX_BASE`** — normally the last completed
      implementation task, or the specific implementation task owning the affected files when the
      findings name earlier work; never revise a completed review task. Re-read that task to confirm
      the reviewed epoch is current and call `BoardControl` `revise` (`task_update` `{id, action:
      "revise", epoch, reason}`) on that same task. Post the complete findings, `FIX_BASE`,
      relevant rulings, plan path, worktree path, and the absolute path to
      `<skill-dir>/implementer-prompt.md` (read first) to its task thread; the host injects the
      newest five replies (each up to 1200 characters), so keep the operative instruction there
      and point the worker to the full thread. The resumed worker fixes every finding (or submits
      `blocked`), re-runs covering tests, commits, and submits base/head commits, changed files,
      test commands/output, and per-finding dispositions. If findings span multiple implementation
      tasks, revise each owning task with its subset, keeping writes serial through the shared
      `resource` label and dependencies. If `revise` is unavailable or session recovery fails, report
      it; do not create a replacement fix task. Handle a `blocked`/`failed` task with "Handling
      Non-Completed Tasks".
   3. **Unblock the same blocked final-review task.** Immediately after revising the implementation,
      post the scoped recheck instruction, `FIX_BASE`, relevant rulings, complete findings, and the
      absolute path to `<skill-dir>/re-review-prompt.md` (read first) to that final-review task's
      thread, then call `BoardControl` `unblock` (`task_update` `{id, action: "unblock"}`) on that
      same task. This is the single whole-branch fix wave with no second wave, so the recheck is
      round `1`: include `Round: fix round 1 (1–5)` in that thread instruction and in the prompt
      inputs. It waits behind its `needs` (affected completed review tasks re-queue and recheck
      first), resumes its own reviewer session, reads the new head from the public task/review
      results in its thread or dependency evidence, and follows `re-review-prompt.md` for the fix
      scope: verdict each finding ADDRESSED/NOT ADDRESSED and check the fix scope for new
      Critical/Important breakage. A `PASS ` completed result approves; a `FAIL ` is submitted
      blocked. Never unblock a completed review and never create a new scoped re-review task.
   4. There is no second fix wave. After the final review's recheck: `PASS ` → Finish. Residual
      findings → adjudicate with the breaker rules above — rule and record via `BoardReport` and
      carry into the final report; park real non-load-bearing findings with a ruling; rule on
      load-bearing ones and say what you decided. Only the four stop conditions stop you here. Any
      residual load-bearing findings surface to the user in the final report; the final-review task
      may remain `blocked` with the residual findings recorded — never fake a `PASS`. No-Board:
      dispatch one fix subagent (or serial subagents if findings overflow) with
      `implementer-prompt.md` and the same findings/FIX_BASE/rulings, then a fresh independent
      read-only scoped re-review subagent with `re-review-prompt.md` and the same outcome rule.
5. **Finish.** Collect the record again (not a stale list): every ruling, in order, each with what it
   costs if wrong, under **"Rulings I made"**; every deferred minor under **"Deferred minors"**.
   Deliver the final report: what was delivered; task/review outcomes (including parked findings, if
   any); branch name; commit range; how to verify (tests/checks that ran and their evidence);
   deferred minors; rulings; unverified items and remaining risks. Lead with the outcome, then the
   reasons; do not invent results or hide a failed check. **Do not merge, push, publish, or delete
   the branch** unless the user explicitly authorized it — leave it for the user to review and merge.
   **No cleanup is needed:** there is no plan scratch directory to delete; the plan file in
   `./.peri/plans/` stays, and git history, Board records, and dispatch results are the record.

### Board State, Controls, and Rules That Do Not Change

`BoardStatus`: `waiting` (needs not all completed), `ready`, `claimed`, `blocked`, `failed`,
`completed`, `canceled`; reviews are approved only on `completed` + result starting `PASS `.
`BoardReport` attaches thread-visible evidence without settling the lease. `BoardMessage` replies to a
thread (a claiming worker sees the newest five replies, each up to 1200 characters, as untrusted
context and can read the full thread), so keep the operative instruction in the newest replies and
point to full thread evidence. After publishing do not poll in a loop: yield while live and act on
notifications. After compaction/interruption reconcile from `BoardStatus` (`summary`, `tasks` with
`planId=<requestId>`, `result` with `taskId` and `epoch` paged via cursor, `thread`) rather than
memory. `BoardControl`: `needs` replaces the complete prerequisite list (≤20 IDs), `unblock` only
from `blocked`, `reopen` only from `failed`, `revise` takes the current reviewed `epoch` and a
reason, `cancel` takes a reason, `pause`/`resume`/`cancelPlan` apply to the plan.

- **Persistent worker and independent review:** each Board task owns one persistent worker session;
  `unblock`, `reopen`, and `revise` resume the same task's session, history, and Agent ID, while a
  new task starts a new session with empty history. Implementation and fix rounds resume their
  implementation task's session; review rounds resume their review task's own reviewer session; never
  inject one session's private history into another. The task text, task thread, plan/spec/worktree
  files, and dependency results are the public evidence. Never skip the review gate or accept a
  review missing spec compliance or code quality; self-review never replaces the task review, and
  only a result beginning `PASS ` is an approval.
- **The Coordinator does not edit code:** code changes happen only inside implementation subagents,
  and every fix is re-reviewed through the same implementation and review tasks.
- **Never two implementation tasks at once on the shared worktree:** the `needs` chain and shared
  `resource` label enforce it; keep both intact when revising implementation tasks.
- **Continuous execution, rulings not stalls:** no mid-plan check-ins; record rulings instead of
  stopping unless one of the four stop conditions holds.
- **Never discard a finding; reviewers are read-only:** every ruling is a `BoardReport` (Board mode)
  and carried into the next task/thread/dispatch text and final report; `kind=review` workers have
  only Read, Glob, Grep and verify actual worktree files and result evidence, not a self-reported
  diff.
- **No Coordinator file reads:** you never read references, prompts, plans, diffs, or worktree files;
  workers receive verified absolute prompt paths and read their files directly.

## Common Rationalizations

| Excuse | Reality |
|--------|---------|
| "Close enough on spec compliance" | Reviewer found spec gaps = not done. Fix or hit the cap and rule — those are the only exits. |
| "I'll fix it myself, revising a task is overhead" | Coordinator edits skip review. Revise the same implementation task and unblock its same review task (no-Board: dispatch fix and re-review subagents). |
| "One more round will converge" | Past the cap, rounds do not converge — the failure is structural. Rule and release or stop. |
| "The reviewer will just find something new anyway" | Scoped re-reviews verify fixes and the fix scope; new findings on untouched code are recorded, not looped. |
| "This finding is obviously wrong, I'll drop it" | You rule only at the cap, and every ruling is recorded and carried forward. Silent discards are forbidden. |
| "The fix was small, skip the re-review" | Unreviewed fixes are how regressions land. Every round revises the same implementation task and unblocks the same review task for a recheck. |
| "I'll track progress myself instead of querying the Board" | Your notes die on compaction. Board state and results via `BoardStatus` are the record; reconcile after any interruption. |
| "The implementer said completed, so the review can be skipped" | The review is its own independent task/worker; only `PASS ` settles it as approved. |
| "Unverified items in a PASS can wait until the end" | Resolve them when you see them; a confirmed gap is a failed spec review. |
| "I can read the plan myself" | The Coordinator may have no Read/Write/Bash tools. Ask the planner or a tool-equipped subagent and act on its report. |
| "The details are in a references file I can open later" | The Coordinator has no Read tool and never reads references. This SKILL.md is self-contained; worker prompts are delivered by verified absolute path. |
| "I can inline a prompt file for the worker" | The Coordinator cannot read files. Use the planner-verified `skill_dir`, or dispatch a locate worker and send its verified paths/content. |
| "The worker will figure out the referenced prompt" | Every task text names the absolute prompt path under the verified `skill_dir`; an unreadable prompt path is a `blocked` report, not a guess. |
