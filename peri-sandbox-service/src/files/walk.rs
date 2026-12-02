//! 只读遍历：以目录 fd 为锚的 `openat(O_NOFOLLOW|O_DIRECTORY)` 链。
//!
//! 对齐 Bun `swarm/confined-read.ts` 的语义：
//!
//! - 只走 `<root>/<sandboxId>/workspace`，组件名从不按绝对路径二次解析，父目录
//!   被换成符号链接也不会把读取重定向到锚点之外。
//! - 符号链接既不返回也不跟随（`AT_SYMLINK_NOFOLLOW`）；只有普通文件进入结果，
//!   目录递归、其余类型忽略。
//! - 布局或过滤目录缺失 → `Ok(None)`（调用方给空页）；过滤路径是符号链接或
//!   非目录 → 400 `invalid_file_path`；布局被替换 → 409 `file_conflict`。
//! - 每个目录项都计入 5 万预算（临时名与符号链接也算），超出即 413
//!   `file_too_large`。
//! - 扫描是尽力快照：子目录在读完后退回父目录时按 `(dev,ino)` 复核名字，目录在
//!   扫描期间被移动/替换/删除则整棵子树丢弃；布局与过滤层同理，任何一层变化都
//!   让整页清空。因此 close 删除期间不会返回半成品。
//!
//! Rust 不需要 Bun 的专用读子进程：`openat` 链在 HTTP 进程内即可完成同样的锚定。

use std::ffi::{CStr, CString};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::io::{AsRawFd, FromRawFd, OwnedFd};
use std::path::Path;

use crate::errors::{ErrorCode, SwarmError};

use super::path;

/// 扫描到的一个普通文件；`segments` 从 `/workspace` 起（含过滤前缀）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ScannedEntry {
    pub(crate) segments: Vec<String>,
    pub(crate) size_bytes: u64,
}

/// 一次扫描的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ScanOutcome {
    pub(crate) entries: Vec<ScannedEntry>,
    /// 访问过的目录项数（预算计数）。
    pub(crate) visited: usize,
}

const OPEN_DIRECTORY_FLAGS: libc::c_int = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW;
const EXISTS_LAYER: &str = "cannot open the workspace directory.";
const INSPECT_ENTRY: &str = "cannot inspect the workspace entry.";
const INSPECT_DIRECTORY: &str = "cannot inspect the workspace directory.";
const READ_DIRECTORY: &str = "cannot read the workspace directory.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Layer {
    /// 固定的 `<sandboxId>/workspace`。
    Layout,
    /// 请求里的过滤目录。
    Filter,
    /// 过滤目录之下的递归扫描。
    Scan,
}

fn internal(message: &'static str) -> SwarmError {
    SwarmError::new(ErrorCode::InternalError, message)
}

fn conflict(message: &'static str) -> SwarmError {
    SwarmError::new(ErrorCode::FileConflict, message)
}

fn invalid_file_path(message: &'static str) -> SwarmError {
    SwarmError::new(ErrorCode::InvalidFilePath, message)
}

fn too_large(max_entries: usize) -> SwarmError {
    SwarmError::new(
        ErrorCode::FileTooLarge,
        format!("list visits more than {max_entries} entries (operation: list)."),
    )
}

fn is_missing(code: Option<i32>) -> bool {
    matches!(code, Some(libc::ENOENT) | Some(libc::ESTALE))
}

/// 读/查目录项时，祖先被换成非目录同样意味着“这一项不在本快照里”。
fn is_gone(code: Option<i32>) -> bool {
    is_missing(code) || code == Some(libc::ENOTDIR)
}

fn is_not_directory(code: Option<i32>) -> bool {
    matches!(code, Some(libc::ELOOP) | Some(libc::ENOTDIR))
}

fn is_directory(stat: &libc::stat) -> bool {
    stat.st_mode & libc::S_IFMT == libc::S_IFDIR
}

fn is_regular_file(stat: &libc::stat) -> bool {
    stat.st_mode & libc::S_IFMT == libc::S_IFREG
}

fn identity(stat: &libc::stat) -> FileIdentity {
    // 不归一化类型：`dev_t`/`ino_t` 在 macOS 与 Linux 宽度不同，直接用平台的
    // 原始类型比较即可。
    (stat.st_dev, stat.st_ino)
}

fn to_c_name(name: &str) -> Result<CString, SwarmError> {
    // 目录项名不可能含 NUL；构造失败按内部错误处理，不回传物理路径。
    CString::new(name.as_bytes()).map_err(|_| internal(READ_DIRECTORY))
}

/// 目录 `(device, inode)` 身份；类型随平台（macOS/Linux 宽度不同）。
type FileIdentity = (libc::dev_t, libc::ino_t);

/// 一个已打开并钉住的目录；drop 即关闭，锚点链全程持有。
struct Dir {
    fd: OwnedFd,
}

