//! 只读列表的排序、过滤规则、预算与深度契约测试。
//!
//! 目录树全部在临时目录里构造；扫描锚定真实文件系统，不监听端口、不起 worker。

use std::path::PathBuf;

use crate::errors::{ErrorCode, SwarmError};
use crate::files::cursor::{decode_cursor, Cursor, FileOrder};
use crate::files::list::{list_with_budget, list_workspace_files, FilePage, ListOptions};

const SANDBOX_ID: &str = "sbx_00000000000000000000000000000000";
const TEMP_NAME: &str = ".peri-0123456789abcdef01234567.tmp";
const INVALID_PATH: &str = "path must be a plain file path under /workspace.";

struct Fixture {
    _directory: tempfile::TempDir,
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().to_path_buf();
        std::fs::create_dir_all(root.join(SANDBOX_ID).join("workspace")).unwrap();
        Self {
            _directory: directory,
            root,
        }
    }

    /// 只有临时根，没有 sandbox/workspace（模拟 reserved 只写绑定）。
    fn without_workspace() -> Self {
        let directory = tempfile::tempdir().unwrap();
        Self {
            root: directory.path().to_path_buf(),
            _directory: directory,
        }
    }

    fn workspace(&self) -> PathBuf {
        self.root.join(SANDBOX_ID).join("workspace")
    }

    fn file(&self, relative: &str, contents: &str) {
        let path = self.workspace().join(relative);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, contents).unwrap();
    }

    fn directory(&self, relative: &str) {
        std::fs::create_dir_all(self.workspace().join(relative)).unwrap();
    }

    #[cfg(unix)]
    fn symlink(&self, relative: &str, target: &str) {
        std::os::unix::fs::symlink(target, self.workspace().join(relative)).unwrap();
    }

    async fn list(&self, options: ListOptions) -> Result<FilePage, SwarmError> {
        list_workspace_files(&self.root, SANDBOX_ID, options).await
    }

    async fn list_budget(
        &self,
        options: ListOptions,
        budget: usize,
    ) -> Result<FilePage, SwarmError> {
        list_with_budget(&self.root, SANDBOX_ID, options, budget).await
    }
}

fn options(dir: &str, order: FileOrder, limit: usize, after: Option<Cursor>) -> ListOptions {
    ListOptions {
        dir: dir.to_owned(),
        order,
        limit,
        after,
    }
}

fn paths(page: &FilePage) -> Vec<String> {
    page.data.iter().map(|entry| entry.path.clone()).collect()
}

fn page_root(order: FileOrder, limit: usize) -> ListOptions {
    options("/workspace", order, limit, None)
}

#[tokio::test]
async fn lists_only_regular_files_in_utf16_order() {
    let fixture = Fixture::new();
    fixture.file("README.md", "1234567");
    fixture.file("a.txt", "a");
    fixture.file(".hidden", "h");
    fixture.file(".peri-notatemp.tmp", "p");
    fixture.file(TEMP_NAME, "temp");
    fixture.file(".codex/secret.txt", "s");
    fixture.file("dir/alpha.txt", "aa");
    fixture.file("dir/beta.txt", "bbb");
    fixture.file("dir/sub/gamma.txt", "cccc");
    fixture.file("中.txt", "5");
    fixture.file("😀.txt", "6");
    fixture.file("😀/inner.txt", "7");
    fixture.file("\u{e000}.txt", "8");
    fixture.file("\u{fffd}.txt", "9");
    fixture.directory("empty");
    fixture.symlink("link.txt", "README.md");
    fixture.symlink("linked-dir", "dir");

    // 组件序列按 UTF-16 code unit 比较：ASCII < 中 < 补充平面 < E000 < FFFD。
    let expected = vec![
        "/workspace/.codex/secret.txt",
        "/workspace/.hidden",
        "/workspace/.peri-notatemp.tmp",
        "/workspace/README.md",
        "/workspace/a.txt",
        "/workspace/dir/alpha.txt",
        "/workspace/dir/beta.txt",
        "/workspace/dir/sub/gamma.txt",
        "/workspace/中.txt",
        "/workspace/😀/inner.txt",
        "/workspace/😀.txt",
        "/workspace/\u{e000}.txt",
        "/workspace/\u{fffd}.txt",
    ];
    let page = fixture.list(page_root(FileOrder::Asc, 100)).await.unwrap();
    assert_eq!(paths(&page), expected);
    assert!(!page.has_more);
    assert_eq!(page.next, None);
    assert_eq!(page.data[0].size_bytes, "s".len() as u64);
    assert_eq!(page.data[3].size_bytes, 7);

    let mut reversed = expected.clone();
    reversed.reverse();
    let page = fixture.list(page_root(FileOrder::Desc, 100)).await.unwrap();
    assert_eq!(paths(&page), reversed);
    assert!(!page.has_more);
}

