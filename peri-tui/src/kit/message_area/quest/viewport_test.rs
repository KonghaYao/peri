use super::*;
use std::collections::HashSet;

fn row(id: &str, label: impl Into<String>) -> Row {
    Row {
        line: Arc::new(Line::from(label.into())),
        owner: (!id.is_empty()).then(|| id.to_owned()),
        ..Row::default()
    }
}

fn title(id: &str) -> Row {
    Row {
        hits: vec![
            (0, 4, Action::Fold(id.into())),
            (5, 8, Action::Star(id.into())),
            (9, 16, Action::Archive(id.into())),
        ],
        ..row(id, format!("{id}   *   archive"))
    }
}

fn quest(id: &str, count: usize) -> Vec<Row> {
    let mut rows = vec![title(id)];
    rows.extend((1..=count).map(|i| row(id, format!("{id}.{i}"))));
    rows
}

fn expanded() -> Vec<Row> {
    let mut rows = vec![row("", "tabs")];
    rows.extend(quest("Q1", 9));
    rows.push(row("Q1", "reply"));
    rows
}

fn growing(first: usize, later: usize) -> Vec<Row> {
    let mut rows = vec![row("", "tabs")];
    rows.extend(quest("Q1", first));
    rows.push(row("Q1", "reply"));
    rows.push(Row::default());
    rows.extend(quest("Q2", later));
    rows
}

fn labels(page: &Visible) -> Vec<String> {
    page.lines.iter().map(ToString::to_string).collect()
}

#[test]
fn title_and_its_hit_ranges_follow_the_body_to_the_last_reply_button() {
    let mut pos = Position::top();
    let page = pos.frame(expanded(), 5);
    let title = "Q1   *   archive";
    assert_eq!(labels(&page), ["tabs", title, "Q1.1", "Q1.2", "Q1.3"]);
    let controls = page.hits[1].clone();
    let max = page.fields.content_length - page.fields.viewport_length;
    pos.jump(3, max, false);
    let page = pos.frame(expanded(), 5);
    assert_eq!(labels(&page), ["tabs", title, "Q1.4", "Q1.5", "Q1.6"]);
    assert_eq!(page.hits[1], controls);
    pos.jump(usize::MAX, max, false);
    let page = pos.frame(expanded(), 5);
    assert_eq!(labels(&page), ["tabs", title, "Q1.8", "Q1.9", "reply"]);
    assert_eq!(page.hits[1], controls);

    assert_eq!(page.fields.offset, max);
    assert_eq!(
        page.fields.offset + page.fields.viewport_length,
        page.fields.content_length
    );
    assert_eq!(page.fields.follow_length, page.fields.content_length);
}

#[test]
fn last_reply_pushes_away_the_old_title_before_the_next_quest() {
    let mut rows = vec![row("", "tabs")];
    rows.extend(quest("Q1", 2));
    rows.push(row("Q1", "reply"));
    rows.push(Row::default());
    rows.extend(quest("Q2", 8));
    let max = rows.len() - 5;
    let mut pos = Position::top();
    let first = "Q1   *   archive";
    let next = "Q2   *   archive";
    for (offset, expected) in [
        (2, [first, "reply", "", next]),
        (3, ["reply", "", next, "Q2.1"]),
        (4, ["", next, "Q2.1", "Q2.2"]),
        (5, [next, "Q2.1", "Q2.2", "Q2.3"]),
        (6, [next, "Q2.2", "Q2.3", "Q2.4"]),
    ] {
        pos.jump(offset, max, false);
        let page = pos.frame(rows.clone(), 5);
        assert_eq!(&labels(&page)[1..], expected);
        if offset == 3 {
            assert!(page.hits[1].is_empty());
        }
        if offset >= 5 {
            assert_eq!(page.hits[1], title("Q2").hits);
        }
    }
}

#[test]
fn a_gap_at_the_top_stays_anchored_when_an_earlier_quest_grows() {
    let gap = |first: usize| first + 2;
    let mut pos = Position::top();
    pos.jump(gap(4), 30, false);
    let page = pos.frame(growing(4, 10), 5);
    assert_eq!(
        labels(&page),
        ["tabs", "", "Q2   *   archive", "Q2.1", "Q2.2"]
    );
    assert!(page.hits[1].is_empty());

    let page = pos.frame(growing(7, 10), 5);
    assert_eq!(page.fields.offset, gap(7));
    assert_eq!(
        labels(&page),
        ["tabs", "", "Q2   *   archive", "Q2.1", "Q2.2"]
    );
    assert!(page.hits[1].is_empty());
    assert_eq!(page.hits[2], title("Q2").hits);
}