impl Dir {
    fn open_root(root: &Path) -> Result<Self, SwarmError> {
        let root_c = CString::new(root.as_os_str().as_bytes())
            .map_err(|_| conflict(path::ROOT_NOT_DIRECTORY))?;
        // SAFETY: `root_c` 是有效的 NUL 结尾路径；失败时 fd 为 -1，不会构造
        // `OwnedFd`。
        let fd = unsafe { libc::open(root_c.as_ptr(), OPEN_DIRECTORY_FLAGS) };
        if fd < 0 {
            return Err(root_open_error());
        }
        // SAFETY: fd 由 open 返回且非负，所有权转交 OwnedFd。
        Ok(Self {
            fd: unsafe { OwnedFd::from_raw_fd(fd) },
        })
    }

    fn open_layer(parent: &Self, name: &CStr, layer: Layer) -> Result<Option<Self>, SwarmError> {
        // SAFETY: 父 fd 有效，`name` 是单个组件且以 NUL 结尾。
        let fd =
            unsafe { libc::openat(parent.fd.as_raw_fd(), name.as_ptr(), OPEN_DIRECTORY_FLAGS) };
        if fd >= 0 {
            // SAFETY: fd 由 openat 返回且非负，所有权转交 OwnedFd。
            return Ok(Some(Self {
                fd: unsafe { OwnedFd::from_raw_fd(fd) },
            }));
        }
        let code = io::Error::last_os_error().raw_os_error();
        if code == Some(libc::ENAMETOOLONG) {
            return Err(invalid_file_path(path::NAME_LIMIT));
        }
        // 打开目录时 ENOTDIR 是“名字不是目录”，不是“消失了”：布局层是 409、
        // 过滤层是 400、扫描层跳过（Bun `enterDirectory` 的分层规则）。
        if is_missing(code) {
            return Ok(None);
        }
        if is_not_directory(code) {
            return match layer {
                Layer::Layout => Err(conflict(path::UNMANAGED_LAYOUT)),
                Layer::Filter => Err(invalid_file_path(path::NOT_DIRECTORY)),
                Layer::Scan => Ok(None),
            };
        }
        Err(internal(EXISTS_LAYER))
    }

    fn identity(&self) -> Result<FileIdentity, SwarmError> {
        let stat = fstat(self.fd.as_raw_fd()).map_err(|_| internal(INSPECT_DIRECTORY))?;
        Ok(identity(&stat))
    }
}

fn root_open_error() -> SwarmError {
    if io::Error::last_os_error().raw_os_error() == Some(libc::ENAMETOOLONG) {
        return invalid_file_path(path::NAME_LIMIT);
    }
    conflict(path::ROOT_NOT_DIRECTORY)
}

fn fstat(fd: libc::c_int) -> io::Result<libc::stat> {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: fstat 在成功时写满结构体。
    let result = unsafe { libc::fstat(fd, stat.as_mut_ptr()) };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fstat 成功，结构体已初始化。
    Ok(unsafe { stat.assume_init() })
}

