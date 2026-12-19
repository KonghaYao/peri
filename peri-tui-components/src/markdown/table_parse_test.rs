use super::Color;
use super::MarkdownSegment;
use super::Palette;

const TEST_BASE_FG: Color = Color::White;

/// 辅助：验证表格 header + data rows 在渲染后的 lines 中都可见。
fn assert_table_contains(md: &str, width: usize, headers: &[&str], rows: &[&[&str]], label: &str) {
    use ratatui_kit::components::TableTheme;

    let segments = super::parse_markdown(md, width, Palette::default(), TEST_BASE_FG);
    let table_data = segments
        .iter()
        .find_map(|s| match s {
            MarkdownSegment::Table(d) => Some(d),
            _ => None,
        })
        .unwrap_or_else(|| panic!("[{label}] 应解析出 Table segment"));

    let expected_header_count = headers.len();
    let expected_row_count = rows.len();
    assert_eq!(
        table_data.headers.len(),
        expected_header_count,
        "[{label}] 表头应有 {expected_header_count} 列，实际 {}",
        table_data.headers.len()
    );
    assert_eq!(
        table_data.rows.len(),
        expected_row_count,
        "[{label}] 应有 {expected_row_count} 行数据，实际 {}",
        table_data.rows.len()
    );

    let theme = TableTheme::from_palette(&Palette::default());
    let lines = super::table_data_to_lines(table_data, &theme, width);

    let all_text: String = lines
        .iter()
        .flat_map(|l| l.spans.iter().map(|s| s.content.as_ref()))
        .collect();

    // 验证每个表头
    for h in headers {
        assert!(
            all_text.contains(h),
            "[{label}] 应包含表头 '{h}'，实际文本:\n{all_text}"
        );
    }
    // 验证每个数据单元格
    {
        let iteration_items = rows.iter().enumerate();
        for (ri, row) in iteration_items {
            for cell in *row {
                assert!(
                    all_text.contains(cell),
                    "[{label}] 应包含数据行{ri}单元格 '{cell}'，实际文本:\n{all_text}"
                );
            }
        }
    }
    // 验证至少渲染了足够行数（顶边框 + 表头行 + 分隔行 + N行数据 + 底边框）
    let min_expected_lines =
        2 /* top+bottom border */ + 1 /* header */ + 1 /* separator */+ rows.len();
    assert!(
        lines.len() >= min_expected_lines,
        "[{label}] 渲染行数 {} 少于预期最小值 {min_expected_lines}",
        lines.len()
    );
}

#[test]
fn test_table_1_simple_cjk() {
    // 1️⃣ 简单中文表
    assert_table_contains(
        "| 列A | 列B |\n|------|------|\n| 值1 | 值2 |\n| 数据 | 表格 |\n",
        80,
        &["列A", "列B"],
        &[&["值1", "值2"], &["数据", "表格"]],
        "1-simple-cjk",
    );
}

#[test]
fn test_table_2_long_cjk_content() {
    // 2️⃣ 长中文内容
    assert_table_contains(
        "| 文件名 | 说明 |\n|--------|------|\n| 这是一个很长的中文文件名示例 | 核心改动——修改了表格渲染管线 |\n",
        80,
        &["文件名", "说明"],
        &[&[
            "这是一个很长的中文文件名示例",
            "核心改动——修改了表格渲染管线",
        ]],
        "2-long-cjk",
    );
}

#[test]
fn test_table_3_mixed_cjk_ascii() {
    // 3️⃣ 中英混合
    assert_table_contains(
        "| File Path | 改动类型 |\n|-----------|----------|\n| table.rs | 修改核心逻辑 |\n| types.rs | 新增数据结构 |\n",
        80,
        &["File Path", "改动类型"],
        &[&["table.rs", "修改核心逻辑"], &["types.rs", "新增数据结构"]],
        "3-mixed-cjk-ascii",
    );
}

#[test]
fn test_table_4_inline_code_in_cells() {
    // 4️⃣ 单元格含行内代码
    assert_table_contains(
        "| 函数 | 说明 |\n|------|------|\n| `foo()` | 执行某某操作 |\n| `bar()` | 另一操作 |\n",
        80,
        &["函数", "说明"],
        &[&["foo", "执行某某操作"], &["bar", "另一操作"]],
        "4-inline-code",
    );
}

#[test]
fn test_table_5_narrow_width() {
    // 5️⃣ 窄宽度（40列）
    assert_table_contains(
        "| 列A | 列B |\n|------|------|\n| 值1 | 值2 |\n",
        40,
        &["列A", "列B"],
        &[&["值1", "值2"]],
        "5-narrow-40",
    );
}