#[test]
fn late_output_preserves_the_reading_row_and_a_fold_reveals_both_narrow_controls() {
    fn rows(earlier: usize, folded: bool) -> Vec<Row> {
        let mut rows = vec![row("", "tabs")];
        rows.extend(quest("Q1", earlier));
        rows.push(Row::default());
        let mut heading = title("Q2");
        let mut controls = row("Q2", "buttons");
        controls.hits = heading.hits.split_off(1);
        rows.extend([heading, controls]);
        if !folded {
            rows.extend(quest("Q2", 5).into_iter().skip(1));
        }
        rows.push(Row::default());
        rows.extend(quest("Q3", 6));
        rows
    }
    let mut pos = Position::top();
    pos.jump(5, 12, false);
    for earlier in [2, 34, 1] {
        let page = pos.frame(rows(earlier, false), 5);
        assert_eq!(page.fields.offset, earlier + 3);
        assert_eq!(page.hits[1], [(0, 4, Action::Fold("Q2".into()))]);
        assert_eq!(page.lines[2].to_string(), "Q2.1");
    }
    let page = pos.frame(rows(1, true), 5);
    assert_eq!(page.fields.offset, 3);
    assert_eq!(page.lines[1].to_string(), "Q2   *   archive");
    assert_eq!(page.lines[2].to_string(), "buttons");
    assert_eq!(page.hits[2], title("Q2").hits[1..]);
}

#[test]
fn toggling_the_pinned_slot_on_resize_keeps_the_same_reading_row() {
    let mut pos = Position::top();
    pos.jump(3, 7, false);
    for height in [5, 4, 1, 6, 3, 5] {
        let page = pos.frame(expanded(), height);
        let body = labels(&page).into_iter().find(|s| s.starts_with("Q1."));
        assert_eq!(body.as_deref(), Some("Q1.4"));
    }
}

#[test]
fn tiny_windows_keep_the_last_row_visible() {
    for height in 1..=6 {
        let mut pos = Position::default();
        assert!(pos.frame(expanded(), 0).lines.is_empty());
        let page = pos.frame(expanded(), height);
        assert_eq!(page.lines.len(), usize::from(height));
        assert_eq!(page.lines.last().unwrap().to_string(), "reply");
    }
}

#[test]
fn stepping_by_one_wheel_tick_leaves_no_holes_in_a_long_answer() {
    let mut rows = expanded();
    rows.push(Row::default());
    rows.extend(quest("Q2", 23));
    for height in 1..=16 {
        let mut pos = Position::top();
        let mut seen = HashSet::new();
        loop {
            let page = pos.frame(rows.clone(), height);
            seen.extend(labels(&page));
            let fields = page.fields;
            let max = fields.content_length.saturating_sub(fields.viewport_length);
            if fields.offset == max {
                break;
            }
            let step = fields.viewport_length.min(usize::from(SCROLL_LINES));
            pos.jump(fields.offset + step, max, false);
        }
        for row in &rows[1..] {
            assert!(
                seen.contains(&row.line.to_string()),
                "height={height} {row:?}"
            );
        }
    }
}

#[test]
fn header_gap_reserves_the_summary_slot_without_moving_the_toolbar() {
    for height in 3..=8 {
        let mut pos = Position::top();
        let page = frame_with_header_gap(&mut pos, expanded(), height);
        assert_eq!(page.lines.len(), usize::from(height));
        assert_eq!(page.lines[0].to_string(), "tabs");
        assert_eq!(page.lines[1].to_string(), "");
        assert!(page.hits[1].is_empty());
        assert_eq!(page.lines[2].to_string(), "Q1   *   archive");
        assert_eq!(page.hits[2], title("Q1").hits);
        assert_eq!(page.fields.viewport_length, usize::from(height) - 2);
        assert_eq!(page.fields.content_length, expanded().len() - 1);
    }
}