fn stat_at(
    parent: &Dir,
    name: &CStr,
    message: &'static str,
) -> Result<Option<libc::stat>, SwarmError> {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: 父 fd 有效，`name` 是单个组件，`AT_SYMLINK_NOFOLLOW` 不跟随链接。
    let result = unsafe {
        libc::fstatat(
            parent.fd.as_raw_fd(),
            name.as_ptr(),
            stat.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if result == 0 {
        // SAFETY: fstatat 成功，结构体已初始化。
        return Ok(Some(unsafe { stat.assume_init() }));
    }
    let code = io::Error::last_os_error().raw_os_error();
    if code == Some(libc::ENAMETOOLONG) {
        return Err(invalid_file_path(path::NAME_LIMIT));
    }
    if is_gone(code) {
        return Ok(None);
    }
    Err(internal(message))
}

/// 目录项 `name` 是否仍指向打开时的那个目录（`(dev,ino)` 复核）。
fn same_directory_at(parent: &Dir, name: &CStr, child: &Dir) -> Result<bool, SwarmError> {
    let Some(stat) = stat_at(parent, name, INSPECT_DIRECTORY)? else {
        return Ok(false);
    };
    if !is_directory(&stat) {
        return Ok(false);
    }
    Ok(identity(&stat) == child.identity()?)
}

struct DirStream(*mut libc::DIR);

impl Drop for DirStream {
    fn drop(&mut self) {
        // SAFETY: 指针来自成功的 fdopendir，且只在这里关闭一次。
        unsafe {
            libc::closedir(self.0);
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd"))]
fn clear_errno() {
    // SAFETY: `__error` 返回本线程 errno 的可写指针。
    unsafe {
        *libc::__error() = 0;
    }
}

#[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "freebsd")))]
fn clear_errno() {
    // SAFETY: `__errno_location` 返回本线程 errno 的可写指针。
    unsafe {
        *libc::__errno_location() = 0;
    }
}

/// 读一个目录的全部名字（去掉 `.`/`..`）；顺序即文件系统顺序。
fn read_names(dir: &Dir) -> Result<Vec<String>, SwarmError> {
    // fdopendir 取得独立 fd 的所有权；closedir 只关闭 dup，不动锚点链。
    // SAFETY: 原 fd 有效，dup 返回新的可关闭 fd。
    let duplicate = unsafe { libc::dup(dir.fd.as_raw_fd()) };
    if duplicate < 0 {
        return Err(internal(READ_DIRECTORY));
    }
    // SAFETY: duplicate 是刚复制出的目录 fd；失败时仍由本函数关闭。
    let stream = unsafe { libc::fdopendir(duplicate) };
    if stream.is_null() {
        // SAFETY: fdopendir 失败不接管 fd。
        unsafe {
            libc::close(duplicate);
        }
        return Err(internal(READ_DIRECTORY));
    }
    let stream = DirStream(stream);
    let mut names = Vec::new();
    loop {
        clear_errno();
        // SAFETY: `stream` 存活到循环结束；返回的 dirent 在下一次 readdir 前有效。
        let entry = unsafe { libc::readdir(stream.0) };
        if entry.is_null() {
            let code = io::Error::last_os_error().raw_os_error();
            // errno 0 是正常结束；消失的目录按空目录处理（Bun 同样返回空）。
            return match code {
                Some(0) | None => Ok(names),
                _ if is_gone(code) => Ok(Vec::new()),
                _ => Err(internal(READ_DIRECTORY)),
            };
        }
        // SAFETY: dirent 的 d_name 是 NUL 结尾的名字数组，存活到下一次 readdir。
        let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
        let name = name.to_string_lossy();
        if name == "." || name == ".." {
            continue;
        }
        names.push(name.into_owned());
    }
}

/// 递归扫描一层目录；`prefix` 是从 `/workspace` 起的完整组件。
fn walk(
    dir: &Dir,
    prefix: &mut Vec<String>,
    entries: &mut Vec<ScannedEntry>,
    visited: &mut usize,
    max_entries: usize,
) -> Result<(), SwarmError> {
    for name in read_names(dir)? {
        *visited += 1;
        if *visited > max_entries {
            return Err(too_large(max_entries));
        }
        // 临时名计入预算但从不作为内容返回。
        if path::is_temporary_name(&name) {
            continue;
        }
        let name_c = to_c_name(&name)?;
        let Some(stat) = stat_at(dir, &name_c, INSPECT_ENTRY)? else {
            continue;
        };
        if is_directory(&stat) {
            if prefix.len() + 1 > path::MAX_WORKSPACE_SEGMENTS {
                return Err(invalid_file_path(path::DEPTH_LIMIT));
            }
            let Some(child) = Dir::open_layer(dir, &name_c, Layer::Scan)? else {
                continue;
            };
            let mark = entries.len();
            prefix.push(name);
            walk(&child, prefix, entries, visited, max_entries)?;
            prefix.pop();
            // 读完后名字必须仍指向打开时的 inode；被移动/替换的子树整体丢弃。
            if !same_directory_at(dir, &name_c, &child)? {
                entries.truncate(mark);
            }
        } else if is_regular_file(&stat) {
            if prefix.len() + 1 > path::MAX_WORKSPACE_SEGMENTS {
                return Err(invalid_file_path(path::DEPTH_LIMIT));
            }
            let mut segments = prefix.clone();
            segments.push(name);
            entries.push(ScannedEntry {
                segments,
                size_bytes: stat.st_size.max(0) as u64,
            });
        }
        // 符号链接：lstat 拿到链接本身，不跟随也不返回。
    }
    Ok(())
}

/// 扫描 `<root>/<sandboxId>/workspace/<filter>`。
///
/// `Ok(None)` 表示布局或过滤目录缺失（空页）。
pub(crate) fn scan_workspace(
    root: &Path,
    sandbox_id: &str,
    filter: &[String],
    max_entries: usize,
) -> Result<Option<ScanOutcome>, SwarmError> {
    let anchor = Dir::open_root(root)?;
    let mut levels: Vec<(Dir, CString)> = Vec::with_capacity(filter.len() + 2);
    for component in [sandbox_id, "workspace"] {
        let parent = levels.last().map_or(&anchor, |level| &level.0);
        let name = to_c_name(component)?;
        let Some(dir) = Dir::open_layer(parent, &name, Layer::Layout)? else {
            return Ok(None);
        };
        levels.push((dir, name));
    }
    for component in filter {
        let parent = levels.last().map_or(&anchor, |level| &level.0);
        let name = to_c_name(component)?;
        let Some(dir) = Dir::open_layer(parent, &name, Layer::Filter)? else {
            return Ok(None);
        };
        levels.push((dir, name));
    }

    let mut entries = Vec::new();
    let mut visited = 0;
    let start = levels
        .last()
        .map(|level| &level.0)
        .ok_or_else(|| internal(READ_DIRECTORY))?;
    let mut prefix = filter.to_vec();
    walk(start, &mut prefix, &mut entries, &mut visited, max_entries)?;

    // 布局与过滤层的变化让整页清空：这些层在扫描开始前没有记录过任何条目，
    // Bun 的 `mark` 同样为 0。
    for index in (0..levels.len()).rev() {
        let parent = if index == 0 {
            &anchor
        } else {
            &levels[index - 1].0
        };
        if !same_directory_at(parent, &levels[index].1, &levels[index].0)? {
            entries.clear();
        }
    }
    Ok(Some(ScanOutcome { entries, visited }))
}
