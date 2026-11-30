//! limu 后端的行为测试：首批三类图型的帧内容、图型限制、窄列与空输入。

use super::{LimuRenderError, render_limu};

const FLOWCHART: &str = include_str!("testdata/flowchart.mmd");
const SEQUENCE: &str = include_str!("testdata/sequence.mmd");
const BLOCK: &str = include_str!("testdata/block_nested_anonymous.mmd");
const PIE: &str = include_str!("testdata/pie.mmd");

const SAMPLES: [(&str, &str); 3] = [
    ("flowchart", FLOWCHART),
    ("sequence", SEQUENCE),
    ("block", BLOCK),
];

fn frame(source: &str, width: u16) -> String {
    render_limu(source, width).unwrap_or_else(|error| panic!("{error}\n{source}"))
}

fn row_of(frame: &str, needle: &str) -> usize {
    frame
        .lines()
        .position(|line| line.contains(needle))
        .unwrap_or_else(|| panic!("{needle} 没有出现在帧里:\n{frame}"))
}

#[test]
fn flowchart_frame_keeps_nodes_groups_and_edge_labels() {
    let frame = frame(FLOWCHART, 80);
    for needle in [
        "Development",
        "Continuous Integration",
        "Deployment",
        "Write code",
        "Open pull request",
        "Build",
        "Run tests",
        "Tests pass?",
        "Deploy to staging",
        "Manual approval",
        "Deploy to production",
        "Yes",
        "No",
    ] {
        assert!(frame.contains(needle), "{needle} 丢失:\n{frame}");
    }
    // 分组边框、节点边框、实心箭头与纵向连线都要真正画出来。
    for glyph in ['╭', '╰', '│', '▼'] {
        assert!(frame.contains(glyph), "缺少 {glyph}:\n{frame}");
    }
}

#[test]
fn sequence_frame_keeps_participants_and_message_order() {
    let frame = frame(SEQUENCE, 80);
    // 80 列下 "Payment Service" 会折成两行，只核对两个词都在。
    for participant in ["Customer", "Web Shop", "Payment", "Service", "Bank"] {
        assert!(frame.contains(participant), "{participant} 丢失:\n{frame}");
    }
    // 80 列下部分标签会折行（"Create payment / request"），按首段定位顺序。
    let order = [
        "Place order",
        "Create payment",
        "Authorize card",
        "Authorization",
        "Payment confirmed",
        "Show receipt",
        "Payment failed",
        "Ask for another",
    ];
    let rows: Vec<usize> = order.iter().map(|needle| row_of(&frame, needle)).collect();
    assert!(
        rows.windows(2).all(|pair| pair[0] <= pair[1]),
        "消息顺序错乱 {rows:?}:\n{frame}"
    );
    for branch in ["Payment approved", "Payment declined"] {
        assert!(frame.contains(branch), "{branch} 丢失:\n{frame}");
    }
    // 返回消息用虚线，不能画成实线。
    assert!(frame.contains('╌'), "缺少虚线消息:\n{frame}");
}

#[test]
fn block_frame_keeps_labels_and_directed_edges() {
    let frame = frame(BLOCK, 80);
    for label in [
        "请求入口",
        "鉴权服务",
        "调度服务",
        "执行服务",
        "审计服务",
        "交付出口",
    ] {
        assert!(frame.contains(label), "{label} 丢失:\n{frame}");
    }
    for glyph in ['╭', '╰', '▶', '◀', '▼'] {
        assert!(frame.contains(glyph), "缺少 {glyph}:\n{frame}");
    }
}

#[test]
fn block_beta_source_renders() {
    let source =
        "block-beta\n  columns 3\n  a[\"前端\"] b[\"网关\"] c[\"服务\"]\n  a --> b\n  b --> c\n";
    let frame = frame(source, 80);
    for label in ["前端", "网关", "服务"] {
        assert!(frame.contains(label), "{label} 丢失:\n{frame}");
    }
    assert!(frame.contains('▶'), "缺少箭头:\n{frame}");
}

#[test]
fn unsupported_diagram_reports_its_kind() {
    let error = render_limu(PIE, 80).unwrap_err();
    assert_eq!(
        error,
        LimuRenderError::Unsupported {
            diagram: "pie".to_owned()
        }
    );
    assert!(error.to_string().contains("pie"), "{error}");
}

#[test]
fn ascii_unsupported_maps_to_the_same_variant() {
    let error = LimuRenderError::from(limu_ascii::Unsupported {
        diagram: "gantt".to_owned(),
    });
    assert_eq!(
        error,
        LimuRenderError::Unsupported {
            diagram: "gantt".to_owned()
        }
    );
}

#[test]
fn narrow_widths_render_without_panicking() {
    for width in [80u16, 40, 32, 30, 24] {
        for (name, source) in SAMPLES {
            let frame = render_limu(source, width)
                .unwrap_or_else(|error| panic!("{name} @ {width} 列失败: {error}"));
            assert!(!frame.trim().is_empty(), "{name} @ {width} 列是空帧");
        }
    }
}

#[test]
fn zero_width_means_no_limit() {
    let frame = render_limu(FLOWCHART, 0).expect("width 0 不设上限");
    assert!(!frame.trim().is_empty());
}

#[test]
fn empty_source_has_a_deterministic_error() {
    for source in ["", "   \n"] {
        match render_limu(source, 80) {
            Err(LimuRenderError::Source {
                code,
                message,
                line,
                column,
            }) => {
                assert_eq!(code, "unsupported-diagram", "输入 {source:?}");
                assert!(!message.is_empty(), "输入 {source:?}");
                assert_eq!((line, column), (0, 0), "输入 {source:?}");
            }
            other => panic!("输入 {source:?} 返回 {other:?}"),
        }
    }
}

#[test]
fn frontmatter_is_parsed_before_the_diagram_header() {
    let source = "---\ntitle: Orders\n---\nflowchart TD\n  A[\"下单\"] --> B[\"发货\"]\n";
    let frame = frame(source, 80);
    assert!(frame.contains("下单") && frame.contains("发货"), "{frame}");
}

#[test]
fn comment_only_input_is_not_drawn() {
    match render_limu("%% just a comment\n", 80) {
        Err(LimuRenderError::Source { code, .. }) => {
            assert_eq!(code, "unsupported-diagram");
        }
        other => panic!("仅注释的输入应有确定错误: {other:?}"),
    }
}
