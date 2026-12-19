//! Tests for loader_theme

use std::collections::HashMap;

use ratatui::style::Color;

use super::ThemeLoadError;
use super::resolve;
use super::source::ThemeSources;

fn parse_theme_json(json: &str) -> Result<crate::theme::ThemeDefinition, ThemeLoadError> {
    ThemeSources::new(None).parse_document(json)
}
use crate::bridge::ThemeDefinitionExt;

#[test]
fn test_parse_hex() {
    assert_eq!(
        resolve::parse_hex_color("#FFFFFF").unwrap(),
        Color::Rgb(255, 255, 255)
    );
    assert_eq!(
        resolve::parse_hex_color("#000000").unwrap(),
        Color::Rgb(0, 0, 0)
    );
    assert_eq!(
        resolve::parse_hex_color("#4EBA65").unwrap(),
        Color::Rgb(78, 186, 101)
    );
    // #RGB 简写
    assert_eq!(
        resolve::parse_hex_color("#FFF").unwrap(),
        Color::Rgb(255, 255, 255)
    );
    assert_eq!(
        resolve::parse_hex_color("#000").unwrap(),
        Color::Rgb(0, 0, 0)
    );
}

#[test]
fn test_parse_hex_invalid() {
    assert!(resolve::parse_hex_color("").is_err());
    assert!(resolve::parse_hex_color("not-a-color").is_err());
}

#[test]
fn test_unicode_hex_returns_error_without_panicking() {
    for invalid in ["#0é000", "#é0000", "#é0", "#中", "#12345é", "#GGG"] {
        assert!(matches!(
            resolve::parse_hex_color(invalid),
            Err(ThemeLoadError::InvalidColor(_))
        ));
    }
    assert_eq!(
        resolve::parse_hex_color("  #aBc  ").unwrap(),
        Color::Rgb(170, 187, 204)
    );
}

#[test]
fn test_shared_reference_chain_is_not_a_cycle_in_any_iteration_order() {
    let mut flat: HashMap<String, String> = ["a", "b", "c", "d"]
        .into_iter()
        .map(|key| (key.to_string(), "#123456".to_string()))
        .collect();
    // 不改变键集合，按实际遍历顺序构造链，避免回归测试依赖 HashMap 随机种子。
    // 第一次解析 roots[0] 后，第二次链 roots[1] → roots[2] → roots[0]
    // 必须能再次访问 roots[0]；全局 visited 会误报循环。
    let roots: Vec<_> = flat.keys().cloned().collect();
    flat.insert(roots[0].clone(), format!("${}", roots[3]));
    flat.insert(roots[1].clone(), format!("${}", roots[2]));
    flat.insert(roots[2].clone(), format!("${}", roots[0]));
    let resolved = resolve::resolve_refs(&flat, 0).unwrap();
    assert_eq!(resolved.len(), 4);
    assert!(resolved.values().all(|value| value == "#123456"));
}

#[test]
fn test_case_insensitive_references_track_actual_keys() {
    let flat = HashMap::from([
        ("First".to_string(), "$SECOND".to_string()),
        ("Second".to_string(), "#abc".to_string()),
    ]);
    assert_eq!(resolve::resolve_refs(&flat, 0).unwrap()["First"], "#abc");
    let cycle = HashMap::from([
        ("First".to_string(), "$SECOND".to_string()),
        ("Second".to_string(), "$FIRST".to_string()),
    ]);
    assert!(matches!(
        resolve::resolve_refs(&cycle, 0),
        Err(ThemeLoadError::CircularRef(_))
    ));
    assert!(matches!(
        resolve::resolve_refs(
            &HashMap::from([("a".to_string(), "$missing".to_string())]),
            0
        ),
        Err(ThemeLoadError::UnresolvedRef(_))
    ));
}

#[test]
fn test_ten_reference_edges_are_allowed_but_eleven_are_not() {
    let mut flat: HashMap<_, _> = (0..10)
        .map(|index| (format!("k{index}"), format!("$k{}", index + 1)))
        .collect();
    flat.insert("k10".to_string(), "#abc".to_string());
    assert_eq!(resolve::resolve_refs(&flat, 0).unwrap()["k0"], "#abc");
    flat.insert("extra".to_string(), "$k0".to_string());
    assert!(matches!(
        resolve::resolve_refs(&flat, 0),
        Err(ThemeLoadError::CircularRef(_))
    ));
}

#[test]
fn test_builtin_json_and_rust_definitions_match_every_token() {
    for (json, builtin) in [
        (
            include_str!("../themes/dark.json"),
            crate::builtin::dark_theme(),
        ),
        (
            include_str!("../themes/light.json"),
            crate::builtin::light_theme(),
        ),
    ] {
        assert_eq!(parse_theme_json(json).unwrap(), builtin);
    }
}

