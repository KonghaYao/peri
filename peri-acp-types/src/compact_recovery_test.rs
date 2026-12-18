use super::parse_skill_recovery_sections as parse;

#[test]
fn recovery_only_explicit_entries_count() {
    let s = parse(
        r#"## Recovery resources
- `SkillTool("workspace:Engineer")` (body archived)
- SkillTool("mcp__HOST__Brain")
* `alpha` — active in this session
- **SkillTool("/opt/My Skills/x/SKILL.md")** from user
- SkillTool("中文名")
- 数据集 应当回读
- Contract: do not edit
- plan the next step
- `README.md` is the last file
- Do not reload SkillTool("old")
- a failed example: SkillTool("demo")
- preloaded; do not reload anything
- note: reload the test fixture
### Relevant files
- `src/file.rs` read after approval
## Historical skills
- `beta`
- prior failure
- SkillTool("closed")
## Next steps
- SkillTool("not-an-order")
"#,
    );
    assert_eq!(
        s.active,
        [
            "workspace:Engineer",
            "mcp__HOST__Brain",
            "alpha",
            "/opt/My Skills/x/SKILL.md",
            "中文名"
        ]
    );
    assert_eq!(s.historical, ["beta", "closed"]);
}

#[test]
fn recovery_legacy_reload_is_anchored_and_not_negated() {
    assert_eq!(
        parse("Recovery: reload multitask before delegating").active,
        ["multitask"]
    );
    assert_eq!(parse("reload `alpha`").active, ["alpha"]);
    assert_eq!(parse("SkillTool(\"beta\")").active, ["beta"]);
    for note in [
        "do not reload foo",
        "preload abc",
        "a reload fails",
        "reload failed",
        "## Next steps\n- Example: SkillTool(\"demo\")",
        "## Recovery resources\n- SkillTool(\"partial\"",
        "## Recovery resources\n- `report.md` after release",
    ] {
        assert!(parse(note).active.is_empty(), "{note}");
    }
}

#[test]
fn examples_inside_fences_do_not_set_recovery_state() {
    let s = parse(
        r#"## Recovery resources
````md
## Historical skills
```
- SkillTool("example")
````
- SkillTool("active")
~~~text
- SkillTool("example-2")
~~~
"#,
    );
    assert_eq!(s.active, ["active"]);
    assert!(s.historical.is_empty());
}

#[test]
fn numbered_entries_and_explicit_call_lists_preserve_exact_names() {
    let s = parse(
        r#"## Recovery resources
1. `SkillTool("core")`, SkillTool("docs"), `SkillTool("core")`
2) SkillTool("qa:verifier") — don't copy SkillTool("example")
- SkillTool("departed") — explicitly ended; do not reload
- SkillTool("mode") — failed reload, still active
## Next steps
- SkillTool("other")
"#,
    );
    assert_eq!(s.active, ["core", "docs", "qa:verifier", "mode"]);
    assert_eq!(s.historical, ["departed"]);
    assert!(parse("## Next steps\n- SkillTool(\"demo\")")
        .active
        .is_empty());
}

#[test]
fn legacy_directives_round_trip_across_an_appended_inventory() {
    let s = parse(
        "Recovery: reload multitask, then continue\n\
        Recovery: reload `/opt/My Skills/x/SKILL.md`\n\
        ## Historical skills\n- `old`",
    );
    assert_eq!(s.active, ["multitask", "/opt/My Skills/x/SKILL.md"]);
    assert_eq!(s.historical, ["old"]);
}