#[test]
fn test_table_6_three_columns() {
    // 6️⃣ 三列中英表
    assert_table_contains(
        "| 模块 | 状态 | 备注 |\n|------|------|------|\n| peri-tui | 已完成 | 主要前端 |\n| peri-agent | 进行中 | 核心引擎 |\n| peri-acp | 已完成 | 协议层 |\n",
        80,
        &["模块", "状态", "备注"],
        &[
            &["peri-tui", "已完成", "主要前端"],
            &["peri-agent", "进行中", "核心引擎"],
            &["peri-acp", "已完成", "协议层"],
        ],
        "6-three-cols",
    );
}

#[test]
fn test_table_7_many_rows() {
    // 7️⃣ 多行数据
    assert_table_contains(
        "| # | 项目 |\n|---|------|\n| 1 | 第一项 |\n| 2 | 第二项 |\n| 3 | 第三项 |\n| 4 | 第四项 |\n| 5 | 第五项 |\n",
        80,
        &["#", "项目"],
        &[
            &["1", "第一项"],
            &["2", "第二项"],
            &["3", "第三项"],
            &["4", "第四项"],
            &["5", "第五项"],
        ],
        "7-many-rows",
    );
}

#[test]
fn test_table_8_typical_agent_output() {
    // 8️⃣ 类 agent 输出格式
    assert_table_contains(
        "| 文件 | 改动类型 | 说明 |\n|------|----------|------|\n| `peri-tui/src/kit/markdown/table.rs` | 修改 | 核心渲染逻辑 |\n| `peri-tui/src/kit/markdown/types.rs` | 可能修改 | 新增字段 |\n",
        80,
        &["文件", "改动类型", "说明"],
        &[
            &["peri-tui", "修改", "核心渲染逻辑"],
            &["peri-tui", "可能修改", "新增字段"],
        ],
        "8-agent-output",
    );
}

use ratatui_kit::components::ComponentTheme as _;

#[test]
fn themed_table_wrapper_renders_with_theme_palette() {
    use peri_theme::bridge::ThemeDefinitionExt;
    use ratatui_kit::components::{ComponentTheme, TableTheme};

    let segments = super::parse_markdown(
        "| name | value |\n|---|---|\n| a | 2 |",
        30,
        Palette::default(),
        TEST_BASE_FG,
    );
    let data = segments
        .iter()
        .find_map(|segment| match segment {
            MarkdownSegment::Table(data) => Some(data),
            _ => None,
        })
        .expect("table segment");

    let theme = peri_theme::builtin::dark_theme();
    let lines = super::table_data_to_lines_with_theme(data, 30, &theme);
    let plain =
        super::table_data_to_lines(data, &TableTheme::from_palette(&theme.to_palette()), 30);
    assert_eq!(lines, plain);
    assert!(!lines.is_empty());
    let text: String = lines
        .iter()
        .flat_map(|line| line.spans.iter().map(|span| span.content.as_ref()))
        .collect();
    assert!(text.contains("name"));
    assert!(text.contains('2'));
}

#[test]
fn test_long_table_emits_one_line_per_row_without_full_table_buffer() {
    use ratatui_kit::components::{ComponentTheme, TableTheme};

    // 长表逐行渲染：输出行数 = 顶边框 + 表头 + 表头分隔 + 数据行 + 行间分隔 + 底边框。
    // 大表不再分配「行数 × 列宽」的整表缓冲区，行数统计必须保持不变。
    let rows = 2_000usize;
    let mut md = String::from("| # | 状态 |\n|---|---|\n");
    for i in 0..rows {
        md.push_str(&format!("| {i} | OK |\n"));
    }
    let segments = super::parse_markdown(&md, 60, Palette::default(), TEST_BASE_FG);
    let data = segments
        .iter()
        .find_map(|segment| match segment {
            MarkdownSegment::Table(data) => Some(data),
            _ => None,
        })
        .expect("long table segment");
    let theme = TableTheme::from_palette(&Palette::default());
    let lines = super::table_data_to_lines(data, &theme, 60);
    assert_eq!(lines.len(), rows * 2 + 3, "top/header/sep/rows/sep/bottom");

    let text = |line: &ratatui::text::Line<'static>| -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    };
    assert!(text(&lines[0]).starts_with('┌') && text(&lines[0]).ends_with('┐'));
    assert!(
        text(&lines[lines.len() - 1]).starts_with('└')
            && text(&lines[lines.len() - 1]).ends_with('┘')
    );
    assert!(text(&lines[3]).contains("0"));
    assert!(text(&lines[lines.len() - 2]).contains(&(rows - 1).to_string()));
}