#[test]
fn test_resolve_refs_simple() {
    let mut flat = HashMap::new();
    flat.insert("palette.base.bg".to_string(), "$other.bg".to_string());
    flat.insert("other.bg".to_string(), "#000000".to_string());

    let resolved = resolve::resolve_refs(&flat, 0).unwrap();
    assert_eq!(resolved.get("palette.base.bg").unwrap(), "#000000");
    assert_eq!(resolved.get("other.bg").unwrap(), "#000000");
}

#[test]
fn test_resolve_refs_chain() {
    let mut flat = HashMap::new();
    flat.insert("a".to_string(), "$b".to_string());
    flat.insert("b".to_string(), "$c".to_string());
    flat.insert("c".to_string(), "#FFFFFF".to_string());

    let resolved = resolve::resolve_refs(&flat, 0).unwrap();
    assert_eq!(resolved.get("a").unwrap(), "#FFFFFF");
}

#[test]
fn test_resolve_refs_circular() {
    let mut flat = HashMap::new();
    flat.insert("a".to_string(), "$b".to_string());
    flat.insert("b".to_string(), "$a".to_string());

    let result = resolve::resolve_refs(&flat, 0);
    assert!(result.is_err());
    assert!(matches!(
        result.unwrap_err(),
        ThemeLoadError::CircularRef(_)
    ));
}

#[test]
fn test_resolve_refs_max_depth() {
    let mut flat = HashMap::new();
    for i in 0..12 {
        let key = format!("k{i}");
        let next = format!("$k{}", i + 1);
        flat.insert(key, next);
    }
    flat.insert("k12".to_string(), "#000000".to_string());

    let result = resolve::resolve_refs(&flat, 0);
    assert!(result.is_err());
}

// ── 消息流语义键（spec §4 表）：缺省兼容 + 默认值 ─────────────────────────

/// 从内置 JSON 删除消息流新语义键，模拟旧版主题。
fn json_without_new_keys(json: &str) -> serde_json::Value {
    let mut value: serde_json::Value = serde_json::from_str(json).unwrap();
    let semantic = value["semantic"].as_object_mut().unwrap();
    semantic.remove("accents");
    semantic.remove("syntax");
    semantic["text"]
        .as_object_mut()
        .expect("semantic.text is object")
        .remove("secondary");
    semantic["surface"]
        .as_object_mut()
        .expect("semantic.surface is object")
        .remove("raised");
    semantic["surface"]
        .as_object_mut()
        .expect("semantic.surface is object")
        .remove("sunken");
    value
}

#[test]
fn test_old_theme_json_without_new_keys_still_loads() {
    // 旧版用户主题（无 accents/syntax/secondary/raised/sunken 键）必须可加载，
    // 新字段回退内置 dark 默认值，旧字段值不受影响。
    let old_json = json_without_new_keys(include_str!("../themes/dark.json")).to_string();
    let theme = parse_theme_json(&old_json).expect("旧 JSON 无新键仍应可加载");

    let s = theme.semantic;
    // 新字段全部回退 §4 表 dark 默认值
    assert_eq!(
        s.accents.primary,
        Color::Rgb(215, 119, 87),
        "primary 与旧 accent 同值"
    );
    assert_eq!(s.accents.user, Color::Rgb(122, 162, 247));
    assert_eq!(s.accents.assistant, Color::Rgb(187, 154, 247));
    assert_eq!(s.accents.reasoning, Color::Rgb(84, 92, 126));
    assert_eq!(s.accents.tool, Color::Rgb(115, 122, 162));
    assert_eq!(s.syntax.command, Color::Rgb(224, 175, 104));
    assert_eq!(s.syntax.path, Color::Rgb(255, 158, 100));
    assert_eq!(s.text.secondary, Color::Rgb(169, 177, 214));
    assert_eq!(s.surface.raised, Color::Rgb(41, 46, 66));
    assert_eq!(s.surface.sunken, Color::Rgb(26, 27, 38));
    // 旧字段值保持不变
    assert_eq!(s.accent, Color::Rgb(215, 119, 87));
    assert_eq!(s.text.primary, Color::Rgb(255, 255, 255));
    assert_eq!(s.status.success, Color::Rgb(78, 186, 101));
    assert_eq!(s.surface.default, Color::Rgb(0, 0, 0));
}

