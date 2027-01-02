Delegate a coherent investigation, implementation, or verification task to a sub-agent with an independent context. Delegation may be sequential: an investigation can inform a later implementation. Follow the system's SubAgent Delegation policy for ownership and direct-work exceptions, including applicable active skill overrides. Default resume, fork and execution-mode advice below does not override a skill's fresh-instance or background-only contract. Choose an ID from the available catalog or a current loader suggestion; definitions may come from project configuration, enabled plugins, built-in providers, or MCP resources.

Fork mode (fork: true):
- Inherits the parent's frozen system prompt, a full history snapshot at launch time, and the parent's core tool set (Filesystem, Bash, Web, MCP)
- Does NOT inherit the Agent tool (prevents recursion) nor Cron / Workflow / Plugin extension tools; parent agent_overrides blocks do not enter the forked prompt
- The prompt is treated as a directive within the existing context, not a standalone briefing
- Do NOT re-explain background that is already in the conversation history
- Use for tasks that require context from the ongoing conversation (e.g., continuing a multi-file refactor)
- The forked agent follows a structured output format: Scope, Result, Key files, Files changed

Usage:
- State the assignment briefly in the prompt parameter. The sub-agent has no access to the parent conversation history
- **subagent_type is REQUIRED for NEW sub-agents** unless fork=true. Specify an exact ID from the available catalog or a current loader suggestion; the loader resolves its definition from the configured source. Do NOT omit this parameter unless you intend to fork the current agent — **or resume** (when `resume_thread_id` is provided, `subagent_type` and `fork` are ignored: resume takes priority)
- The sub-agent inherits the parent's tool set by default, excluding Agent itself (to prevent recursion)
- **Authorization boundary**: approving the `Agent` tool grants the sub-agent the right to execute its inherited tools. Sub-agents do NOT run per-tool HITL approval — internal tool calls (Bash, Write, Edit, WebFetch, MCP, ...) execute without further approval prompts. Only a lead started by the root can delegate one additional level when its tool set permits it. Workers cannot delegate further.
- Agent definitions may restrict available tools via the tools and disallowedTools fields in frontmatter
- The sub-agent executes in isolated state — it cannot access the parent's message history or intermediate results

Model selection (model):
- Optional; only applies to NEW defined-type sub-agents (subagent_type path, including background). Overrides the `model` declared in the agent definition frontmatter; when omitted, the definition's model is used as-is
- **Default: omit `model`** so the definition's own model applies; override only when the user explicitly requests a specific model. Keep a role's declared model for normal work — explorer and other read-only review roles rely on their own definition model (such as `haiku` with a large context window); do not override them with a small-window profile like `sonnet` unless the user explicitly requests that model
- Available tiers: `inherit` (use the parent agent's model), `haiku` (fastest/cheapest, best for quick lookups and simple sub-tasks), `sonnet` (balanced default), `opus` (strongest reasoning), `fable` (flagship tier)
- Unknown tiers are rejected with an error — never silently ignored
- Does NOT apply to forks: `fork: true` always inherits the parent model, and `model` is ignored
- resume 不接受模型覆盖：`resume_thread_id` 从当前磁盘上的 Agent 定义及其 frontmatter model 重建模型，不保留先前的 model override，本次 resume 调用的 `model` 参数也被忽略

Handoff and follow-up:
- Give the goal and scope; state acceptance or verification only when the task's risk or acceptance requires it. Ordinary changes are self-checked by `coder`. Include only the details the recipient cannot obtain independently.
- Keep a coherent deliverable with the same child through completion; parallelism is optional.
- For an interrupted/error or `status: incomplete` result, first account for outstanding commands and side effects. Resume the unfinished assignment only when the applicable workflow permits reuse; under a fresh-instance contract, settle remaining writes and pass the unfinished scope and prior artifacts to a new agent. Never resume a finished assignment or use resume as a status probe; a receipt's `resume with Agent(...)` example is an available operation, not permission to ignore the active contract. An incomplete result does not mean background tasks completed or Shell was cancelled. To clarify an active assignment without risking reactivation, use `send_only: true` with a non-empty `prompt`.
- When nudging an active child to wrap up with `Agent(resume_thread_id, send_only: true)`, ask it to immediately return its confirmed findings plus explicit unknowns without calling more tools. Do not ask for additional evidence or line-number proof, which can keep it looping.

Return format:
- If the sub-agent made tool calls, the result includes a summary of tools used followed by the final response
- If no tool calls were made, only the final response text is returned

Execution mode (always background):
- Every sub-agent runs asynchronously; the main agent continues immediately. There is no synchronous execution path and no mode parameter. A legacy `run_in_background` field is accepted for compatibility and ignored, including an explicit `false`.
- No fixed limit on concurrent background tasks.
- The main agent will be notified when the task completes via a system message.
- The launch receipt reports the task id (`bg-...`) and the sub-agent's `child_thread_id` (resume with `Agent(resume_thread_id: xxx)`); use that thread identity, not the task id, for a later resume. 启动后通常仍 active：若要补充任务，使用 `Agent(resume_thread_id: xxx, prompt: "补充指令", send_only: true)`，防止目标已结束时意外恢复执行；不要用省略 prompt 的调用轮询状态。
- A loaded skill's fresh-instance contract still governs whether reusing an existing child is permitted.
- While a background read-only review agent (e.g. `explorer`) is reviewing files, do not modify those files concurrently: wait for its report or complete the snapshot review before editing, otherwise it may keep re-verifying the moving files and never return.

Send or resume (resume_thread_id):
- Use the existing `resume_thread_id` and `prompt` fields to continue interacting with a sub-agent. The target's current execution state determines the behavior; read the returned `action` to distinguish sending from resuming.
- Set `send_only: true` when only in-flight clarification is authorized. It requires `resume_thread_id` and a non-empty `prompt`. The call sends to the current live receiver or fails; it never restores a persisted thread or starts execution if the receiver ended. Do not remove this flag to bypass a failed send under a fresh-instance contract.
- **Active background sub-agent in this session:** a non-empty `prompt` is queued as Defer and the tool immediately returns `action: send`, `status: queued`, and the target IDs. It does not create or resume execution or interrupt an in-flight model/tool call. Defer enters the transcript at the next Receive and drives a subsequent model call, including after a final answer. Queued does not mean read or durably saved; cancellation or execution limits can still prevent consumption.
- **Non-active thread, with `send_only` omitted or false:** the persisted transcript is replayed and execution resumes in the background, returning `action: resume`. `prompt` is optional; omitting it implicitly continues the task. Use this path only when the applicable workflow permits reactivation.
- Active threads without a live background receiver in this session (including crash leftovers or another session's tasks) return an error. They are not silently resumed or recreated.
- Both paths take priority over `subagent_type` and `fork`; those fields are ignored. Sending requires no additional tool or parameters.
- **Common failures**: (1) passing `subagent_type` or `fork` with `resume_thread_id` is harmless — resume takes priority. (2) A background `task_id` (`bg-...`), its UUID without the `bg-` prefix, or another non-thread value is rejected: `child_thread_id` is a thread identity, not a task id. Use the `child_thread_id` from the launch receipt/notification, or omit `resume_thread_id` to start a new sub-agent. (3) `thread not found` / `invalid thread id` means the id is stale, wrong, or malformed.
