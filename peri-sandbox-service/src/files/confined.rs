//! 文件桥写入的锚定原子写（unix）。
//!
//! 对齐 Bun `swarm/confined-write.ts` 的语义，但不需要专用子进程：Bun 用子进程是
//! 因为在 HTTP 进程里不能 `chdir`，而这里所有操作都相对于已打开的目录 fd
//! （`openat`/`mkdirat`/`renameat`/`unlinkat`），目录名从不按绝对路径二次解析。
//!
//! - 从 `<root>` 起逐级 `openat(O_NOFOLLOW|O_DIRECTORY)` 打开并钉住 `(dev,ino)`；
//!   缺失目录按 0700 创建，真实打开结果才是被信任的身份。
//! - 目标同目录独占创建（`O_EXCL`）`.peri-<24 hex>.tmp` → 写入 → `fsync` →
//!   `renameat` 提交；提交前后各复核一次整条目录链，任一级被替换/移动即 409
//!   `file_conflict`。
//! - 回滚只删本次写入的 inode：未提交时删自己的临时名；已提交时先确认目标仍是
//!   自己的 inode，再挪到私有名复核，绝不按路径删除别的写者刚提交的文件。
//! - 超时是进程内 deadline（在系统调用之间检查），结果 503
//!   `write_outcome_unknown`；调用方必须等本次 `spawn_blocking` 真正返回后才释放
//!   写 lease 与准入槽——在途的系统调用不会被取消，提前释放会让删除与仍可能
//!   落盘的 `mkdir`/`rename` 竞态并重建工作区。

use std::ffi::{CStr, CString};
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::io::{AsRawFd, FromRawFd, OwnedFd};
use std::path::Path;
use std::time::Instant;

use crate::errors::{ErrorCode, SwarmError};

use super::path;
use super::write::WriteHooks;
const OPEN_DIRECTORY_FLAGS: libc::c_int =
    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
const CREATE_TEMP_FLAGS: libc::c_int =
    libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC;
/// 临时名冲突时的重试次数（Bun `TEMP_NAME_ATTEMPTS`）。
const TEMP_NAME_ATTEMPTS: usize = 5;
const DIRECTORY_MODE: libc::mode_t = 0o700;
const TEMP_MODE: libc::mode_t = 0o600;

const INVALID_ANCHOR: &str = "workspace anchor must be an absolute path.";
const INVALID_COMPONENTS: &str = "path must name a file under /workspace.";
const CHANGED: &str = "workspace directory changed while writing.";
const TARGET_NOT_REGULAR: &str = "target exists and is not a regular file.";
const TARGET_CHANGED: &str = "workspace target changed while writing.";
const CREATE_TEMP_FAILED: &str = "cannot create the workspace temporary file";
const WRITE_TEMP_FAILED: &str = "cannot write the workspace temporary file";
const INSPECT_TARGET_FAILED: &str = "cannot inspect the workspace target";
const COMMIT_FAILED: &str = "cannot commit the workspace write.";
const TEMP_NAMES_EXHAUSTED: &str = "cannot allocate a temporary workspace file.";
const TIMEOUT: &str = "confined workspace write timed out; the file may have been committed.";

fn conflict(message: &'static str) -> SwarmError {
    SwarmError::new(ErrorCode::FileConflict, message)
}

fn invalid_path(message: &'static str) -> SwarmError {
    SwarmError::new(ErrorCode::InvalidFilePath, message)
}

fn internal(message: &str) -> SwarmError {
    SwarmError::new(ErrorCode::InternalError, message.to_owned())
}

fn unknown_outcome() -> SwarmError {
    SwarmError::new(ErrorCode::WriteOutcomeUnknown, TIMEOUT)
}

fn errno() -> Option<i32> {
    io::Error::last_os_error().raw_os_error()
}

/// 目录/临时文件的 `(device, inode)` 身份；类型随平台（macOS/Linux 宽度不同）。
type Identity = (libc::dev_t, libc::ino_t);

fn identity(stat: &libc::stat) -> Identity {
    (stat.st_dev, stat.st_ino)
}

fn is_regular_file(stat: &libc::stat) -> bool {
    stat.st_mode & libc::S_IFMT == libc::S_IFREG
}

fn is_symbolic_link(stat: &libc::stat) -> bool {
    stat.st_mode & libc::S_IFMT == libc::S_IFLNK
}

