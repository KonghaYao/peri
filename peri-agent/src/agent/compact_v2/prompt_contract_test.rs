use super::generation::{SUMMARY_FINAL_PROMPT, SUMMARY_RECOVERY_PROMPT};
// Responsibility-specific cases share the original test namespace and fixtures.

#[test]
fn summary_instruction_lists_recovery_resources_before_current_state() {
    let prompt = crate::agent::compact_v2::generation::summary_instruction(1024);
    let system_prompt = crate::agent::compact_v2::generation::SUMMARY_SYSTEM_PROMPT;

    assert!(prompt.contains("Target at most 1024 output tokens"));
    assert!(prompt.contains("2. **Recovery resources**"));
    assert!(prompt.contains("3. **Current state and next action**"));
    assert!(
        system_prompt.contains(
            "The summary and the unchanged retained tail are the next agent's working memory"
        ),
        "摘要 system prompt 必须把摘要与保留尾定义为工作记忆"
    );
    assert!(
        system_prompt
            .contains("instead of rebuilding context by batch re-reading summarized files"),
        "摘要 system prompt 必须禁止压缩后批量重读重塑上下文"
    );
    assert!(system_prompt.contains("minimal necessary excerpt (offset/limit)"));
    assert!(system_prompt.contains("followed immediately by the edit or verification"));
    assert!(system_prompt.contains("Never list re-reading summarized files in full"));
    assert!(
        prompt.contains("The summary plus retained tail are the next agent's working memory"),
        "摘要 user prompt 必须把摘要与保留尾定义为工作记忆"
    );
    assert!(prompt.contains("instead of re-reading summarized files in bulk"));
    assert!(prompt.contains("Never list re-reading summarized files as the default next step"));
    assert!(prompt.contains("request only the minimal necessary excerpt (offset/limit)"));
    assert!(prompt.contains("then edit or verify immediately"));
    assert!(prompt.contains("which files were already read and which were modified"));
    assert!(
        prompt.contains("Mark each relevant file's status concisely (read / modified / pending)")
    );
    assert!(prompt.contains("Make the next action concrete and immediately executable"));
    assert!(prompt.contains("no next step asks to re-read summarized files in bulk"));
    let recovery = prompt
        .find("Recovery resources")
        .expect("the find fixture result is required for this assertion");
    let current = prompt
        .find("Current state and next action")
        .expect("the find fixture result is required for this assertion");
    assert!(
        recovery < current,
        "Recovery resources 必须是优先级 2，位于当前状态之前"
    );
    assert!(prompt.contains("SkillTool(\"<exact canonical name>\")"));
    assert!(prompt.contains("body archived by this compaction"));
    assert!(prompt.contains("when retention is not explicitly shown"));
    assert!(prompt.contains("preloaded; do not reload"));
    assert!(prompt.contains(
        "Work which depends on a running background task or subagent waits for its result"
    ));
    assert!(prompt.contains("Summarize the supplied conversation history into a handoff summary"));
    assert!(prompt.contains("retained tail stays unchanged"));
    assert!(prompt.contains("Preserve task dependencies"));
    assert!(prompt.contains("Never invent a missing id"));
    assert!(prompt.contains("Contract: X. Recent actual: Y (deviation)."));
    assert!(prompt.contains("Recovery targets the contract"));
    assert!(prompt.contains("report it as unrecoverable"));
    // 重复 compact：恢复项是 Earlier summaries 合并规则的显式例外。
    assert!(prompt.contains("except Recovery resources"));
    assert!(prompt.contains("list every skill still active on every compaction"));
    assert!(prompt.contains("carry forward recovery items the previous summary left unfinished"));
    assert!(prompt.contains("never merge or omit a recovery item"));
    assert!(prompt.contains("record the user's latest choice"));
    assert!(prompt.contains("completing one work item does not end a session-wide mode"));
    assert!(prompt.contains("Distinguish skill activation from body visibility"));
    assert!(prompt.contains("Preserve an explicit user exit or override"));
}