#[test]
fn header_gap_is_dropped_when_only_tiny_windows_remain() {
    let page = |height| {
        labels(&frame_with_header_gap(
            &mut Position::default(),
            expanded(),
            height,
        ))
    };
    assert!(page(0).is_empty());
    assert_eq!(page(1), ["reply"]);
    assert_eq!(page(2), ["tabs", "reply"]);
    assert_eq!(page(3), ["tabs", "", "reply"]);
}

#[test]
fn pinned_title_and_hits_stay_aligned_below_the_header_gap() {
    let mut pos = Position::top();
    pos.jump(3, 7, false);
    let page = frame_with_header_gap(&mut pos, expanded(), 6);
    assert_eq!(
        labels(&page),
        ["tabs", "", "Q1   *   archive", "Q1.4", "Q1.5", "Q1.6"]
    );
    assert!(page.hits[1].is_empty());
    assert_eq!(page.hits[2], title("Q1").hits);
    assert_eq!(page.fields.offset, 3);
}

#[test]
fn submitting_an_earlier_reply_tracks_only_that_quest_through_streaming() {
    let mut pos = Position::default();
    let prior = pos.frame(growing(8, 12), 6);
    assert_eq!(prior.lines.last().unwrap().to_string(), "Q2.12");
    pos.follow_quest("Q1");
    for (first, later) in [(8, 12), (8, 80), (9, 80), (20, 90), (21, 94)] {
        let page = pos.frame(growing(first, later), 6);
        assert_eq!(page.fields.offset, first + 2 - 5);
        assert_eq!(page.lines[4].to_string(), format!("Q1.{first}"));
        assert_eq!(page.lines[5].to_string(), "reply");
        assert!(page.fields.offset + page.fields.viewport_length < page.fields.content_length);
    }
}

#[test]
fn a_visible_reply_does_not_pull_readers_away_from_their_place() {
    let mut pos = Position::top();
    pos.jump(2, 40, false);
    pos.frame(growing(4, 40), 8);
    pos.follow_quest("Q1");
    for (first, offset) in [(4, 2), (5, 2), (7, 2), (8, 3)] {
        let page = pos.frame(growing(first, 50), 8);
        assert_eq!(page.fields.offset, offset);
        assert!(labels(&page).iter().any(|s| s == "reply"));
    }
}

#[test]
fn scrolling_or_losing_the_target_releases_the_follow() {
    for reason in ["scroll", "fold", "hidden", "stop"] {
        let mut pos = Position::top();
        pos.follow_quest("Q1");
        pos.frame(growing(9, 20), 6);
        match reason {
            "scroll" => pos.jump(3, 26, true),
            "fold" => {
                let mut rows = vec![row("", "tabs"), title("Q1")];
                rows.extend(quest("Q2", 20));
                pos.frame(rows, 6);
            }
            "hidden" => {
                let mut rows = vec![row("", "tabs")];
                rows.extend(quest("Q2", 20));
                pos.frame(rows, 6);
            }
            _ => pos.stop_following(),
        }
        assert!(pos.following.is_none(), "{reason}");
        let page = pos.frame(growing(40, 20), 6);
        assert!(!labels(&page).iter().any(|s| s == "reply"), "{reason}");
    }
}

#[test]
fn loading_footer_keeps_the_toolbar_in_tiny_viewports() {
    let controls = vec![(0, 4, Action::Fold("Q1".into()))];
    for (height, expected) in [
        (1, vec!["tabs"]),
        (2, vec!["tabs", "reply"]),
        (3, vec!["tabs", "", "reply"]),
    ] {
        let mut rows = expanded();
        rows[0].hits = controls.clone();
        let mut pos = Position::default();
        let page = frame_with_header_gap_and_footer(&mut pos, rows.clone(), height, true);
        assert_eq!(labels(&page), expected, "height={height}");
        assert_eq!(page.lines.len(), page.hits.len(), "height={height}");
        assert_eq!(
            page.fields.content_length,
            rows.len() - 1,
            "height={height}"
        );
        assert_eq!(
            page.fields.viewport_length,
            usize::from(height) - 1 - usize::from(height > 2),
            "height={height}"
        );
        assert_eq!(page.hits[0], controls, "height={height}");
    }

    // Without a footer, a one-row viewport still shows the last content row.
    let mut pos = Position::default();
    let page = frame_with_header_gap_and_footer(&mut pos, expanded(), 1, false);
    assert_eq!(labels(&page), ["reply"]);
}
