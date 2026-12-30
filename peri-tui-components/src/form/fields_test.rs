use super::*;

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn profile() -> Form {
    let mut name = FormField::text("name", "Name", "");
    name.required = Some("Required".into());
    name.validate = Some(|s| (s.chars().count() < 2).then(|| "Too short".into()));
    let mut slug = FormField::text("slug", "Slug", "ada");
    slug.mode = FieldMode::ReadOnly;
    let mut hidden = FormField::text("unused", "Unused", "");
    hidden.required = Some("Required".into());
    hidden.mode = FieldMode::Disabled;
    Form::new(vec![
        name,
        slug,
        hidden,
        FormField::textarea("bio", "Bio", "", 2),
    ])
}

#[test]
fn submit_focuses_invalid_field_and_edits_revalidate() {
    let mut form = profile();
    assert_eq!(form.key(key(KeyCode::Tab)), FormEvent::Handled);
    assert_eq!(form.focused(), Some(3));
    assert_eq!(form.key(key(KeyCode::Enter)), FormEvent::Handled);
    assert_eq!(form.fields()[3].value(), "\n");
    assert_eq!(
        form.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL)),
        FormEvent::Invalid
    );
    assert_eq!(form.focused(), Some(0));
    assert_eq!(form.fields()[0].error(), Some("Required"));
    assert_eq!(form.key(key(KeyCode::Char('李'))), FormEvent::Handled);
    assert_eq!(form.fields()[0].error(), Some("Too short"));
    assert_eq!(form.key(key(KeyCode::Char('明'))), FormEvent::Handled);
    assert_eq!(form.fields()[0].error(), None);
    assert_eq!(form.key(key(KeyCode::Enter)), FormEvent::Submit);
    assert_eq!(form.fields()[1].value(), "ada");
    assert_eq!(form.key(key(KeyCode::BackTab)), FormEvent::Handled);
    assert_eq!(form.focused(), Some(3));
    assert_eq!(form.key(key(KeyCode::Esc)), FormEvent::Cancel);
}

#[test]
fn click_targets_only_current_visible_edits() {
    let mut form = profile();
    let theme = peri_theme::builtin::dark_theme();
    let mut buf = Buffer::empty(Rect::new(0, 0, 30, 20));
    form.render(buf.area, &mut buf, &theme, true);
    let down = |row| MouseEvent {
        column: 2,
        row,
        kind: MouseEventKind::Down(MouseButton::Left),
        modifiers: KeyModifiers::NONE,
    };
    assert!(!form.mouse(down(4)));
    assert!(!form.mouse(down(7)));
    assert!(form.mouse(down(10)));
    assert_eq!(form.focused(), Some(3));
    form.render(Rect::new(0, 0, 18, 3), &mut buf, &theme, true);
    assert!(!form.mouse(down(10)));
    assert!(form.mouse(down(1)));
    assert_eq!(form.focused(), Some(3));
    form.render(Rect::default(), &mut buf, &theme, true);
    assert!(!form.mouse(down(1)));
}

#[test]
fn empty_and_read_only_forms_have_no_edit_target() {
    for mut form in [
        Form::new(vec![]),
        Form::new(vec![{
            let mut field = FormField::text("slug", "Slug", "ada");
            field.mode = FieldMode::ReadOnly;
            field
        }]),
    ] {
        assert_eq!(form.key(key(KeyCode::Tab)), FormEvent::Handled);
        assert_eq!(form.focused(), None);
        assert_eq!(form.key(key(KeyCode::Char('x'))), FormEvent::Ignored);
    }
}

#[test]
fn first_editable_error_receives_focus_even_after_a_readonly_error() {
    let mut login = FormField::text("login", "Login", "");
    login.mode = FieldMode::ReadOnly;
    login.required = Some("Missing login".into());
    let mut name = FormField::text("name", "Name", "");
    name.required = Some("Missing name".into());
    let mut form = Form::new(vec![login, FormField::text("note", "Note", ""), name]);
    assert_eq!(form.focused(), Some(1));
    assert_eq!(form.submit(), FormEvent::Invalid);
    assert_eq!(form.focused(), Some(2));
    assert_eq!(form.fields()[0].error(), Some("Missing login"));
}
