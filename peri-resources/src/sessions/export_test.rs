use super::*;

fn thread(id: &str, parent: &str) -> ExportThread {
    ExportThread {
        id: id.into(),
        parent_thread_id: Some(parent.into()),
        workspace_id: "ws".into(),
        title: None,
        created_at: String::new(),
        updated_at: String::new(),
        hidden: true,
        agent_status: "done".into(),
        work_state: "idle".into(),
        snapshot_at_message_id: None,
        message_count: 0,
    }
}

#[test]
fn subtree_is_closed_except_for_the_selected_nodes_parent() {
    let mut rows = [
        thread("leaf", "child"),
        thread("child", "top"),
        thread("top", "external"),
    ];
    validate_tree("top", &rows).unwrap();
    assert!(validate_tree("missing", &rows).is_err());
    rows[1].message_count = -1;
    assert!(validate_tree("top", &rows).is_err());
    rows[1].message_count = 0;
    rows[1].workspace_id = "other".into();
    assert!(validate_tree("top", &rows).is_err());
    rows[1] = thread("child", "leaf");
    assert!(validate_tree("top", &rows).is_err());
    rows[1] = thread("child", "missing");
    assert!(validate_tree("top", &rows).is_err());
    rows[1] = thread("child", "top");
    rows[2] = thread("top", "child");
    assert!(validate_tree("top", &rows).is_err());
}

#[test]
fn deep_reverse_order_does_not_require_recursion() {
    let mut chain: Vec<_> = (1..=10000)
        .rev()
        .map(|i| thread(&i.to_string(), &(i - 1).to_string()))
        .collect();
    chain.push(thread("0", "outside"));
    validate_tree("0", &chain).unwrap();
}
