use std::path::PathBuf;

use super::*;

const SANDBOX_ID: &str = "sbx_00000000000000000000000000000000";
const TEMP_NAME: &str = ".peri-0123456789abcdef01234567.tmp";

struct Fixture(tempfile::TempDir);

impl Fixture {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    fn workspace(&self) -> PathBuf {
        self.0.path().join(SANDBOX_ID).join("workspace")
    }

    fn file(&self, relative: &str) {
        let file = self.workspace().join(relative);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, b"x").unwrap();
    }

    fn symlink(&self, relative: &str, target: &str) {
        std::os::unix::fs::symlink(target, self.workspace().join(relative)).unwrap();
    }

    fn scan(
        &self,
        filter: &[&str],
        budget: usize,
    ) -> Result<Option<Vec<ScannedEntry>>, SwarmError> {
        let filter: Vec<_> = filter.iter().map(|segment| (*segment).to_owned()).collect();
        scan_workspace(self.0.path(), SANDBOX_ID, &filter, budget)
    }
}

fn paths(entries: &[ScannedEntry]) -> Vec<String> {
    let mut paths: Vec<_> = entries
        .iter()
        .map(|entry| entry.segments.join("/"))
        .collect();
    paths.sort();
    paths
}

#[test]
fn lists_regular_files_without_following_symlinks() {
    let fixture = Fixture::new();
    for name in ["dir/a.txt", "dir/sub/b.txt", ".hidden", TEMP_NAME] {
        fixture.file(name);
    }
    fixture.symlink("file-link", "dir/a.txt");
    fixture.symlink("dir-link", "dir");

    let entries = fixture.scan(&[], 20).unwrap().unwrap();
    assert_eq!(paths(&entries), [".hidden", "dir/a.txt", "dir/sub/b.txt"]);
    assert!(entries.iter().all(|entry| entry.size_bytes == 1));

    let entries = fixture.scan(&["dir"], 20).unwrap().unwrap();
    assert_eq!(paths(&entries), ["dir/a.txt", "dir/sub/b.txt"]);

    for filter in ["file-link", "dir-link", ".hidden"] {
        let error = fixture.scan(&[filter], 20).unwrap_err();
        assert_eq!(error.code(), ErrorCode::InvalidFilePath);
    }
}

#[test]
fn missing_layout_or_filter_returns_no_entries() {
    let fixture = Fixture::new();
    assert!(fixture.scan(&[], 20).unwrap().is_none());
    assert!(!fixture.workspace().exists());

    fixture.file("keep.txt");
    assert!(fixture.scan(&["missing"], 20).unwrap().is_none());
}

#[test]
fn a_symlink_cannot_replace_the_managed_layout() {
    let fixture = Fixture::new();
    fixture.file("keep.txt");

    let workspace = fixture.workspace();
    let sandbox = workspace.parent().unwrap();
    for managed in [&workspace, sandbox] {
        let moved = managed.with_extension("moved");
        std::fs::rename(managed, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, managed).unwrap();
        let error = fixture.scan(&[], 20).unwrap_err();
        assert_eq!(error.code(), ErrorCode::FileConflict);
        std::fs::remove_file(managed).unwrap();
        std::fs::rename(moved, managed).unwrap();
    }
}

#[test]
fn scan_budget_counts_entries_omitted_from_results() {
    let fixture = Fixture::new();
    fixture.file("a.txt");
    fixture.file("b.txt");
    fixture.file(TEMP_NAME);
    fixture.symlink("link.txt", "a.txt");

    let entries = fixture.scan(&[], 4).unwrap().unwrap();
    assert_eq!(paths(&entries), ["a.txt", "b.txt"]);
    let error = fixture.scan(&[], 3).unwrap_err();
    assert_eq!(error.code(), ErrorCode::FileTooLarge);
}

#[test]
fn depth_budget_rejects_the_129th_component() {
    let fixture = Fixture::new();
    let within = vec!["d"; 127].join("/");
    fixture.file(&format!("{within}/keep.txt"));
    assert_eq!(fixture.scan(&[], 150).unwrap().unwrap().len(), 1);

    let too_deep = vec!["d"; 128].join("/");
    fixture.file(&format!("{too_deep}/deep.txt"));
    let error = fixture.scan(&[], 150).unwrap_err();
    assert_eq!(error.code(), ErrorCode::InvalidFilePath);
}