fn fstat(fd: libc::c_int) -> io::Result<libc::stat> {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: fstat 成功时写满结构体。
    if unsafe { libc::fstat(fd, stat.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: 调用成功，结构体已初始化。
    Ok(unsafe { stat.assume_init() })
}

/// `fstatat(AT_SYMLINK_NOFOLLOW)`；只有缺失（`ENOENT`/`ESTALE`）返回 `None`。
fn stat_at(parent: &OwnedFd, name: &CStr) -> io::Result<Option<libc::stat>> {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: 父 fd 有效，`name` 是单个以 NUL 结尾的组件，且不跟随符号链接。
    let result = unsafe {
        libc::fstatat(
            parent.as_raw_fd(),
            name.as_ptr(),
            stat.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if result == 0 {
        // SAFETY: 调用成功，结构体已初始化。
        return Ok(Some(unsafe { stat.assume_init() }));
    }
    match errno() {
        Some(libc::ENOENT) | Some(libc::ESTALE) => Ok(None),
        _ => Err(io::Error::last_os_error()),
    }
}

fn to_c_name(name: &str) -> Result<CString, SwarmError> {
    CString::new(name.as_bytes()).map_err(|_| invalid_path(INVALID_COMPONENTS))
}

fn ensure_within(deadline: Instant) -> Result<(), SwarmError> {
    if Instant::now() >= deadline {
        Err(unknown_outcome())
    } else {
        Ok(())
    }
}

/// 一个已打开并钉住的目录；drop 即关闭，锚点链全程持有。
struct OpenedDir {
    fd: OwnedFd,
}

impl OpenedDir {
    fn identity(&self) -> Result<Identity, SwarmError> {
        fstat(self.fd.as_raw_fd())
            .map(|stat| identity(&stat))
            .map_err(|_| conflict(CHANGED))
    }
}

/// 按绝对路径打开锚点；锚点被换成符号链接或非目录即 409。
fn open_anchor(root: &Path) -> Result<OpenedDir, SwarmError> {
    if root.as_os_str().as_bytes().contains(&0) {
        return Err(internal(INVALID_ANCHOR));
    }
    let path = CString::new(root.as_os_str().as_bytes()).map_err(|_| internal(INVALID_ANCHOR))?;
    // SAFETY: `path` 是有效的 NUL 结尾绝对路径；失败时 fd 为 -1，不构造 OwnedFd。
    let fd = unsafe { libc::open(path.as_ptr(), OPEN_DIRECTORY_FLAGS) };
    if fd < 0 {
        if errno() == Some(libc::ENAMETOOLONG) {
            return Err(invalid_path(path::NAME_LIMIT));
        }
        return Err(conflict(path::ROOT_NOT_DIRECTORY));
    }
    // SAFETY: fd 由 open 返回且非负，所有权转交 OwnedFd。
    Ok(OpenedDir {
        fd: unsafe { OwnedFd::from_raw_fd(fd) },
    })
}

/// 打开父目录下的一个组件（不创建）；符号链接/非目录是最常见的冲突来源。
fn open_directory_at(parent: &OwnedFd, name: &CStr) -> io::Result<OpenedDir> {
    // SAFETY: 父 fd 有效，`name` 是单个组件；失败时 fd 为 -1。
    let fd = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), OPEN_DIRECTORY_FLAGS) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fd 由 openat 返回且非负，所有权转交 OwnedFd。
    Ok(OpenedDir {
        fd: unsafe { OwnedFd::from_raw_fd(fd) },
    })
}

pub(super) fn open_file(root: &Path, components: &[String]) -> Result<std::fs::File, SwarmError> {
    let (last, parents) = components
        .split_last()
        .ok_or_else(|| invalid_path(INVALID_COMPONENTS))?;
    let missing = |error: io::Error| match error.kind() {
        io::ErrorKind::NotFound => {
            SwarmError::new(ErrorCode::NotFound, "workspace file does not exist")
        }
        _ => conflict(TARGET_NOT_REGULAR),
    };
    let mut directory = open_anchor(root)?;
    for segment in parents {
        directory = open_directory_at(&directory.fd, &to_c_name(segment)?).map_err(missing)?;
    }
    let name = to_c_name(last)?;
    // SAFETY: directory and the terminated single path component outlive openat.
    let fd = unsafe {
        libc::openat(
            directory.fd.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(missing(io::Error::last_os_error()));
    }
    // SAFETY: fd was opened here and has no other owner.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    let stat = fstat(fd.as_raw_fd()).map_err(missing)?;
    if !is_regular_file(&stat) || stat.st_nlink != 1 {
        return Err(conflict(TARGET_NOT_REGULAR));
    }
    Ok(std::fs::File::from(fd))
}

fn entry_failure(error: &io::Error) -> SwarmError {
    if error.raw_os_error() == Some(libc::ENAMETOOLONG) {
        return invalid_path(path::NAME_LIMIT);
    }
    conflict(path::UNMANAGED_LAYOUT)
}

/// 打开一个目录组件，缺失时按 0700 创建。
///
/// 创建结果本身不被信任：无论 `mkdirat` 是否返回 `EEXIST`，最终都以真实打开
/// 得到的 fd 为准，符号链接会在 `O_NOFOLLOW` 处失败。
fn open_or_create_directory(parent: &OwnedFd, name: &CStr) -> Result<OpenedDir, SwarmError> {
    match open_directory_at(parent, name) {
        Ok(fd) => Ok(fd),
        Err(error) if error.raw_os_error() != Some(libc::ENOENT) => Err(entry_failure(&error)),
        Err(_) => {
            // SAFETY: 父 fd 有效，`name` 是单个组件；模式只影响新建目录的权限。
            let created =
                unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), DIRECTORY_MODE) };
            if created != 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::EEXIST) {
                    return Err(entry_failure(&error));
                }
            }
            open_directory_at(parent, name).map_err(|error| entry_failure(&error))
        }
    }
}