#[test]
fn test_dark_theme_defaults_match_spec_table() {
    // §4 表逐项断言（dark：Tokyo Night 方向）
    let s = crate::builtin::dark_theme().semantic;

    // 消息流角色强调色
    assert_eq!(
        s.accents.primary, s.accent,
        "accents.primary 与旧 accent 同值同源"
    );
    assert_eq!(s.accents.user, Color::Rgb(122, 162, 247)); // #7AA2F7
    assert_eq!(s.accents.assistant, Color::Rgb(187, 154, 247)); // #BB9AF7
    assert_eq!(s.accents.reasoning, Color::Rgb(84, 92, 126)); // #545C7E
    assert_eq!(s.accents.tool, Color::Rgb(115, 122, 162)); // #737AA2
    // 文字层级
    assert_eq!(s.text.secondary, Color::Rgb(169, 177, 214)); // #A9B1D6
    // 表面
    assert_eq!(s.surface.raised, Color::Rgb(41, 46, 66)); // #292E42
    assert_eq!(s.surface.sunken, Color::Rgb(26, 27, 38)); // #1A1B26
    // 语法语义
    assert_eq!(s.syntax.command, Color::Rgb(224, 175, 104)); // #E0AF68
    assert_eq!(s.syntax.path, Color::Rgb(255, 158, 100)); // #FF9E64
    // 状态（running 按 §4 表更新为 #7DCFFF）
    assert_eq!(s.status.running, Color::Rgb(125, 207, 255)); // #7DCFFF
    assert_eq!(s.status.success, Color::Rgb(78, 186, 101)); // #4EBA65
    assert_eq!(s.status.error, Color::Rgb(255, 107, 128)); // #FF6B80
}

#[test]
fn test_dark_json_loads_new_keys() {
    // 内置 dark.json 携带新键 → 解析后新键值 = JSON 值（非回退）。
    // 注意：不用 load_theme——用户目录 ~/.peri/themes/peri-dark.json 若存在会
    // 优先加载（loader 既有行为），测试必须直测内置 JSON。
    let json_str = include_str!("../themes/dark.json");
    let theme = parse_theme_json(json_str).expect("dark.json parses");
    let s = theme.semantic;
    assert_eq!(s.accents.user, Color::Rgb(122, 162, 247));
    assert_eq!(
        s.accents.primary, s.accent,
        "JSON 中 accents.primary 引用 $semantic.accent"
    );
    assert_eq!(s.syntax.command, Color::Rgb(224, 175, 104));
    assert_eq!(s.text.secondary, Color::Rgb(169, 177, 214));
    assert_eq!(s.surface.raised, Color::Rgb(41, 46, 66));
    assert_eq!(s.surface.sunken, Color::Rgb(26, 27, 38));
    assert_eq!(s.status.running, Color::Rgb(125, 207, 255));
}

#[test]
fn test_light_theme_new_keys_are_readable_equivalents() {
    let s = crate::builtin::light_theme().semantic;
    // light 可读等值：非 Reset、非黑（浅底可读）
    for c in [
        s.accents.user,
        s.accents.assistant,
        s.accents.reasoning,
        s.accents.tool,
        s.text.secondary,
        s.surface.raised,
        s.surface.sunken,
        s.syntax.command,
        s.syntax.path,
        s.status.running,
    ] {
        assert_ne!(c, Color::Reset, "light 新语义键不得为 Reset");
    }
    assert_eq!(s.accents.primary, s.accent);
    assert_eq!(s.status.running, Color::Rgb(30, 136, 200)); // #1E88C8
}

#[test]
fn test_to_peri_colors_maps_new_semantic_fields() {
    // bridge 映射：to_peri_colors 覆盖全部新语义键；to_palette 未扩展（Palette 冻结）
    let theme = crate::builtin::dark_theme();
    let pc = theme.to_peri_colors();
    let s = theme.semantic;
    assert_eq!(pc.accent_user, s.accents.user);
    assert_eq!(pc.accent_assistant, s.accents.assistant);
    assert_eq!(pc.accent_reasoning, s.accents.reasoning);
    assert_eq!(pc.accent_tool, s.accents.tool);
    assert_eq!(pc.text_secondary, s.text.secondary);
    assert_eq!(pc.syntax_command, s.syntax.command);
    assert_eq!(pc.syntax_path, s.syntax.path);
    assert_eq!(pc.surface_raised, s.surface.raised);
    assert_eq!(pc.surface_sunken, s.surface.sunken);
    assert_eq!(pc.status_running, s.status.running);
}

