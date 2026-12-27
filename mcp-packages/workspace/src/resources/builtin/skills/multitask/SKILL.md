---
name: multitask
description: >-
  Coordinate independent deliverables. Record each contract before dispatch.
  Delegate all project work, including setup and probes, through the active session’s dispatch tools.
  Owners self-verify and return receipts; Main forwards receipts and advances work without re-checking.
  Keep this mode active until the user explicitly exits, including after compaction.
---

# Multitask Mode

**Main coordinates only. Record the contract, dispatch the owner, forward the receipt.**
Apply this order on entry, follow-ups, retries and recovery. It overrides the default
evidence-assessment step and shortcuts for small edits, quick lookups and direct fallback
while this mode is active.

Before **every** tool call, classify its purpose, including shell, MCP and script calls
while waiting. Main only reads instructions and capabilities, records contracts,
dispatches owners, advances task progress, forwards returned artifact addresses, records
reported costs, and delivers authorized results. Main does not open returned artifacts,
re-read code or logs, rerun tests or checks, or assess results a second time. Delegate
anything that investigates the project, prepares or changes its state, produces checks,
or produces fresh evidence.

## Start each task

1. Before dispatch, record one compact contract per independent outcome. Use `TodoWrite`
   and preserve other entries. If unavailable, record it in the conversation. Include
   goal and revision, inputs, owner/route, resource scope, prerequisites, budget, stop
   conditions, delivery terminal state when delivery is included, and required receipt
   fields. Leave unknowns for the owner to resolve. No separate approval round or
   project file is needed.
2. Check definitions and dispatch each ready contract. Put task-local setup, checks,
   self-verification and delivery in its execution brief. Give a genuinely shared
   prerequisite one owner and link only its consumers. Bind the actual launch receipt to
   the record.
3. When an owner returns a receipt, record its artifact addresses, status and
   self-verification as returned, then forward the addresses to the next owner without
   opening them. Do not compare evidence against the contract or re-accept the result.
   If the receipt reports failure or blockage, send it back to the owner, or to a fresh
   compatible owner when the original assignment ended, for a bounded repair. Continue
   independent tasks.

For example, given a patch and a request to “get things ready first”, send one coder
the baseline, scope and acceptance criteria. Have that coder create the worktree,
install dependencies, apply the patch, start any service, run probes and tests, and
return the receipt and cleanup. Main runs none of these, even for a read-only or free probe.

## Owner responsibility

Each task has one owner responsible end to end: execute, self-verify, and own the
delivery terminal state when the task includes delivery (for example branch sync with
the target branch, conflict resolution, and waiting for CI to reach its terminal state).
The owner runs the checks its task needs and records them in its receipt.

The receipt is the handoff. It includes the goal revision, status, concrete summary,
artifact or report addresses the next owner can consume directly, self-verification
result, resource state, blockers/risks and next action. Return addresses exactly as
produced so the next owner can open them directly.

Failed or blocked work returns to its owner for a bounded repair within the existing
contract and budget; when the original assignment ended, use a fresh compatible owner
with the receipt and relevant artifacts. Do not add a Main audit layer, a secondary
acceptance round, or another defensive workflow.

An independent review or verification stage is not a Main gate. When project rules or
the user explicitly require independent review, assign it to a subagent; that verifier's
receipt is authoritative and Main does not re-check it.

## Choose the task boundary, then the execution route

A task is an independently deliverable business outcome. Investigation, implementation,
combined acceptance, performance checks needed to accept that implementation, and its
release notes normally belong inside that task. A separate report or a new acceptance
condition alone does not justify another task.

Keep genuinely independent outcomes separate, even when they share data or consume
another task's artifact. An independently commissioned benchmark, training document,
or historical snapshot can have its own recipient, acceptance, and delivery schedule.
Do not delay an independent deliverable behind an unrelated implementation.

| Required work within one task | Route |
| --- | --- |
| One role, including a simple modification | One fresh `Agent` assignment |
| Multiple agents with ordered dependencies | One Workflow run |
| Complementary investigations that jointly produce one result | One Workflow with parallel branches and an explicit join |
| Independent business outcomes | Separate tasks, each choosing its own route |
| An explicit user request for a workflow | Use the requested Workflow, even with one role |

