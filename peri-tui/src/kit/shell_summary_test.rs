use super::*;

fn chain(command: &str) -> String {
    display_for(command)
        .unwrap_or_else(|| panic!("命令应可解析: {command:?}"))
        .tool_chain
}

#[test]
fn strips_cd_and_reports_pipeline_tools() {
    assert_eq!(
        chain("cd /Users/mino/code/peri && grep -n \"^target\\|/target\" .gitignore | head -5"),
        "grep | head"
    );
}

#[test]
fn keeps_subcommand_for_multi_level_clis() {
    assert_eq!(chain("git -C repo status --short"), "git status");
    assert_eq!(chain("git --git-dir=.git status"), "git status");
    assert_eq!(chain("cargo +nightly test -p peri-tui"), "cargo test");
    assert_eq!(chain("cargo --manifest-path=Cargo.toml test"), "cargo test");
    assert_eq!(chain("npm --prefix web run build"), "npm run");
    assert_eq!(chain("kubectl -n prod get pods"), "kubectl get");
}

#[test]
fn drops_environment_assignments_and_wrappers() {
    assert_eq!(chain("FOO=bar cargo test -p x | tail"), "cargo test | tail");
    assert_eq!(chain("sudo -u root cargo test"), "cargo test");
    assert_eq!(chain("timeout -s KILL 30 cargo test"), "cargo test");
    assert_eq!(
        chain("TMPH=$(mktemp -d) && mkdir -p \"$TMPH/.peri\""),
        "mkdir"
    );
}

#[test]
fn does_not_split_inside_quotes_or_escapes() {
    assert_eq!(chain("echo \"a && b\" | cat"), "echo | cat");
    assert_eq!(
        chain("grep \"^target\\|/target\" .gitignore | head"),
        "grep | head"
    );
}

#[test]
fn command_substitution_inside_double_quotes_keeps_outer_quotes() {
    assert_eq!(
        chain("echo \"$(printf \"%s\" \"a|b\")\" | cat"),
        "echo | cat"
    );
    assert_eq!(
        chain("cd \"$(git rev-parse --show-toplevel)\" && cargo test | tail"),
        "cargo test | tail"
    );
    assert_eq!(chain("echo \"`printf a|b`\" | cat"), "echo | cat");
}

#[test]
fn stops_before_heredoc_body() {
    let display = display_for("cat <<'EOF'\nhello\nEOF").expect("heredoc 命令");
    assert_eq!(display.tool_chain, "cat");
    assert_eq!(display.command, "cat <<'EOF'\nhello\nEOF");
}

#[test]
fn follows_xargs_into_the_real_program() {
    assert_eq!(
        chain("find . -name '*.rs' -print0 | xargs -0 grep -n foo"),
        "find | xargs grep"
    );
}

#[test]
fn sequence_and_pipeline_connectors_are_distinct() {
    assert_eq!(
        chain("cargo build && cargo test | tail"),
        "cargo build ; cargo test | tail"
    );
}

#[test]
fn caps_visible_segments_and_keeps_last_count() {
    assert_eq!(chain("a && b && c && d && e"), "a ; b ; c ; d … +1");
}

#[test]
fn complex_control_flow_falls_back_to_first_line() {
    assert_eq!(
        chain("if [ -f x ]; then echo hi; fi"),
        "if [ -f x ]; then echo hi; fi"
    );
}

#[test]
fn command_without_tool_stage_falls_back() {
    assert_eq!(chain("cd /tmp"), "cd /tmp");
    assert_eq!(chain("source .env"), "source .env");
}

#[test]
fn unexpected_syntax_falls_back_without_dropping_the_command() {
    let display = display_for("grep \"unterminated").expect("命令仍应展示");
    assert_eq!(display.tool_chain, "grep \"unterminated");
    assert_eq!(display.command, "grep \"unterminated");
}

#[test]
fn empty_command_has_no_display() {
    assert!(display_for("   \n  ").is_none());
}

#[test]
fn full_command_is_preserved_verbatim() {
    let command = "cd /tmp && grep -n target Cargo.toml | head -5";
    let display = display_for(command).expect("命令");
    assert_eq!(display.tool_chain, "grep | head");
    assert_eq!(display.command, command);
}

#[test]
fn long_argv_falls_back_to_a_bounded_preview() {
    for count in [8_192, 32_768] {
        let command = format!("git diff -- {}", "path-000000.rs ".repeat(count));
        let display = display_for(&command).expect("长参数列表");
        let preview = &command[..MAX_COMMAND_BYTES];
        let label = &command[..MAX_FALLBACK_CHARS];
        assert_eq!(display.command, format!("{preview}…"));
        assert_eq!(display.tool_chain, format!("{label}…"));
    }
}

#[test]
fn only_complete_pipelines_are_summarized_at_the_byte_limit() {
    let arg = "x".repeat(MAX_COMMAND_BYTES - "echo  | cat".len());
    let exact = format!("echo {arg} | cat");
    assert_eq!(chain(&exact), "echo | cat");

    let crossing = format!("echo {arg}xxxx | cat");
    let display = display_for(&crossing).expect("管道跨越预览边界");
    assert!(display.command.ends_with("|…"));
    assert_eq!(display.tool_chain, fallback_label(&display.command));
}

#[test]
fn truncated_quoted_argument_keeps_utf8_intact() {
    let arg = "x".repeat(MAX_COMMAND_BYTES - "printf \"".len() - 1);
    let command = format!("printf \"{arg}界|cat\" | wc");
    let display = display_for(&command).expect("引号内 UTF-8 跨越预览边界");
    assert_eq!(display.command, format!("printf \"{arg}…"));
    assert_eq!(display.tool_chain, fallback_label(&display.command));
}

#[test]
fn truncated_multiline_command_marks_even_a_short_first_line() {
    let command = format!("cat <<'EOF'\n{}\nEOF", "x".repeat(MAX_COMMAND_BYTES));
    assert_eq!(chain(&command), "cat <<'EOF'…");
}