#[test]
fn summary_prompts_require_cumulative_changes_and_verbatim_pending_edits() {
    let prompt = crate::agent::compact_v2::generation::summary_instruction(1024);
    let system_prompt = crate::agent::compact_v2::generation::SUMMARY_SYSTEM_PROMPT;

    for (name, text) in [("system", system_prompt), ("user", prompt.as_str())] {
        assert!(
            text.contains("cumulative modified-files list"),
            "{name} prompt 缺少累计修改文件清单字段"
        );
        assert!(
            text.contains("verbatim `old_string` excerpt"),
            "{name} prompt 缺少 verbatim old_string 片段要求"
        );
        assert!(
            text.contains("can be used directly for Edit without re-reading the whole file"),
            "{name} prompt 必须说明摘要片段可直接用于 Edit"
        );
        assert!(
            text.contains("Grep"),
            "{name} prompt 必须保留 Grep 定位后小片段读取的路径"
        );
        assert!(
            text.contains("10-40 lines"),
            "{name} prompt 必须限定确需原文时只读 10-40 行"
        );
        assert!(
            text.contains("edit immediately"),
            "{name} prompt 必须要求小片段读取后立即编辑"
        );
        assert!(
            text.contains("cover the whole list, not only the latest round"),
            "{name} prompt 必须要求最终答复覆盖全部历史修改"
        );
        assert!(
            text.contains("re-reading a whole file"),
            "{name} prompt 必须禁止把整文件重读列为默认步骤"
        );
    }

    assert!(system_prompt
        .contains("preserving earlier entries even when the current segment has no new edits"));
    assert!(system_prompt.contains("Do not copy whole files"));
    assert!(system_prompt.contains(
        "keep the full modified-files list plus only the most critical 1-2 verbatim snippets"
    ));
    assert!(
        system_prompt.contains("if Grep can locate it, read only 10-40 lines and edit immediately")
    );

    assert!(prompt.contains("Cumulative modified-files list (carry across compactions)"));
    assert!(prompt.contains(
        "Always inherit and preserve earlier entries from previous summaries even if the current segment has no new edits"
    ));
    assert!(prompt.contains("never drop historical modifications"));
    assert!(prompt.contains("Verbatim snippets for pending edits"));
    assert!(prompt.contains("Save only the immediately pending snippets, never a whole file"));
    assert!(prompt.contains("about 2,188 tokens at 32k"));
    assert!(prompt.contains(
        "keep the full cumulative modified-files list and only the most critical 1-2 snippets first"
    ));
    assert!(
        prompt.contains("Never list re-reading or fully re-reading a whole file as a next step")
    );
    assert!(
        prompt.contains("use Grep to locate the text, read only 10-40 lines, and edit immediately")
    );
    assert!(prompt.contains("except Recovery resources and the cumulative modified-files list"));
    assert!(prompt.contains(
        "Preserve every historical modification in the cumulative modified-files list and never drop earlier entries"
    ));
}

#[test]
fn recovery_prompts_name_recovery_resources() {
    for prompt in [SUMMARY_RECOVERY_PROMPT, SUMMARY_FINAL_PROMPT] {
        assert!(prompt.contains("recovery resources"));
        assert!(prompt.contains("skills whose bodies were archived"));
        assert!(prompt.contains("contract-vs-actual deviation"));
        assert!(prompt.contains("Do not call tools"));
    }
    assert!(SUMMARY_RECOVERY_PROMPT.contains("cut off"));
    assert!(SUMMARY_RECOVERY_PROMPT.contains("Continue exactly from the end"));
}

#[test]
fn continuation_hint_is_single_line_and_gates_the_first_action() {
    let hint = crate::agent::compact_v2::CONTINUATION_HINT;

    assert!(!hint.contains('\n'), "续接标记必须保持单行");
    for fragment in [
        "The summary below",
        "before the next work that depends on it",
        "SkillTool",
        "If a reload fails",
        "DiscoverSkillsTool",
        "cannot be recovered",
        "authoritative",
        "user instruction takes precedence",
        "working memory",
        "continue from the current task and next action in the summary",
        "instead of re-reading summarized files in bulk",
        "minimal necessary slice (offset/limit)",
        "edit or verify immediately",
        "do not pre-read all files before acting",
        "cumulative modified-files list",
        "preserve it across later compactions",
        "cover every historical modification in the final answer, not just the latest round",
        "pending-edit verbatim snippets",
        "edited directly without re-reading the whole file",
    ] {
        assert!(hint.contains(fragment), "续接标记缺少 {fragment}: {hint}");
    }

    let message = crate::agent::compact_v2::generation::build_summary_message(
        "<summary>body</summary>",
        crate::messages::MessageId::new(),
    );
    let content = message.content();
    assert_eq!(content.lines().next(), Some(hint), "首行必须是续接标记");
    assert!(
        content.starts_with(&format!("{hint}\n\n<summary>body</summary>")),
        "摘要正文必须位于续接标记之后"
    );
}