#[tokio::test]
async fn pages_apply_limit_and_exclusive_keyset_cursor() {
    let fixture = Fixture::new();
    for name in [
        "a.txt", "b.txt", "c.txt", "d.txt", "e.txt", "f.txt", "g.txt",
    ] {
        fixture.file(name, "x");
    }

    let mut collected = Vec::new();
    let mut after = None;
    let mut pages = 0;
    loop {
        let page = fixture
            .list(options("/workspace", FileOrder::Asc, 3, after.clone()))
            .await
            .unwrap();
        assert_eq!(page.data.len(), if pages < 2 { 3 } else { 1 });
        collected.extend(paths(&page));
        pages += 1;
        match page.next {
            Some(next) => {
                assert!(page.has_more);
                after = Some(decode_cursor(&next, FileOrder::Asc).unwrap());
            }
            None => {
                assert!(!page.has_more);
                break;
            }
        }
    }
    assert_eq!(pages, 3);
    assert_eq!(
        collected,
        vec![
            "/workspace/a.txt",
            "/workspace/b.txt",
            "/workspace/c.txt",
            "/workspace/d.txt",
            "/workspace/e.txt",
            "/workspace/f.txt",
            "/workspace/g.txt",
        ]
    );

    // desc 的游标是反向续页的最后一条。
    let first = fixture
        .list(options("/workspace", FileOrder::Desc, 3, None))
        .await
        .unwrap();
    assert_eq!(
        paths(&first),
        vec!["/workspace/g.txt", "/workspace/f.txt", "/workspace/e.txt"]
    );
    assert!(first.has_more);
    let next = first.next.clone().unwrap();
    let second = fixture
        .list(options(
            "/workspace",
            FileOrder::Desc,
            3,
            Some(decode_cursor(&next, FileOrder::Desc).unwrap()),
        ))
        .await
        .unwrap();
    assert_eq!(
        paths(&second),
        vec!["/workspace/d.txt", "/workspace/c.txt", "/workspace/b.txt"]
    );
    assert!(second.has_more);
    let third = fixture
        .list(options(
            "/workspace",
            FileOrder::Desc,
            3,
            second
                .next
                .as_deref()
                .map(|value| decode_cursor(value, FileOrder::Desc).unwrap()),
        ))
        .await
        .unwrap();
    assert_eq!(paths(&third), vec!["/workspace/a.txt"]);
    assert!(!third.has_more);
    assert_eq!(third.next, None);
}

#[tokio::test]
async fn filter_directory_scopes_the_listing() {
    let fixture = Fixture::new();
    fixture.file("keep.txt", "k");
    fixture.file("dir/alpha.txt", "a");
    fixture.file("dir/sub/gamma.txt", "g");

    let page = fixture
        .list(options("/workspace/dir", FileOrder::Asc, 20, None))
        .await
        .unwrap();
    assert_eq!(
        paths(&page),
        vec!["/workspace/dir/alpha.txt", "/workspace/dir/sub/gamma.txt"]
    );
    // 过滤目录的空子目录不产生条目。
    let page = fixture
        .list(options("/workspace/dir/sub", FileOrder::Asc, 20, None))
        .await
        .unwrap();
    assert_eq!(paths(&page), vec!["/workspace/dir/sub/gamma.txt"]);
}

