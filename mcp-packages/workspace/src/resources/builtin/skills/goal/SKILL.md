---
name: goal
description: >
  Long-running goal tracking. Use when the user gives a complex task requiring
  multiple steps to complete.
  Triggers: "goal", "keep going until done", "don't stop until X".
userInvocable: true
argumentHint: "[objective description]"
---

# Goal Mode

## Start the goal

Discover `goal` with `ToolSearch` and call it through `ToolInvoke`. Use
`action=create` with an objective that captures the requested outcome and how
to verify it. One goal can occupy the session at a time.

## Continue the work

An automatic Goal reminder resumes the same task. Follow the user's latest
instructions, including any pause or change of scope. Use the conversation
or compact summary and the latest results to pick up where work stopped.
In Coordinator mode, inspect `BoardStatus` first. Reuse ongoing work and wait for
host delivery while it is running. Dispatch through `BoardPlan` only when the
remaining work is uncovered. In ordinary sessions, take the next authorized step
with the available task tools. For example,
after a failed run, inspect the result and try a correction. Recording the
failure still leaves the requested run outstanding.

Use the Goal tool when one of its actions applies.

- `complete` when the requested outcome is supported by concrete evidence.
  If a configured verifier identifies a missing result, pursue it.
- `block` when all remaining work depends on something you cannot resolve.
  Give the specific dependency in `reason`. Choose `retry_after_minutes` to
  match when it could change (3–120 whole minutes, default 15). Leave a
  `resume_hint` naming the resource to check and what to do if the blocker
  clears. On recovery, check the latest evidence and user instructions before
  acting on the hint.
- `clear` when the user abandons, resets or replaces the goal. This stops
  recovery and frees the slot even for a completed or blocked goal.
- `get` when you need the stored objective or current status to decide what
  to do next.

For example, if all runnable batches are verified and only batch D is waiting
for its owner to grant access, pass these arguments to `goal`.

```json
{
  "action": "block",
  "reason": "Batch D is the only unchecked dataset and the owner must grant read access.",
  "retry_after_minutes": 30,
  "resume_hint": "Check read access to batch D. Once granted, run its consistency check and add the result to the report."
}
```
