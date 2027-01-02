use super::*;
use UserInputQueueError::{Store, Unconfirmed};

#[test]
fn uncertain_input_results_keep_the_original_command_for_reconciliation() {
    for (method, failure, rejected) in [
        ("session/input/enqueue", Unconfirmed("commit".into()), false),
        ("session/input/dispatch", Store("query".into()), false),
        (
            "session/input/takeback",
            Unconfirmed("commit".into()),
            false,
        ),
        ("session/input/enqueue", Store("conflict".into()), true),
    ] {
        let snapshot = UserInputQueueSnapshot {
            session_id: "session".into(),
            generation: "generation".into(),
            revision: 7,
            active_request_id: None,
            items: vec![],
            terminal_items: vec![],
        };
        let error = input_error(method, failure, snapshot);
        assert_eq!(error.code, if rejected { -32602 } else { -32603 });
        let data = error.data.unwrap();
        assert_eq!(data["rejected"], rejected);
        assert_eq!(data["snapshot"]["revision"], 7);
    }
}
