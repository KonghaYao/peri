use crate::{
    genui::{library, render},
    markdown::GenUiSegment,
};

fn draw(source: &str, width: usize) -> Vec<String> {
    let segment = GenUiSegment::parse(source.into(), false, library::library().unwrap());
    assert!(
        segment.parsed.errors.is_empty(),
        "{:?}",
        segment.parsed.errors
    );
    let output = render(&segment, width, &peri_theme::builtin::dark_theme(), None);
    assert!(output.lines.iter().all(|l| l.width() <= width));
    output.lines.iter().map(ToString::to_string).collect()
}

#[test]
fn identical_samples_share_a_column_and_scale_across_series_and_pages() {
    let source = r#"root = Trends([{label:"网关",values:[0,50,100,0,40,60,80,50]},{label:"db",values:[48,50,52,49,40,50,55,49]}],"p95 ms")"#;
    for width in [1, 8, 14, 18, 40, 90] {
        let rows = draw(source, width);
        let text = rows.concat();
        assert_eq!(
            text.matches(['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'])
                .count(),
            16,
            "{text}"
        );
        assert_eq!(text.matches('█').count(), 1);
        assert!(text.contains("50") && text.contains("49"));
        if width >= 18 {
            let glyphs = |i: usize| {
                rows[i]
                    .split_whitespace()
                    .nth(1)
                    .unwrap()
                    .chars()
                    .collect::<Vec<_>>()
            };
            assert_eq!(glyphs(1)[1], glyphs(2)[1]);
            assert_eq!(glyphs(1)[4], glyphs(2)[4]);
        }
    }
}

#[test]
fn unequal_lengths_do_not_imply_interpolated_samples() {
    let source = r#"root = Trends([{label:"A",values:[1,2]},{label:"B",values:[1,2,3]}])"#;
    assert!(draw(source, 80).concat().contains("equal sample counts"));
}