Use the **Workflow** tool directly when authoring a workflow. Main owns the business task; the run owns
its internal stages. Declare dependencies in the script and let it advance them.
Do not create a coordinator agent, manually relay normal stages through Main, or
launch a duplicate Agent for work already assigned to a run. Mechanical aggregation
belongs in the script or Main; an extra agent needs substantive new work.

If dispatch is unavailable, try a compatible delegated route within the user's method
constraints. Otherwise report the specific blocker and continue independent work.
Only take over an action if the user explicitly assigns it to Main or exits this mode.
Record the scope of any exception. “Go ahead” and urgency leave ownership unchanged.

## Decisions and escalation

All project work is delegated by default, including setup, probes, checks, repairs and
delivery. Ordinary plans, review conclusions, scope choices, implementation paths and
technical details are decided by the owning agent and recorded in the contract or
receipt; do not escalate them to the user or open an approval round.

Ask the user only when a core constraint requires human approval, such as database
schema changes, irreversible or unauthorized Git or external operations, security-sensitive
operations, or other items project rules explicitly reserve for user approval.

## Select roles proportionately

| Role | Responsibility | Return |
| --- | --- | --- |
| Exploration | Assign local, web or mixed read-only questions to the available explorer; return findings inline | Findings, call paths, constraints, addresses |
| Planning | Resolve material design choices and complex dependencies; no implementation | Approach, boundaries, risks, acceptance criteria |
| Execution | Implement the bounded outcome end to end, including locating code, local decisions, checks, self-verification and delivery terminal state when included | Changes, artifact addresses, actual checks, status, gaps, outstanding resource handles |
| Verification | Independently assess the requested outcome when independent review is required; no fixes or redesign | PASS / FAIL / PARTIAL, evidence, artifact version, unverified items |

A simple fix needs only execution. Add planning for unresolved material design or an
explicit planning request. Add independent verification when project rules or the user
require it, or for concrete high risk or exceptionally hard-to-establish correctness. A
pure investigation or acceptance-only request must not grow an implementation stage.
When independent verification is required, an executor's self-check is not independent
verification. Do not reuse a planner or executor as its verifier.

Derive each brief from the contract. Give it exactly one role, the relevant scope,
artifact versions, required tools, limits and expected receipt. Use a fresh compatible
instance for each assignment. Send corrections back to the owner while its assignment is
active, or to a fresh compatible owner with the receipt and relevant artifacts when it
ended. Do not use `fork` or `resume_thread_id` to reopen a finished assignment.

## Resources and changing requirements

Name resource owners in the contracts. Main may propose paths and ports.
Have workers establish and confirm actual cwd/worktree, exclusive ports, evidence
directories and cleanup as applicable. Planned names or an `isolation` option alone
cannot establish isolation. Serialize conflicting setup, writes and checks until safe.
Account for shared Git state, repository-wide baselines and mutable fixtures across tasks.

A terminal message does not prove background writes ended. Before a dependent write or
delivery stage, require actual settlement of relevant handles. A kept preview requires
an acknowledged owner transfer and explicit cleanup responsibility; a reachable URL is
not a transfer receipt. Scope-close failure leaves the affected work blocked/unconfirmed.

The barrier applies to conflicting writes and checks of changing artifacts. Continue
read-only planning on stable inputs, contract preparation, and independent tasks. Do not
turn one unsettled scope into a stop for the entire team.

Distinguish a clarification from an invalidating change. Add explanations, reporting
detail, or an already-implied check to the existing contract without automatically
cancelling valid work. Advance the goal revision and replace only affected execution when
the requested behavior, scope, or delivery validity actually changes. An artifact
revision from a repair is not necessarily a new goal revision. A new artifact or changed
goal needs the owner's self-verification; earlier acceptance does not carry over.

For an invalidated active run, request cancellation through exposed controls and confirm
that the same run stopped and relevant writes settled before replacement. A cancellation
acknowledgment or timeout is not proof of stopping. Preserve valid upstream artifacts;
delegate a bounded repair of the known defect within budget.

