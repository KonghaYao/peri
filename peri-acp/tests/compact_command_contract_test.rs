//! Public ACP registry and dispatch must agree that manual compaction is gone.
use peri_acp::session::command::{register_builtins, CommandRegistry};

#[test]
fn no_manual_compaction_route_or_alias_survives_in_the_public_registry() {
    let registry = CommandRegistry::new();
    register_builtins(&registry);
    for command in [
        "/compact",
        "/compact focus",
        "/compress",
        "/core:compact",
        "/core:compress",
    ] {
        assert!(registry.resolve(command).is_none(), "{command} resolved");
    }
    let routes = registry.snapshot();
    assert!(routes.iter().all(|route| {
        !matches!(route.fullname.as_str(), "core:compact" | "core:compress")
            && !route
                .aliases
                .iter()
                .any(|alias| matches!(alias.as_str(), "compact" | "compress"))
    }));
    // Rejecting compact must leave the actual session commands routable.
    for (slash, canonical) in [
        ("/cls", "core:clear"),
        ("/rewind", "core:rewind"),
        ("/loop", "core:loop"),
    ] {
        let hit = registry.resolve(slash).unwrap();
        assert_eq!(hit.entry.fullname, canonical);
        assert!(routes.iter().any(|row| row.fullname == canonical));
    }
    assert_eq!(registry.resolve("/loop /compact").unwrap().args, "/compact");
}
