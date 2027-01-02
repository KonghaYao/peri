use crate::compact;
use crate::compact::{CONTINUATION_HINT, LEGACY_CONTINUATION_HINT};
use crate::messages::BaseMessage;
use crate::system_reminder;
use crate::system_reminder::ReminderCategory;

const PERSISTED_SKILL_RECOVERY_HINT: &str = "[Context has been compacted. The summary below replaced earlier history. If it contains Recovery resources, before any other tool call use SkillTool to reload each listed, non-preloaded skill by its exact canonical name. If a reload fails, use the failure guidance, including DiscoverSkillsTool when directed, or report that the skill cannot be recovered. Rules in the summary are hints; the reloaded body is authoritative. A newer explicit user instruction takes precedence.]";

#[test]
fn test_legacy_compact_context_chunks_preserve_unicode_and_escape_tags() {
    let text = format!(
        "[最近读取的文件: /a.rs]\n{}",
        "中文<&</system-reminder>".repeat(10_000)
    );
    let reminders =
        crate::compact_reminder::legacy_compact_reminders(&BaseMessage::human(text.as_str()));
    assert!(reminders.len() > 1);
    let mut restored = String::new();
    for reminder in reminders {
        reminder.validate().unwrap();
        assert_eq!(reminder.kind, "compact_file", "所有分块保持原类型");
        let wire = system_reminder::encode_legacy_system_reminder(&reminder.body).unwrap();
        let parsed = system_reminder::parse_system_reminders(&wire);
        assert_eq!(parsed.reminders.len(), 1, "正文标签不能逃逸 envelope");
        restored.push_str(&parsed.reminders[0].reminder.as_ref().unwrap().body);
    }
    assert_eq!(restored, text, "分块不能丢失或截断文件内容");
}

#[test]
fn test_legacy_compact_context_keeps_ordinary_messages() {
    for text in [
        "解释 [最近读取的文件: /a.rs]\n正文",
        "[最近读取的文件: ]\n正文",
        "[最近读取的文件: /a.rs\n正文",
        "<system-reminder>已包装</system-reminder>",
    ] {
        assert!(
            crate::compact_reminder::legacy_compact_reminders(&BaseMessage::human(text)).is_empty()
        );
    }
    assert!(
        crate::compact_reminder::legacy_compact_reminders(&BaseMessage::ai(
            "[最近读取的文件: /a.rs]\n正文"
        ))
        .is_empty()
    );
}

#[test]
fn test_legacy_compact_context_recognizes_skill_and_summary() {
    for (text, kind) in [
        (
            "[激活的 Skill 指令: /a/SKILL.md]\n正文".to_owned(),
            "compact_skill",
        ),
        (format!("{CONTINUATION_HINT}\n\n摘要"), "compact_summary"),
    ] {
        let reminders =
            crate::compact_reminder::legacy_compact_reminders(&BaseMessage::human(text.as_str()));
        assert_eq!(reminders.len(), 1);
        assert_eq!(reminders[0].category, ReminderCategory::Legacy);
        assert_eq!(reminders[0].body, text);
        assert_eq!(reminders[0].kind, kind);
    }
}

#[test]
fn test_legacy_compact_context_recognizes_current_and_legacy_summary_hints() {
    for hint in [
        CONTINUATION_HINT,
        PERSISTED_SKILL_RECOVERY_HINT,
        LEGACY_CONTINUATION_HINT,
    ] {
        let text = format!("{hint}\n\n摘要");
        let reminders =
            crate::compact_reminder::legacy_compact_reminders(&BaseMessage::human(text.as_str()));
        assert_eq!(reminders.len(), 1, "各代续接标记必须保持兼容识别");
        assert_eq!(reminders[0].kind, "compact_summary");
    }
}

#[test]
fn test_is_continuation_hint_requires_complete_first_line() {
    for hint in [
        CONTINUATION_HINT,
        PERSISTED_SKILL_RECOVERY_HINT,
        LEGACY_CONTINUATION_HINT,
    ] {
        assert!(compact::is_continuation_hint(hint));
        assert!(compact::is_continuation_hint(&format!("{hint}\n\n摘要")));
        assert!(compact::is_continuation_hint(&format!("  {hint}\n摘要")));
        assert!(!compact::is_continuation_hint(&format!("{hint} 额外文本")));
        assert!(!compact::is_continuation_hint(&format!("前缀 {hint}")));
    }
    assert!(!compact::is_continuation_hint("普通用户文本"));
}

#[test]
fn test_current_continuation_prioritizes_archived_skills_and_targeted_checks() {
    assert!(CONTINUATION_HINT.contains("before the next work that depends on it"));
    assert!(
        CONTINUATION_HINT.contains("active skill in Recovery resources whose body was archived")
    );
    assert!(CONTINUATION_HINT.contains("including preloads"));
    assert!(CONTINUATION_HINT.contains("Wait for needed results"));
    assert!(CONTINUATION_HINT.contains("Check state only if it can change the next action"));
    assert!(CONTINUATION_HINT.contains("working memory"));
    assert!(
        CONTINUATION_HINT.contains("continue from the current task and next action in the summary")
    );
    assert!(CONTINUATION_HINT.contains("instead of re-reading summarized files in bulk"));
    assert!(CONTINUATION_HINT.contains("minimal necessary slice (offset/limit)"));
    assert!(CONTINUATION_HINT.contains("edit or verify immediately"));
    assert!(CONTINUATION_HINT.contains("do not pre-read all files before acting"));
    assert!(CONTINUATION_HINT.contains("cumulative modified-files list"));
    assert!(CONTINUATION_HINT.contains("preserve it across later compactions"));
    assert!(CONTINUATION_HINT.contains(
        "cover every historical modification in the final answer, not just the latest round"
    ));
    assert!(CONTINUATION_HINT.contains("pending-edit verbatim snippets"));
    assert!(CONTINUATION_HINT.contains("edited directly without re-reading the whole file"));
}