/// 重新按 `root/<components>` 打开整条链，逐级比较 `(dev,ino)`。
///
/// 每一级都重新 `openat(O_NOFOLLOW|O_DIRECTORY)`，所以把中间目录换成符号链接或
/// 另一个目录都会在该级暴露；锚点本身也按绝对路径重开，根被替换同样被发现。
fn verify_location(
    root: &Path,
    names: &[String],
    pinned: &[Identity],
    deadline: Instant,
) -> Result<(), SwarmError> {
    ensure_within(deadline)?;
    let mut current = open_anchor(root)?;
    if current.identity()? != pinned[0] {
        return Err(conflict(CHANGED));
    }
    for (depth, name) in names.iter().enumerate() {
        let name = to_c_name(name)?;
        let next = open_directory_at(&current.fd, &name).map_err(|error| {
            if error.raw_os_error() == Some(libc::ENAMETOOLONG) {
                invalid_path(path::NAME_LIMIT)
            } else {
                conflict(CHANGED)
            }
        })?;
        if next.identity()? != pinned[depth + 1] {
            return Err(conflict(CHANGED));
        }
        current = next;
    }
    Ok(())
}

/// 一个临时文件及其创建时的 inode；身份用于证明回滚只在删自己的文件。
struct TemporaryFile {
    name: CString,
    identity: Identity,
}

/// 生成一个不从目标派生的私有临时名（目标接近 NAME_MAX 也不会让临时名非法）。
fn temporary_name() -> Result<CString, SwarmError> {
    let mut bytes = [0u8; 12];
    let mut source = std::fs::File::open("/dev/urandom")
        .map_err(|error| internal(&format!("cannot read random bytes: {error}")))?;
    source
        .read_exact(&mut bytes)
        .map_err(|error| internal(&format!("cannot read random bytes: {error}")))?;
    let mut name = String::with_capacity(30);
    name.push_str(".peri-");
    for byte in bytes {
        name.push_str(&format!("{byte:02x}"));
    }
    name.push_str(".tmp");
    debug_assert!(path::is_temporary_name(&name));
    Ok(CString::new(name).expect("temporary name is ASCII without NUL"))
}

fn unlink_at(parent: &OwnedFd, name: &CStr) {
    // SAFETY: 父 fd 有效，`name` 是单个组件；失败只影响尽力清理。
    unsafe {
        libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), 0);
    }
}