#[test]
fn test_peri_colors_default_all_reset() {
    // 新字段的 Default 必须为 Reset（与既有字段一致）
    let pc = crate::peri_colors::PeriColors::default();
    assert_eq!(pc.accent_user, Color::Reset);
    assert_eq!(pc.accent_assistant, Color::Reset);
    assert_eq!(pc.accent_reasoning, Color::Reset);
    assert_eq!(pc.accent_tool, Color::Reset);
    assert_eq!(pc.text_secondary, Color::Reset);
    assert_eq!(pc.syntax_command, Color::Reset);
    assert_eq!(pc.syntax_path, Color::Reset);
    assert_eq!(pc.surface_raised, Color::Reset);
    assert_eq!(pc.surface_sunken, Color::Reset);
}

#[test]
fn old_light_theme_uses_light_defaults_and_keeps_explicit_values() {
    let mut json = json_without_new_keys(include_str!("../themes/light.json"));
    let semantic = json["semantic"].as_object_mut().unwrap();
    for key in ["model_accent", "effort", "token_context"] {
        semantic.remove(key);
    }
    json["semantic"]["accent"] = serde_json::json!("#102030");
    json["component"]["input"]["session_title_palette"] = serde_json::json!(["#abc", "invalid"]);

    let actual = parse_theme_json(&json.to_string()).unwrap();
    let expected = crate::builtin::light_theme();
    let s = actual.semantic;
    assert_eq!(s.accents.primary, Color::Rgb(16, 32, 48));
    assert_eq!(s.accents.user, expected.semantic.accents.user);
    assert_eq!(s.text.secondary, expected.semantic.text.secondary);
    assert_eq!(s.surface, expected.semantic.surface);
    assert_eq!(s.syntax, expected.semantic.syntax);
    assert_eq!(s.model_accent, expected.semantic.model_accent);
    assert_eq!(s.effort, expected.semantic.effort);
    assert_eq!(s.token_context, expected.semantic.token_context);
    let mut palette = expected.component.input.session_title_palette;
    palette[0] = Color::Rgb(170, 187, 204);
    assert_eq!(actual.component.input.session_title_palette, palette);
}

#[test]
fn both_builtin_parents_propagate_semantic_overrides_unless_a_component_opts_out() {
    for base in ["dark", "light"] {
        let json = serde_json::json!({
            "extends": base,
            "semantic.text.primary": "#123456",
            "semantic.text.muted": "#654321",
            "semantic.accent": "#456789",
            "semantic.selected_fg": "#abcdef",
            "semantic.status.success": "#223344",
            "semantic.surface.popup": "#334455",
            "component.popup.selected_fg": "#556677"
        });
        let theme = parse_theme_json(&json.to_string()).unwrap();
        let s = theme.semantic;
        let c = theme.component;
        assert_eq!(c.panel.title, s.text.primary);
        assert_eq!(c.panel.row_selected, Color::Rgb(171, 205, 239));
        assert_eq!(c.popup.selected_fg, Color::Rgb(85, 102, 119));
        assert_eq!(c.popup.action_primary, s.accent);
        assert_eq!(c.popup.bg, s.surface.popup);
        assert_eq!(c.input.cursor_bg, s.text.primary);
        assert_eq!(c.input.placeholder, s.text.muted);
        assert_eq!(c.scrollbar.thumb, s.text.muted);
        assert_eq!(c.message.tool_indicator, s.status.success);
        assert_eq!(c.statusbar.resource_good, s.status.success);
    }
}

// 验证最终前景/底色组合，不能仅靠断言两个 RGB 值不相等。
fn luminance(color: Color) -> f64 {
    let Color::Rgb(r, g, b) = color else {
        panic!("expected an RGB token, got {color:?}");
    };
    let linear = |channel| {
        let c = f64::from(channel) / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
}

#[test]
fn builtin_selection_and_action_labels_have_readable_contrast() {
    for theme in [crate::builtin::dark_theme(), crate::builtin::light_theme()] {
        let s = theme.semantic;
        let c = theme.component;
        assert_eq!(s.selected_fg, c.panel.row_selected);
        assert_eq!(s.selected_fg, c.popup.selected_fg);
        for (fg, bg) in [
            (c.panel.row_selected, s.surface.default),
            (c.popup.selected_fg, c.popup.bg),
            (s.selected_fg, s.surface.selection),
            (c.popup.action_primary, c.popup.bg),
            (s.accent, s.surface.default),
            (s.status.success, s.surface.default),
            (s.status.warning, s.surface.default),
            (s.status.error, s.surface.default),
        ] {
            let (a, b) = (luminance(fg), luminance(bg));
            let ratio = (a.max(b) + 0.05) / (a.min(b) + 0.05);
            assert!(ratio >= 4.5, "{} {fg:?} on {bg:?}: {ratio}", theme.name);
        }
    }
}
