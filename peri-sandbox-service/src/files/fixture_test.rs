//! 跨实现游标夹具：Bun 基线（`files.ts`）生成页面与游标，Rust 续页并逐字节对照。
//!
//! 夹具由 `tests/fixtures/generate-files-list-fixture.ts` 生成（命令见该文件），
//! 里面同时记录：
//!
//! - `pages`：Bun 在 asc/desc、不同 limit、子目录与 `page` 游标下返回的整页；
//! - `rustCursor`：Rust `encode_cursor` 对 `/workspace/😀.txt` 的输出（本测试断言
//!   逐字节复现），以及 `rustCursorPage`——Bun 用 `decodeCursor` 接受该游标后返回
//!   的下一页。补充平面字符与 `E000-FFFF` 混排因此同时覆盖两个方向。

use std::path::PathBuf;

use serde::Deserialize;

use crate::files::cursor::{decode_cursor, encode_cursor, FileOrder};
use crate::files::list::{list_workspace_files, FilePage, ListOptions};

const FIXTURE: &str = "tests/fixtures/files-list-cursor.json";

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Fixture {
    sandbox_id: String,
    tree: Tree,
    pages: Vec<PageRecord>,
    rust_cursor: RustCursor,
    rust_cursor_page: Option<PageRecord>,
}

#[derive(Debug, Deserialize)]
struct Tree {
    dirs: Vec<String>,
    files: Vec<TreeFile>,
    symlinks: Vec<TreeLink>,
}

#[derive(Debug, Deserialize)]
struct TreeFile {
    path: String,
    contents: String,
}

#[derive(Debug, Deserialize)]
struct TreeLink {
    path: String,
    target: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RustCursor {
    order: String,
    boundary: String,
    cursor: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageRecord {
    dir: String,
    order: String,
    limit: usize,
    page: Option<String>,
    data: Vec<WireEntry>,
    has_more: bool,
    next: Option<String>,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct WireEntry {
    path: String,
    size_bytes: u64,
}

fn fixture() -> Fixture {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(FIXTURE);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
    serde_json::from_str(&text)
        .unwrap_or_else(|error| panic!("cannot parse {}: {error}", path.display()))
}

fn materialize(fixture: &Fixture, root: &std::path::Path) -> PathBuf {
    let workspace = root.join(&fixture.sandbox_id).join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    for dir in &fixture.tree.dirs {
        std::fs::create_dir_all(workspace.join(dir)).unwrap();
    }
    for file in &fixture.tree.files {
        let path = workspace.join(&file.path);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, &file.contents).unwrap();
    }
    for link in &fixture.tree.symlinks {
        std::os::unix::fs::symlink(&link.target, workspace.join(&link.path)).unwrap();
    }
    workspace
}

fn options(record: &PageRecord) -> ListOptions {
    ListOptions {
        dir: record.dir.clone(),
        order: FileOrder::parse(Some(&record.order)).unwrap(),
        limit: record.limit,
        after: record.page.as_deref().map(|value| {
            decode_cursor(value, FileOrder::parse(Some(&record.order)).unwrap()).unwrap()
        }),
    }
}

async fn replay(record: &PageRecord, root: &std::path::Path, sandbox_id: &str) -> FilePage {
    list_workspace_files(root, sandbox_id, options(record))
        .await
        .unwrap_or_else(|error| panic!("list failed for {record:?}: {error}"))
}

fn assert_page(actual: &FilePage, expected: &PageRecord) {
    let actual_entries: Vec<(&str, u64)> = actual
        .data
        .iter()
        .map(|entry| (entry.path.as_str(), entry.size_bytes))
        .collect();
    let expected_entries: Vec<(&str, u64)> = expected
        .data
        .iter()
        .map(|entry| (entry.path.as_str(), entry.size_bytes))
        .collect();
    assert_eq!(
        actual_entries, expected_entries,
        "entries differ for dir={} order={} limit={} page={:?}",
        expected.dir, expected.order, expected.limit, expected.page
    );
    assert_eq!(actual.has_more, expected.has_more, "hasMore");
    assert_eq!(actual.next, expected.next, "next");
}

#[tokio::test]
async fn bun_pages_and_cursors_replay_identically_in_rust() {
    let fixture = fixture();
    let directory = tempfile::tempdir().unwrap();
    materialize(&fixture, directory.path());

    for record in &fixture.pages {
        let page = replay(record, directory.path(), &fixture.sandbox_id).await;
        assert_page(&page, record);
    }
    // 夹具必须真的覆盖补充平面字符与 E000-FFFF 混排。
    let all_paths: Vec<&str> = fixture
        .pages
        .iter()
        .flat_map(|record| record.data.iter().map(|entry| entry.path.as_str()))
        .collect();
    assert!(all_paths.iter().any(|path| path.contains('😀')));
    assert!(all_paths.iter().any(|path| path.contains('\u{e000}')));
    assert!(all_paths
        .iter()
        .any(|path| path.contains('\u{ffff}') || path.contains('\u{fffd}')));
}

#[test]
fn rust_cursor_is_byte_identical_to_the_bun_fixture() {
    let fixture = fixture();
    let order = FileOrder::parse(Some(&fixture.rust_cursor.order)).unwrap();
    assert_eq!(
        encode_cursor(order, &fixture.rust_cursor.boundary),
        fixture.rust_cursor.cursor
    );
    let decoded = decode_cursor(&fixture.rust_cursor.cursor, order).unwrap();
    assert_eq!(decoded.path, fixture.rust_cursor.boundary);
}

#[tokio::test]
async fn bun_continues_from_the_rust_cursor() {
    let fixture = fixture();
    let page = fixture
        .rust_cursor_page
        .as_ref()
        .expect("fixture.rustCursorPage missing: rerun generate-files-list-fixture.ts");
    let directory = tempfile::tempdir().unwrap();
    materialize(&fixture, directory.path());
    // 该页的 `page` 正是 Rust `encode_cursor` 的输出（上一测试已断言逐字节一致）。
    assert_eq!(
        page.page.as_deref(),
        Some(fixture.rust_cursor.cursor.as_str())
    );
    let actual = replay(page, directory.path(), &fixture.sandbox_id).await;
    assert_page(&actual, page);
}
