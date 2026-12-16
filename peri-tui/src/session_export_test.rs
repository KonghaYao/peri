use super::*;
use jsonl::Encoder;
use peri_acp_types::session_export::{ExportEvent::*, ExportMessage, ExportThread};
use serde_json::Value;

fn stream() -> Encoder<Vec<u8>> {
    let node = ExportThread {
        id: "root".into(),
        parent_thread_id: None,
        workspace_id: "private workspace".into(),
        title: Some("a\n\"b".into()),
        created_at: "now".into(),
        updated_at: "now".into(),
        hidden: false,
        agent_status: "active".into(),
        work_state: "working".into(),
        snapshot_at_message_id: None,
        message_count: 1,
    };
    let mut stream = Encoder::new(Vec::new(), "root".into(), true, Arc::default()).unwrap();
    stream.event(Tree(vec![node])).unwrap();
    stream.event(Thread("root".into())).unwrap();
    stream.event(Inherited(false)).unwrap();
    stream
}

fn message() -> peri_acp_types::session_export::ExportEvent {
    Message(ExportMessage {
        message_id: "id\"".into(),
        role: "tool".into(),
        truncated: false,
        excluded: true,
    })
}

#[test]
fn split_unicode_and_control_characters_roundtrip_and_preserve_flags() {
    let text = "\"\n\\\t🦀,\u{0}世界\u{1f}\r";
    for split in 0..=text.len() {
        let mut stream = stream();
        stream.event(message()).unwrap();
        stream
            .event(Chunk(text.as_bytes()[..split].to_vec()))
            .unwrap();
        stream
            .event(Chunk(text.as_bytes()[split..].to_vec()))
            .unwrap();
        stream.event(Projection).unwrap();
        for b in text.bytes() {
            stream.event(Chunk(vec![b])).unwrap();
        }
        let data = String::from_utf8(stream.finish().unwrap()).unwrap();
        assert!(!data.contains("private workspace"));
        let lines: Vec<Value> = data
            .lines()
            .map(|s| serde_json::from_str(s).unwrap())
            .collect();
        assert_eq!(lines.len(), 5);
        assert_eq!(lines[0]["version"], 1);
        assert_eq!(lines[1]["title"], "a\n\"b");
        assert!(lines[2]["content"].is_null());
        assert_eq!(lines[3]["content"], text);
        assert_eq!(lines[3]["projection"], text);
        assert_eq!(lines[3]["excluded"], true);
        assert_eq!(lines[4]["counts"][0]["messages"], 1);
    }
}

#[test]
fn corrupt_fields_and_incomplete_streams_fail_before_publication() {
    assert!(stream().finish().is_err());
    assert!(stream().event(Projection).is_err());
    assert!(stream().event(Chunk(vec![42])).is_err());
    let mut partial = stream();
    partial.event(message()).unwrap();
    partial.event(Chunk(vec![0xe6])).unwrap();
    assert!(partial.finish().is_err());
    let mut bad = stream();
    bad.event(message()).unwrap();
    assert!(bad.event(Chunk(vec![0xff])).is_err());
}

#[test]
fn cancel_and_concurrent_creation_do_not_publish_or_clobber() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("case.jsonl");
    let (_, file) = prepare("case", Some(path.clone())).unwrap();
    let progress = ExportProgress::default();
    progress.cancel();
    assert!(
        publish(file, &path, &progress)
            .unwrap_err()
            .is::<ExportCancelled>()
    );
    assert_eq!(dir.path().read_dir().unwrap().count(), 0);
    let (_, file) = prepare("case", Some(path.clone())).unwrap();
    std::fs::write(&path, b"keep").unwrap();
    assert!(publish(file, &path, &ExportProgress::default()).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"keep");
    assert_eq!(dir.path().read_dir().unwrap().count(), 1);
}

#[cfg(unix)]
#[test]
fn new_file_is_private_and_dangling_symlink_is_never_replaced() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("case.jsonl");
    let (_, file) = prepare("case", Some(path.clone())).unwrap();
    assert_eq!(
        file.as_file().metadata().unwrap().permissions().mode() & 0o077,
        0
    );
    let target = dir.path().join("absent");
    symlink(&target, &path).unwrap();
    assert!(publish(file, &path, &ExportProgress::default()).is_err());
    assert!(path.is_symlink() && !target.exists());
    assert!(prepare("case", Some(path)).is_err());
}

#[test]
fn clean_block_fast_path_is_identical_to_standard_json_escaping() {
    // Move each Unicode and escape boundary across every position in a block.
    let ascii: String = (0u8..=127).map(char::from).collect();
    for offset in 0..64 {
        let mut stream = stream();
        stream.event(message()).unwrap();
        let text = format!(
            "{}{}{}{}{}{}",
            "a".repeat(offset),
            ascii,
            "🦀中".repeat(80),
            ascii,
            "é".repeat(256),
            "x".repeat(offset)
        );
        let plain = "𐀀".repeat(16384);
        for fragment in [&text, &plain] {
            stream.event(Chunk(fragment.as_bytes().to_vec())).unwrap();
        }
        let data = String::from_utf8(stream.finish().unwrap()).unwrap();
        let line = data.lines().nth(3).unwrap();
        let expected = serde_json::to_string(&(text + &plain)).unwrap();
        assert!(line.contains(&format!("\"content\":{expected},\"projection\":null")));
    }
}