/// 渲染表格并返回每行的纯文本。
///
/// 同时断言：内容行（表头/数据行）不得出现残留的横线字形。逐行渲染复用同一个
/// 行缓冲，窄列放不下宽字符时 `render_cell_line` 提前返回；若不复位，上一行
/// 边框或分隔线的 `─` 会留在该单元格里，显示为 `│ ─ │`。
fn render_table_text(md: &str, width: usize) -> Vec<String> {
    use ratatui_kit::components::{ComponentTheme, TableTheme};

    let segments = super::parse_markdown(md, width, Palette::default(), TEST_BASE_FG);
    let data = segments
        .iter()
        .find_map(|segment| match segment {
            MarkdownSegment::Table(data) => Some(data),
            _ => None,
        })
        .expect("应解析出 Table segment");
    let theme = TableTheme::from_palette(&Palette::default());
    let rendered: Vec<String> = super::table_data_to_lines(data, &theme, width)
        .iter()
        .map(|line| {
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect()
        })
        .collect();

    for (i, line) in rendered.iter().enumerate() {
        let is_rule = line.starts_with('┌') || line.starts_with('├') || line.starts_with('└');
        if !is_rule {
            assert!(
                !line.contains('─'),
                "第 {i} 行单元格残留上一行字形: {line:?}"
            );
        }
    }
    rendered
}

#[test]
fn test_narrow_cells_with_cjk_clear_row_buffer_8_cols_width_40() {
    // 8 列 CJK 表在 40 宽下兜底缩放把每列压到 1，双宽字符放不进单元格。
    // 旧实现整表 Buffer 的空白单元格在这里必须是空格，而不是上一行的边框。
    let mut md = String::from("|");
    for i in 0..8 {
        md.push_str(&format!(" 列{i} |"));
    }
    md.push_str("\n|");
    for _ in 0..8 {
        md.push_str("---|");
    }
    md.push('\n');
    for row in 0..2 {
        md.push('|');
        for _ in 0..8 {
            md.push_str(&format!(" 列{row} |"));
        }
        md.push('\n');
    }

    let rendered = render_table_text(&md, 40);
    // 尾部空格是单行行缓冲宽 40 的未写列。
    assert_eq!(
        rendered,
        vec![
            "┌───┬───┬───┬───┬───┬───┬───┬───┐       ",
            "│   │   │   │   │   │   │   │   │       ",
            "│ 0 │ 1 │ 2 │ 3 │ 4 │ 5 │ 6 │ 7 │       ",
            "├───┼───┼───┼───┼───┼───┼───┼───┤       ",
            "│   │   │   │   │   │   │   │   │       ",
            "│ 0 │ 0 │ 0 │ 0 │ 0 │ 0 │ 0 │ 0 │       ",
            "├───┼───┼───┼───┼───┼───┼───┼───┤       ",
            "│   │   │   │   │   │   │   │   │       ",
            "│ 1 │ 1 │ 1 │ 1 │ 1 │ 1 │ 1 │ 1 │       ",
            "└───┴───┴───┴───┴───┴───┴───┴───┘       ",
        ]
    );
}

#[test]
fn test_narrow_cells_with_cjk_clear_row_buffer_4_cols_width_17() {
    // 4 列 CJK 表在 17 宽下同样把列宽压到 1；表头首行与数据行首行都必须为空。
    let md = concat!(
        "| 列A | 列B | 列C | 列D |\n",
        "|---|---|---|---|\n",
        "| 列1 | 列2 | 列3 | 列4 |\n",
        "| 值1 | 值2 | 值3 | 值4 |\n",
    );

    let rendered = render_table_text(md, 17);
    assert_eq!(
        rendered,
        vec![
            "┌───┬───┬───┬───┐",
            "│   │   │   │   │",
            "│ A │ B │ C │ D │",
            "├───┼───┼───┼───┤",
            "│   │   │   │   │",
            "│ 1 │ 2 │ 3 │ 4 │",
            "├───┼───┼───┼───┤",
            "│   │   │   │   │",
            "│ 1 │ 2 │ 3 │ 4 │",
            "└───┴───┴───┴───┘",
        ]
    );
}

#[test]
fn narrow_headers_keep_parenthesized_units_whole() {
    use ratatui_kit::components::TableTheme;

    for (p95, memory) in [("（ms）", "（MiB）"), ("(ms)", "(MiB)")] {
        let md = format!(
            "| 方案 | **p95**{p95} | 峰值内存 {memory} |\n|---|---:|---:|\n| 缓存 | 103 | 338 |\n"
        );
        for width in [28, 34, 80] {
            let segments = super::parse_markdown(&md, width, Palette::default(), TEST_BASE_FG);
            let MarkdownSegment::Table(data) = &segments[0] else {
                panic!("missing table")
            };
            let theme = TableTheme::from_palette(&Palette::default());
            let lines = super::table_data_to_lines(data, &theme, width);
            let rows: Vec<_> = lines.iter().map(ToString::to_string).collect();
            assert!(rows.iter().any(|s| s.contains(p95)), "{rows:?}");
            assert!(rows.iter().any(|s| s.contains(memory)), "{rows:?}");
            assert!(
                rows.iter().any(|s| s.contains("103") && s.contains("338")),
                "{rows:?}"
            );
            if width == 80 {
                assert!(rows[1].contains(p95) && rows[1].contains(memory));
            }
        }
    }
}
