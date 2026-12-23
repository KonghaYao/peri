# Final Review and Finish

## Run the plan's closing checks

Have a tool-equipped worker inspect the closing sections of the plan and execute the required
integration, regression, manual or release checks within the authorized scope. Record each
command, outcome, worktree, revision and any unavailable prerequisites. Return actual failures
to the affected implementation and recheck the current revision. A blocked requirement stays
visible in the outcome.

## Whole-branch review assignment

Dispatch an independent read-only reviewer, distinct from the implementers and fixers. Supply
this file, the original request, plan and spec, worktree, execution base and current head (or
the inspected uncommitted diff), changed paths, ordered task results, all test receipts,
closing checks, rulings, parked findings and deferred minors. Confirm the evidence refers to
the same revision. The reviewer inspects the actual files with Read, Glob and Grep.

Review every required deliverable against the spec, trace cross-task interfaces, check disputed
findings and inspect regression coverage. The reviewer returns `PASS <specific evidence>` or
`FAIL <open findings>`, with severity and file:line evidence. Missing acceptance evidence is
blocking. Include unrelated observations and any verification limits separately.

## One final fix wave

For a failed whole-branch review, dispatch a fixer with the complete blocking findings, scope,
worktree, approved Git actions and current revision. Serialize overlapping fixes. Record exact
changes, command output and per-finding dispositions. Dispatch a fresh read-only reviewer with
[the scoped re-review instructions](../re-review-prompt.md), the same findings, closing checks
and the new revision. Repeat affected integration checks. This final wave has one recheck.
If blockers remain, record each remaining finding and its effect; do not start another wave or
claim the feature passed.

## Deliver

Report delivered behavior, branch and revisions, task and final review verdicts, check results,
unverified items, all deferred minors and rulings (including the cost if wrong). State any
unresolved blocker explicitly. Keep the plan and preserve unrelated changes. Merge, push,
publish, or delete a branch only when the user explicitly authorized that action.
