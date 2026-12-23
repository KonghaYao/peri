# The Fix Loop

A rejected review contains `FAIL ` with findings or lacks concrete acceptance evidence. Keep
the implementation result, reviewed revision, task identity, expected deliverable, test
receipts and findings together. Record minor non-blocking observations for the final review.
A missing acceptance check is blocking regardless of its label.

## One round

For rounds 1 through 5:

1. Copy every still-open finding, including severity, requirement and file:line evidence.
   Check that the worktree still contains the reviewed revision; reconcile unexpected changes
   before assigning another writer. Name the fix base and carry any binding rulings.
2. Dispatch a fresh fixer with [the implementation instructions](../implementer-prompt.md),
   task ID, plan/spec, worktree, round, the complete findings and prior result. When a Workflow
   owns the repair, it schedules this stage. The fixer reports the exact resulting revision or
   diff identity, changed files, per-finding dispositions and covering tests with output.
3. Assign [scoped re-review](../re-review-prompt.md) to an independent read-only worker. Give
   it the same findings, before/after identities and full fix result. It checks each finding
   against the worktree, plus new Critical or Important defects introduced by the fix.
   Unrelated observations go to the final review.
4. Record `Task N, round R/5: addressed, open, deferred, revision`. A current `PASS ` with
   evidence releases the task. Otherwise carry all unresolved findings into the next round.
   A failed worker execution goes through [reconciliation](handling-reports.md); it does
   not constitute a completed review round or permit duplicate in-flight writes.

## At the cap

Stop opening rounds after five. For each remaining finding, compare the evidence with the
binding specification. If the finding is mistaken or outside the agreed scope, document the
specific reason and risk. If real and non-blocking, park it explicitly for the final review.
If a later task depends on an unfulfilled requirement, leave that task blocked and report
the smallest viable change or decision required. Never record a failed check as a pass, or
silently discard a finding to advance. Pass all rulings to the whole-branch reviewer.
