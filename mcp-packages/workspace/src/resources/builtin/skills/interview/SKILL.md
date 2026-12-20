---
name: interview
description: "Interview me about any topic before planning"
userInvocable: true
argumentHint: "[any topic, idea, requirement, or question]"
---

Use the topic from this invocation, or the user's current request if none was supplied. It may be a feature, bug, product idea, research question, design decision, or writing task, not just software.

## Interview and explore

- Use `AskUserQuestion` (or the host's interactive equivalent) to resolve meaningful uncertainties in goals, constraints, implementation, UX, and trade-offs. Do not ask the user to find facts you can verify. Every question MUST have a recommended option: put it first, append "(推荐)" to its label, and start its description with the reason. Keep all user-facing text in Chinese. If the host has no interactive question control, present the choices in chat and wait.
- When a planning question requires nontrivial exploration in Coordinator mode, use `mcp__board__task_create` in channel `work` with `labels.kind=research`. In ordinary sessions, have the parent session launch a read-only `Agent` with `subagent_type: "explorer"` (or the available read-only equivalent). Give it a self-contained question, scope, and the evidence to return. Peri `Agent` already runs in the background; do not pass `run_in_background`, block waiting for each lookup, or spawn a child for trivial facts.
- Continue interviewing about independent decisions and recording resolved points while exploration runs. Keep the launch receipt separate from the result. Use the completion result before confirming a decision that depends on it. If exploration fails, is unavailable, or is still pending, label the gap and do not present guesses as findings.
- If already inside the read-only `plan` subagent, return a short exploration brief to the parent instead of trying to spawn another subagent. The parent routes the exploration according to the active session mode and supplies the result to the plan task. Do not add tools or widen the plan role's permissions for this workflow.

## Save the discussion and confirm the plan

- Keep the discussion and draft plan in a Markdown file under the current workspace's `.peri/plans/` directory, e.g. `.peri/plans/interview-<topic>.md`. In Coordinator mode, delegate the authorized document update through Board. In ordinary sessions, use the allowed filesystem Write tool with an absolute path. Update the same file as decisions and evidence arrive. The parent owns the discussion file; parallel explorers return evidence and do not edit it.
- Record goals and constraints, confirmed decisions and reasons, options still open, and findings with source references. Once the material questions are resolved, add the proposed steps and how to verify them (or a concrete action plan for non-code topics). Distinguish verified findings from assumptions.
- Check that the file was saved before linking it. In chat show the path, a short summary, and the next decision or confirmation question, not the full discussion or plan. If writing is unavailable or fails, explain the blocker instead of claiming a file exists or pasting the full draft.
- Do not implement or modify project source before the user confirms the saved plan.