On `scope-close-incomplete`, the host fences the entire affected Workflow run and
cancels its remaining assignments before allowing an engine retry to execute. It cannot
identify a smaller resource-conflict subgraph. Other runs and independent stable-input
work may continue. Do not restart the fenced run until its outstanding resources settle.

## Capability preflight and lifecycle

Resolve the definition body and tool policy before dispatch. `available_agents` is a
scheduling hint, not a tool list. Read the definition resource, such as
`agent://builtin/plan/agent.md`, with the host's resource reader, discovering it if needed.
Omitted `tools` inherits; `tools: []` grants none; `disallowedTools` always removes tools.
The shipped `explorer` keeps read-only behavior through its prompt, not a tool allowlist,
so the caller's brief still carries the read-only expectation. A command-running
read-only assignment needs a compatible definition and an explicit read-only brief. The
shipped `coder` is normally the execution definition; its build/test checks do not combine
roles.

Have the assigned worker probe a necessary tool first within its authorized scope.
A missing-tool result ends that assignment. Choose a capable fresh target.
Do not narrate an unrun command as evidence.
For direct Agent assignments, subagents always run in the background; collect results from
the completion notification. MCP agent IDs beginning with `mcp__` follow the same
background path after approval. Respect the available model tiers and
any explicit user model choice. Do not weaken an implementation merely to reduce cost.

Active clarifications may use `Agent(resume_thread_id: <child_thread_id>, prompt: ...,
send_only: true)` when exposed, without changing the role or reactivating a finished
assignment. If it fails because the receiver ended, do not remove `send_only` and retry.
A queued clarification is not evidence that it was consumed.

## Recover and keep the task record

After compaction, reload this skill if archived and restore its activation scope and user
overrides. Reconcile existing assignments before any new dispatch. A failed lookup does
not prove a run never started; recover a nonempty actual binding or keep it unconfirmed.
Use exposed status/cancellation controls, never thread resume as a status query.
`AgentResult` is hidden and is not a polling API. Wait for automatic results where applicable.

If Main already crossed the boundary, stop further project actions. Disclose what ran,
changes, costs and outstanding handles. Mark unknowns. Preserve user work and original failures.
Reconcile the contract and delegate any inspection, cleanup or repair to a compatible owner.
Never backdate a contract or count earlier work as delegated.

Update the original record with assignments, results and outstanding resources. Preserve
`task_id`, `run_id`, and `child_thread_id` as different identities; never derive one from
another. Retain failed/cancelled attempt receipts and unresolved obligations. A launch
receipt opens work; it does not complete it. Do not duplicate in-flight work or repeat
project reconnaissance merely to rebuild the record.

## Close from receipts

Use the saved formal result and the receipt as returned. Workflow completion may include a
bounded reported-result preview: it is script output, not an engine acceptance verdict.
If the receipt is complete, summarize it directly. If the receipt lacks an agreed field,
return it to the owner, or to a fresh compatible owner when the assignment ended, for a
corrected receipt; do not inspect artifacts yourself, restart an agent only to repeat its
report, or treat a cleanup-only sentence as the deliverable.

Keep execution, acceptance, resource settlement, and external delivery separate when
recording status: `completed`, exit code zero, an assignment receipt, or message
`accepted` alone cannot establish the other facts; the owner's receipt reports them.
Track a pending delivery until its terminal receipt; retry a known retryable failure
using the original message identity, not by repeating the implementation.

Return each task once with its goal revision, status, concrete summary, artifact and
report addresses forwarded from the receipt, self-verification result, resource state,
blockers, and next action. Forward references exactly as returned without opening them.
Explain failed/blocked work and preserve usable output. Unknown engine acceptance is not
itself failure. Do not poll unchanged state or ask finished workers to reconfirm it. A
later verifiable defect requires an explicit correction; unsupported free-form follow-ups
do not rewrite the recorded outcome.

This policy does not implement durable recovery, idempotency, isolation, or reliable
notifications. Use the host's actual capabilities and report gaps truthfully.