#[tokio::test]
async fn missing_layout_or_filter_is_an_empty_page() {
    let fixture = Fixture::without_workspace();
    // workspace 目录不存在（reserved 只写绑定）。
    let page = fixture.list(page_root(FileOrder::Asc, 20)).await.unwrap();
    assert_eq!(page, FilePage::empty());
    assert!(!fixture.workspace().exists());

    fixture.file("keep.txt", "k");
    let page = fixture
        .list(options("/workspace/missing", FileOrder::Desc, 20, None))
        .await
        .unwrap();
    assert_eq!(page, FilePage::empty());

    // 布局缺失（整个 sandbox 目录不在）同样是空页。
    std::fs::remove_dir_all(fixture.root.join(SANDBOX_ID)).unwrap();
    let page = fixture.list(page_root(FileOrder::Asc, 20)).await.unwrap();
    assert_eq!(page, FilePage::empty());
}

#[tokio::test]
async fn filter_path_must_be_a_plain_real_directory() {
    let fixture = Fixture::new();
    fixture.file("keep.txt", "k");
    fixture.file("file.txt", "f");
    fixture.directory("dir");
    fixture.symlink("dir-link", "dir");

    for dir in ["/workspace/file.txt", "/workspace/dir-link"] {
        let error = fixture
            .list(options(dir, FileOrder::Asc, 20, None))
            .await
            .unwrap_err();
        assert_eq!(error.code(), ErrorCode::InvalidFilePath, "{dir}");
        assert_eq!(
            error.message(),
            "path must be a directory inside /workspace.",
            "{dir}"
        );
    }

    for dir in ["/workspace/../workspace", "/workspace/outputs", "dir"] {
        let error = fixture
            .list(options(dir, FileOrder::Asc, 20, None))
            .await
            .unwrap_err();
        assert_eq!(error.code(), ErrorCode::InvalidFilePath, "{dir}");
        assert_eq!(error.message(), INVALID_PATH, "{dir}");
    }
}

#[tokio::test]
async fn replaced_layout_is_a_conflict() {
    // workspace 被换成符号链接：布局不再受管理（409），而不是跟随链接。
    let fixture = Fixture::new();
    fixture.file("keep.txt", "k");
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("outside.txt"), "o").unwrap();
    std::fs::rename(fixture.workspace(), fixture.root.join("moved")).unwrap();
    std::os::unix::fs::symlink(outside.path(), fixture.workspace()).unwrap();

    let error = fixture
        .list(page_root(FileOrder::Asc, 20))
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::FileConflict);
    assert_eq!(
        error.message(),
        "workspace layout is not a managed directory."
    );

    // sandbox 目录本身被换成符号链接同理。
    let fixture = Fixture::new();
    let sandbox = fixture.root.join(SANDBOX_ID);
    std::fs::rename(&sandbox, fixture.root.join("moved-sandbox")).unwrap();
    std::os::unix::fs::symlink(fixture.root.join("moved-sandbox"), &sandbox).unwrap();
    let error = fixture
        .list(page_root(FileOrder::Asc, 20))
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::FileConflict);
}

#[tokio::test]
async fn scan_budget_counts_every_entry() {
    let fixture = Fixture::new();
    fixture.file("a.txt", "a");
    fixture.file("b.txt", "b");
    fixture.file(TEMP_NAME, "t");

    let page = fixture
        .list_budget(page_root(FileOrder::Asc, 20), 3)
        .await
        .unwrap();
    assert_eq!(paths(&page), vec!["/workspace/a.txt", "/workspace/b.txt"]);

    // 临时名也计入预算，即使它不返回。
    let error = fixture
        .list_budget(page_root(FileOrder::Asc, 20), 2)
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::FileTooLarge);
    assert_eq!(
        error.message(),
        "list visits more than 2 entries (operation: list)."
    );
}

#[tokio::test]
async fn depth_budget_rejects_the_129th_component() {
    let fixture = Fixture::new();
    let within = vec!["d"; 127].join("/");
    fixture.file(&format!("{within}/keep.txt"), "k");
    let page = fixture.list(page_root(FileOrder::Asc, 20)).await.unwrap();
    assert_eq!(page.data.len(), 1);

    let too_deep = vec!["d"; 128].join("/");
    fixture.file(&format!("{too_deep}/deep.txt"), "d");
    let error = fixture
        .list(page_root(FileOrder::Asc, 20))
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::InvalidFilePath);
    assert_eq!(
        error.message(),
        "a workspace path exceeds the maximum component budget."
    );
}