fn rename_at(parent: &OwnedFd, from: &CStr, to: &CStr) -> io::Result<()> {
    // SAFETY: 两个名字都是父目录下的单个组件。
    let result = unsafe {
        libc::renameat(
            parent.as_raw_fd(),
            from.as_ptr(),
            parent.as_raw_fd(),
            to.as_ptr(),
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// 在父目录写入全新的临时文件：独占创建 → 写入 → fsync → 记录 inode。
fn write_temporary(
    parent: &OwnedFd,
    bytes: &[u8],
    deadline: Instant,
) -> Result<TemporaryFile, SwarmError> {
    for _ in 0..TEMP_NAME_ATTEMPTS {
        ensure_within(deadline)?;
        let name = temporary_name()?;
        // SAFETY: 父 fd 有效，`name` 是单个组件；`O_EXCL` 保证不会复用已有文件。
        let fd = unsafe {
            libc::openat(
                parent.as_raw_fd(),
                name.as_ptr(),
                CREATE_TEMP_FLAGS,
                TEMP_MODE as libc::c_uint,
            )
        };
        if fd < 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::EEXIST) {
                continue;
            }
            if error.raw_os_error() == Some(libc::ENAMETOOLONG) {
                return Err(invalid_path(path::NAME_LIMIT));
            }
            return Err(internal(CREATE_TEMP_FAILED));
        }
        // SAFETY: fd 由 openat 返回且非负，所有权转交 OwnedFd。
        let file = unsafe { OwnedFd::from_raw_fd(fd) };
        let written = write_all(file.as_raw_fd(), bytes)
            .and_then(|()| fsync_file(file.as_raw_fd()))
            .and_then(|()| fstat(file.as_raw_fd()));
        match written {
            Ok(stat) => {
                return Ok(TemporaryFile {
                    name,
                    identity: identity(&stat),
                });
            }
            Err(_) => {
                drop(file);
                unlink_at(parent, &name);
                return Err(internal(WRITE_TEMP_FAILED));
            }
        }
    }
    Err(conflict(TEMP_NAMES_EXHAUSTED))
}

fn write_all(fd: libc::c_int, mut bytes: &[u8]) -> io::Result<()> {
    while !bytes.is_empty() {
        // SAFETY: `fd` 是本次写入打开的文件，缓冲区指针与长度来自有效切片。
        let written = unsafe { libc::write(fd, bytes.as_ptr().cast(), bytes.len()) };
        if written < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        bytes = &bytes[written as usize..];
    }
    Ok(())
}

fn fsync_file(fd: libc::c_int) -> io::Result<()> {
    // SAFETY: `fd` 是本次写入打开的文件。
    if unsafe { libc::fsync(fd) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// 为回滚挑一个当前不存在的私有名；全部碰撞时放弃。
fn allocate_quarantine(parent: &OwnedFd) -> Option<CString> {
    for _ in 0..TEMP_NAME_ATTEMPTS {
        let name = temporary_name().ok()?;
        match stat_at(parent, &name) {
            Ok(None) => return Some(name),
            Ok(Some(_)) => continue,
            Err(_) => return None,
        }
    }
    None
}

/// 提交失败后的尽力回滚；只删本次写入的 inode。
///
/// 已提交时先确认目标仍是自己的 inode，再挪到私有名复核：Node/Rust 都不能按
/// inode 删除，按路径直接删可能在检查后被别的写者 `rename` 覆盖并误删。复核为
/// 自己的 inode 才 unlink；被替换则用 `linkat` 还原（`EEXIST` 不会覆盖新目标），
/// 失败时保留私有名，绝不删除别人的文件。
fn rollback(committed: bool, parent: &OwnedFd, target: &CStr, temporary: &TemporaryFile) {
    if !committed {
        unlink_at(parent, &temporary.name);
        return;
    }
    let Ok(Some(current)) = stat_at(parent, target) else {
        return;
    };
    if !is_regular_file(&current) || identity(&current) != temporary.identity {
        return;
    }
    let Some(quarantine) = allocate_quarantine(parent) else {
        return;
    };
    if rename_at(parent, target, &quarantine).is_err() {
        return;
    }
    match stat_at(parent, &quarantine) {
        Ok(Some(moved)) if identity(&moved) == temporary.identity => {
            unlink_at(parent, &quarantine);
        }
        Ok(Some(_)) => {
            // 目标在检查与移动之间被别的写者覆盖：把对方的文件还原回去。
            // 成功时保留私有名（目标与它是同一 inode 的两个硬链接）。
            // SAFETY: 两个名字都是父目录下的单个组件，flags=0 跟随对方自己的链接。
            unsafe {
                libc::linkat(
                    parent.as_raw_fd(),
                    quarantine.as_ptr(),
                    parent.as_raw_fd(),
                    target.as_ptr(),
                    0,
                );
            }
        }
        _ => {}
    }
}

/// 在受管理锚点下创建或替换一个普通文件。
///
/// `components` 是相对 `root` 的目录链加文件名（`[sandboxId, "workspace", …]`）。
/// 调用方（[`super::write`]）已校验逻辑路径与 base64，并持有删除屏障与目标锁；
/// 这里只做文件系统锚定与原子提交。
pub(crate) fn write_confined(
    root: &Path,
    components: &[String],
    bytes: &[u8],
    deadline: Instant,
    mut hooks: WriteHooks,
) -> Result<(), SwarmError> {
    if !root.is_absolute() {
        return Err(internal(INVALID_ANCHOR));
    }
    let Some((target_name, directories)) = components.split_last() else {
        return Err(invalid_path(INVALID_COMPONENTS));
    };
    if target_name.is_empty() || target_name == "." || target_name == ".." {
        return Err(invalid_path(INVALID_COMPONENTS));
    }
    for component in components {
        if component.is_empty()
            || component == "."
            || component == ".."
            || component.contains('/')
            || component.contains('\\')
            || component.contains('\0')
        {
            return Err(invalid_path(INVALID_COMPONENTS));
        }
    }
    let target = to_c_name(target_name)?;

    // 逐级打开（缺失则创建）并钉住身份。
    let mut chain = vec![open_anchor(root)?];
    for name in directories {
        ensure_within(deadline)?;
        let name = to_c_name(name)?;
        let parent = &chain.last().expect("anchor is always open").fd;
        chain.push(open_or_create_directory(parent, &name)?);
    }
    let pinned: Vec<Identity> = chain
        .iter()
        .map(OpenedDir::identity)
        .collect::<Result<_, _>>()?;
    let parent = &chain.last().expect("anchor is always open").fd;

    let existing = stat_at(parent, &target).map_err(|error| {
        if error.raw_os_error() == Some(libc::ENAMETOOLONG) {
            invalid_path(path::NAME_LIMIT)
        } else {
            internal(INSPECT_TARGET_FAILED)
        }
    })?;
    if let Some(stat) = existing {
        if is_symbolic_link(&stat) || !is_regular_file(&stat) {
            return Err(conflict(TARGET_NOT_REGULAR));
        }
    }

    verify_location(root, directories, &pinned, deadline)?;
    let temporary = write_temporary(parent, bytes, deadline)?;
    let mut committed = false;
    let outcome = (|| -> Result<(), SwarmError> {
        if let Some(hook) = hooks.before_commit.take() {
            hook();
        }
        verify_location(root, directories, &pinned, deadline)?;
        ensure_within(deadline)?;
        rename_at(parent, &temporary.name, &target).map_err(|error| {
            match error.raw_os_error() {
                Some(libc::ENAMETOOLONG) => invalid_path(path::NAME_LIMIT),
                // 目标在检查与提交之间变成目录（或父目录变成文件）：路径冲突。
                Some(libc::EISDIR) | Some(libc::ENOTDIR) | Some(libc::EEXIST) => {
                    conflict(TARGET_NOT_REGULAR)
                }
                _ => internal(COMMIT_FAILED),
            }
        })?;
        committed = true;
        if let Some(hook) = hooks.after_commit.take() {
            hook();
        }
        verify_location(root, directories, &pinned, deadline)?;
        let final_stat = stat_at(parent, &target).map_err(|_| conflict(TARGET_CHANGED))?;
        match final_stat {
            // 沿用 Bun：并发写按 rename 顺序提交、最后一次获胜，因此这里只断言
            // "目标仍是普通文件"，不比较 inode（否则会删掉同伴刚提交的文件）。
            Some(stat) if is_regular_file(&stat) => Ok(()),
            _ => Err(conflict(TARGET_CHANGED)),
        }
    })();
    match outcome {
        Ok(()) => Ok(()),
        Err(error) => {
            rollback(committed, parent, &target, &temporary);
            Err(error)
        }
    }
}

#[cfg(test)]
#[path = "confined_test.rs"]
mod tests;
