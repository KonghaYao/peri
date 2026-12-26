use super::*;

#[test]
fn execution_registry_has_no_implicit_network_targets() {
    assert!(Targets::parse(None, "/repo").unwrap().is_none());
    assert!(Targets::parse(Some("{}"), "/repo").unwrap().is_none());
    let raw = json!({"execution": {"targets": {"worker":{"host":"build", "root":"/srv/one"}}}});
    let targets = Targets::parse(Some(&raw.to_string()), "/repo")
        .unwrap()
        .unwrap()
        .targets;
    assert_eq!(targets.len(), 2);
    assert_eq!(targets["worker"].kind, "ssh");
    assert_eq!(targets["worker"].start_dir, ".");
    assert_eq!(targets["local"].root, "/repo");
}

#[test]
fn windows_host_keeps_native_local_root_and_posix_ssh_root() {
    let local = r"\\?\C:\work\repo";
    let mut raw = json!({"execution":{"targets":{"build":{"host":"builder","root":"/srv/repo"}}}});
    let targets = Targets::parse(Some(&raw.to_string()), local)
        .unwrap()
        .unwrap()
        .targets;
    assert_eq!(targets["local"].root, local);
    assert_eq!(targets["build"].root, "/srv/repo");
    raw["execution"]["targets"]["build"]["root"] = json!(local);
    assert!(Targets::parse(Some(&raw.to_string()), local).is_err());
}

#[test]
fn invalid_targets_cannot_rebind_local_or_change_the_transport() {
    for config in [
        json!({"targets":{"local":{"type":"ssh", "host":"unit", "root":"/srv"}}}),
        json!({"targets":{}, "defaultTarget":"hidden"}),
        json!({"targets":{"worker":{"host":"-F", "root":"/srv"}}}),
        json!({"targets":{"worker":{"host":"unit","root":"/a/../b"}}}),
        json!({"targets":{"worker":{"host":"unit","root":"/srv","startDir":"../../etc"}}}),
        json!({"targets":{"worker":{"host":"unit","root":"/srv","startDir":"/"}}}),
        json!({"targets":{"worker":{"type":"http","root":"/srv","baseUrl":"https://unit"}}}),
        json!({"targets":{"worker":{"host":"unit","root":"/srv","command":"not allowed"}}}),
    ] {
        let raw = json!({"execution":config}).to_string();
        assert!(Targets::parse(Some(&raw), "/repo").is_err(), "{raw}");
    }
}
