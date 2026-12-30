use super::*;
use peri_theme::builtin::dark_theme;
use ratatui::crossterm::event::KeyModifiers;

const ITEMS: &[TreeItem<'_>] = &[
    TreeItem::branch(
        "src",
        "Source",
        &[
            TreeItem {
                disabled: true,
                ..TreeItem::leaf("old", "old")
            },
            TreeItem::branch("lib", "lib", &[TreeItem::leaf("lib/a", "中.rs")]),
            TreeItem::leaf("src/a", "a.rs"),
        ],
    ),
    TreeItem::leaf("test", "test"),
];

fn draw(tree: &mut Tree<'_>, height: u16) -> Buffer {
    let area = Rect::new(3, 2, 12, height);
    let mut buf = Buffer::empty(area);
    tree.render(area, &mut buf, &dark_theme(), true);
    buf
}

fn click(x: u16, y: u16) -> MouseEvent {
    MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: x,
        row: y,
        modifiers: KeyModifiers::NONE,
    }
}

#[test]
fn parent_child_navigation_skips_disabled_and_retains_hidden_selection() {
    let mut tree = Tree::new(ITEMS, &[]);
    for _ in 0..4 {
        tree.key(KeyCode::Right.into());
    }
    assert_eq!(
        tree.key(KeyCode::Enter.into()),
        TreeEvent::Selected("lib/a")
    );
    assert_eq!(tree.current().unwrap().depth, 2);
    assert!(tree.set_expanded("src", false));
    assert_eq!(tree.current().unwrap().item.value, "src");
    assert_eq!(tree.selected(), Some("lib/a"));
    tree.key(KeyCode::Right.into());
    assert!(tree.highlight("lib/a"));
    tree.key(KeyCode::Left.into());
    assert_eq!(tree.current().unwrap().item.value, "lib");
    tree.key(KeyCode::Left.into());
    assert!(!tree.current().unwrap().expanded);
    assert_eq!(tree.rows().len(), 5);
    tree.key(KeyCode::Up.into());
    assert_eq!(tree.current().unwrap().item.value, "src");
    tree.key(KeyCode::Char('t').into());
    assert_eq!(tree.current().unwrap().item.value, "test");
}

#[test]
fn clicking_arrow_toggles_and_clicking_label_commits() {
    let mut tree = Tree::new(ITEMS, &["src"]);
    let buf = draw(&mut tree, 5);
    assert_eq!(buf[(5, 4)].symbol(), "▸");
    assert_eq!(tree.mouse(click(7, 3)), TreeEvent::Ignored);
    assert_eq!(tree.mouse(click(5, 4)), TreeEvent::Handled);
    assert_eq!(tree.selected(), None);
    assert_eq!(tree.mouse(click(9, 5)), TreeEvent::Ignored);
    let buf = draw(&mut tree, 5);
    assert_eq!(buf[(5, 4)].symbol(), "▾");
    assert_eq!(buf[(9, 5)].symbol(), "中");
    assert_eq!(tree.mouse(click(9, 5)), TreeEvent::Selected("lib/a"));
    assert_eq!(tree.mouse(click(14, 6)), TreeEvent::Handled);
    assert_eq!(tree.selected(), Some("lib/a"));
    draw(&mut tree, 5);
    assert_eq!(tree.offset(), 1);
    tree.key(KeyCode::End.into());
    draw(&mut tree, 2);
    assert_eq!(tree.offset(), 4);
}

#[test]
fn empty_disabled_and_duplicate_nodes_are_inert() {
    let disabled = [TreeItem {
        disabled: true,
        ..TreeItem::leaf("off", "off")
    }; 2];
    for items in [&[][..], &disabled[..]] {
        let mut tree = Tree::new(items, &[]);
        assert!(tree.rows().len() <= 1);
        assert!(tree.current().is_none());
        assert_eq!(tree.key(KeyCode::Down.into()), TreeEvent::Ignored);
        draw(&mut tree, 0);
        assert_eq!(tree.mouse(click(3, 2)), TreeEvent::Ignored);
    }
}
