//! 终端单元格像素查询（CSI 16t）。
//!
//! Herdr 等终端的 `TIOCGWINSZ` 像素字段为 0，但可应答 XTWINOPS `CSI 16 t`
//! （回复 `CSI 6 ; height ; width t`）。查询必须发生在 TUI 进入 raw mode 与
//! crossterm `EventStream` 之前的一次启动窗口内：本模块同步写查询并短超时读取，
//! 结果由调用方缓存，渲染路径不再触碰终端输入。
//!
//! 已知限制：
//! - 探测在进入 raw mode 后的极短窗口内执行；本模块逐字节读取，CSI 回复后的
//!   额外字节留在 stdin 供后续 `EventStream` 消费，但窗口内已被读作回复前缀的
//!   输入无法回灌到上层输入层（本模块不重构输入层），因此仅在 stdin 无待处理
//!   输入时执行并保持短超时。
//! - 超时后若解析器停在半条转义序列，只做小额有界宽限消费迟到尾段；宽限之后
//!   才到达的极端延迟仍可能残留，无法在无输入层重构的前提下彻底消除。

use std::io;
use std::time::{Duration, Instant};

/// 单元格像素查询等待上限：正常终端应答应在毫秒级返回，超时不可感知。
pub(crate) const CELL_SIZE_QUERY_TIMEOUT: Duration = Duration::from_millis(150);

/// 超时后仅用于消费半条 CSI 迟到尾段的宽限上限。
const CELL_SIZE_TAIL_GRACE_TIMEOUT: Duration = Duration::from_millis(20);

/// 宽限读取最多额外消费的字节数。
const MAX_GRACE_BYTES: usize = 32;

/// CSI 16t：查询单元格像素尺寸。
pub(crate) const CELL_SIZE_QUERY: &[u8] = b"\x1b[16t";

/// 单次查询最多消费的字节数，防止噪声洪泛拖住启动。
const MAX_QUERY_BYTES: usize = 512;

/// 单格像素合理上限：真实终端字号再大也不会超过该值。
const MAX_CELL_PIXELS: u16 = 1024;

/// 单条 CSI 参数串缓冲上限（`6;height;width` 远小于该值）。
const MAX_PARAM_BYTES: usize = 32;

/// 可注入的查询 IO 边界（单测用脚本化实现，不依赖真实终端）。
pub(crate) trait CellSizeIo {
    /// 向终端写入 `CSI 16 t` 查询。
    fn write_query(&mut self) -> io::Result<()>;
    /// 在 `timeout` 内等待并至多读取 `buf.len()` 字节；超时或 EOF 返回 `Ok(0)`。
    fn read_chunk(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CellSizeQueryOutcome {
    Found((u16, u16)),
    NoReply,
    RejectedReply,
}

/// 查询并解析单元格像素；返回 `(width, height)`。
///
/// 写失败、读取失败或中断之外 IO 错误返回 `Err`；无应答、超时、EOF 或无效
/// 回复返回 `Ok(None)`。读取按单字节消费，避免吞掉 CSI 回复后的用户输入。
pub(crate) fn query_cell_size(
    io: &mut impl CellSizeIo,
    timeout: Duration,
) -> io::Result<Option<(u16, u16)>> {
    match query_cell_size_outcome(io, timeout)? {
        CellSizeQueryOutcome::Found(cell) => Ok(Some(cell)),
        CellSizeQueryOutcome::NoReply => {
            tracing::debug!(
                reason = "timeout_no_reply",
                "terminal cell size probe returned no reply"
            );
            Ok(None)
        }
        CellSizeQueryOutcome::RejectedReply => {
            tracing::debug!(
                reason = "invalid_reply",
                "terminal cell size probe ignored invalid reply"
            );
            Ok(None)
        }
    }
}

fn query_cell_size_outcome(
    io: &mut impl CellSizeIo,
    timeout: Duration,
) -> io::Result<CellSizeQueryOutcome> {
    io.write_query()?;
    let deadline = Instant::now() + timeout;
    let mut parser = CellSizeParser::new();
    let mut consumed = 0usize;
    let mut byte = [0u8; 1];
    loop {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let remaining = deadline.saturating_duration_since(now);
        match io.read_chunk(&mut byte, remaining) {
            Ok(0) => break,
            Ok(n) => {
                consumed += n;
                if let Some(cell) = parser.feed(&byte[..n]) {
                    return Ok(CellSizeQueryOutcome::Found(cell));
                }
                if consumed >= MAX_QUERY_BYTES {
                    break;
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    if parser.is_incomplete() {
        consume_incomplete_tail(io, &mut parser, &mut consumed)?;
    }
    Ok(if parser.rejected_reply() {
        CellSizeQueryOutcome::RejectedReply
    } else {
        CellSizeQueryOutcome::NoReply
    })
}

/// 超时后只消费半条转义序列的迟到尾段；迟到的完整回复也不产生尺寸。
fn consume_incomplete_tail(
    io: &mut impl CellSizeIo,
    parser: &mut CellSizeParser,
    consumed: &mut usize,
) -> io::Result<()> {
    let deadline = Instant::now() + CELL_SIZE_TAIL_GRACE_TIMEOUT;
    let limit = consumed.saturating_add(MAX_GRACE_BYTES);
    let mut byte = [0u8; 1];
    while parser.is_incomplete() && *consumed < limit {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let remaining = deadline.saturating_duration_since(now);
        match io.read_chunk(&mut byte, remaining) {
            Ok(0) => break,
            Ok(n) => {
                *consumed += n;
                let _ = parser.feed(&byte[..n]);
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Ground,
    Escape,
    Csi,
}

/// 流式 CSI 解析器：只接受标准 `CSI 6 ; height ; width t` 回复。
///
/// 逐字节推进，可跨多次 `feed` 拼接部分读；噪声、未知/非法 CSI、零值与超限
/// 参数一律忽略并继续寻找下一条合法回复。
pub(crate) struct CellSizeParser {
    state: State,
    params: [u8; MAX_PARAM_BYTES],
    len: usize,
    invalid: bool,
    rejected_reply: bool,
}

impl CellSizeParser {
    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            state: State::Ground,
            params: [0; MAX_PARAM_BYTES],
            len: 0,
            invalid: false,
            rejected_reply: false,
        }
    }

    /// 是否停在未完成的转义序列（单独的 ESC 或半条 CSI）。
    pub(crate) fn is_incomplete(&self) -> bool {
        !matches!(self.state, State::Ground)
    }

    /// 是否见过以 `t` 结束但未通过尺寸校验的 CSI 回复。
    pub(crate) fn rejected_reply(&self) -> bool {
        self.rejected_reply
    }

    pub(crate) fn feed(&mut self, bytes: &[u8]) -> Option<(u16, u16)> {
        for &byte in bytes {
            match self.state {
                State::Ground => {
                    if byte == 0x1b {
                        self.state = State::Escape;
                    }
                }
                State::Escape => match byte {
                    b'[' => self.start_csi(),
                    0x1b => {}
                    _ => self.reset(),
                },
                State::Csi => {
                    if byte.is_ascii_digit() || byte == b';' {
                        if !self.invalid {
                            if self.len < MAX_PARAM_BYTES {
                                self.params[self.len] = byte;
                                self.len += 1;
                            } else {
                                self.invalid = true;
                            }
                        }
                    } else if (0x30..=0x3f).contains(&byte) {
                        // 私有标记/冒号等子参数不属于 CSI 6;h;w t。
                        self.invalid = true;
                    } else if (0x20..=0x2f).contains(&byte) {
                        // 带中间字节的 CSI 不是单元格尺寸回复。
                        self.invalid = true;
                    } else if (0x40..=0x7e).contains(&byte) {
                        let parsed = if byte == b't' && !self.invalid {
                            parse_cell_size_params(&self.params[..self.len])
                        } else {
                            None
                        };
                        if byte == b't' && parsed.is_none() {
                            self.rejected_reply = true;
                        }
                        self.reset();
                        if parsed.is_some() {
                            return parsed;
                        }
                    } else if byte == 0x1b {
                        self.state = State::Escape;
                        self.len = 0;
                        self.invalid = false;
                    } else {
                        self.reset();
                    }
                }
            }
        }
        None
    }

    fn start_csi(&mut self) {
        self.state = State::Csi;
        self.len = 0;
        self.invalid = false;
    }

    fn reset(&mut self) {
        self.state = State::Ground;
        self.len = 0;
        self.invalid = false;
    }
}

fn parse_cell_size_params(params: &[u8]) -> Option<(u16, u16)> {
    let mut fields = params.split(|&byte| byte == b';');
    let report = parse_ascii_u16(fields.next()?)?;
    let height = parse_ascii_u16(fields.next()?)?;
    let width = parse_ascii_u16(fields.next()?)?;
    if fields.next().is_some() || report != 6 {
        return None;
    }
    valid_cell_pixels(width, height).then_some((width, height))
}

fn parse_ascii_u16(bytes: &[u8]) -> Option<u16> {
    if bytes.is_empty() {
        return None;
    }
    let mut value: u32 = 0;
    for &byte in bytes {
        if !byte.is_ascii_digit() {
            return None;
        }
        value = value.checked_mul(10)? + u32::from(byte - b'0');
        if value > u32::from(u16::MAX) {
            return None;
        }
    }
    Some(value as u16)
}

fn valid_cell_pixels(width: u16, height: u16) -> bool {
    (1..=MAX_CELL_PIXELS).contains(&width) && (1..=MAX_CELL_PIXELS).contains(&height)
}

/// 真实终端查询：仅 stdin/stdout 均为 TTY 且 UNIX 时执行；结果由调用方缓存。
///
/// 必须在首次进入 TUI fullscreen（raw mode / crossterm `EventStream` 建立）
/// 之前调用：查询期间临时开启 raw mode 并在返回前恢复，stdin 已有待处理输入
/// 时跳过，避免吞掉用户按键。IO、raw mode 与恢复失败记录 warn；跳过、无应答、
/// 超时与无效回复记录 debug，仅输出类别与 ErrorKind。
#[cfg(unix)]
pub(crate) fn query_terminal_cell_size(timeout: Duration) -> Option<(u16, u16)> {
    use std::io::IsTerminal;
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        tracing::debug!(reason = "not_tty", "terminal cell size probe skipped");
        return None;
    }
    if unix_io::stdin_has_pending_input() {
        tracing::debug!(
            reason = "stdin_pending_input",
            "terminal cell size probe skipped"
        );
        return None;
    }
    let guard = match RawModeGuard::enter() {
        Ok(guard) => guard,
        Err(error) => {
            tracing::warn!(
                stage = "raw_mode_enter",
                error_kind = ?error.kind(),
                "terminal cell size probe failed"
            );
            return None;
        }
    };
    let mut io = unix_io::StdinCellSizeIo;
    let outcome = query_cell_size(&mut io, timeout);
    if let Err(error) = guard.restore() {
        tracing::warn!(
            stage = "raw_mode_restore",
            error_kind = ?error.kind(),
            "terminal cell size probe failed"
        );
    }
    match outcome {
        Ok(cell) => cell,
        Err(error) => {
            tracing::warn!(
                stage = "io",
                error_kind = ?error.kind(),
                "terminal cell size probe failed"
            );
            None
        }
    }
}

#[cfg(not(unix))]
pub(crate) fn query_terminal_cell_size(_timeout: Duration) -> Option<(u16, u16)> {
    tracing::debug!(
        reason = "unsupported_platform",
        "terminal cell size probe skipped"
    );
    None
}

#[cfg(unix)]
struct RawModeGuard {
    active: bool,
}

#[cfg(unix)]
impl RawModeGuard {
    fn enter() -> io::Result<Self> {
        ratatui::crossterm::terminal::enable_raw_mode()?;
        Ok(Self { active: true })
    }

    fn restore(mut self) -> io::Result<()> {
        self.active = false;
        ratatui::crossterm::terminal::disable_raw_mode()
    }
}

#[cfg(unix)]
impl Drop for RawModeGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = ratatui::crossterm::terminal::disable_raw_mode();
        }
    }
}

#[cfg(unix)]
mod unix_io {
    use super::{CELL_SIZE_QUERY, CellSizeIo};
    use std::io::{self, Write};
    use std::os::raw::{c_int, c_short, c_void};
    use std::time::{Duration, Instant};

    const STDIN_FILENO: c_int = 0;
    const POLLIN: c_short = 0x0001;
    const POLLERR: c_short = 0x0008;
    const POLLHUP: c_short = 0x0010;

    #[repr(C)]
    struct PollFd {
        fd: c_int,
        events: c_short,
        revents: c_short,
    }

    // nfds_t 在 BSD/macOS 是 unsigned int，Linux 是 unsigned long。
    #[cfg(any(
        target_os = "macos",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    type Nfds = std::os::raw::c_uint;
    #[cfg(not(any(
        target_os = "macos",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    )))]
    type Nfds = std::os::raw::c_ulong;

    // 只使用 poll/read 两个 POSIX 稳定符号，避免为一次启动探测新增 crate 依赖。
    unsafe extern "C" {
        fn poll(fds: *mut PollFd, nfds: Nfds, timeout: c_int) -> c_int;
        fn read(fd: c_int, buf: *mut c_void, count: usize) -> isize;
    }

    pub(super) struct StdinCellSizeIo;

    impl CellSizeIo for StdinCellSizeIo {
        fn write_query(&mut self) -> io::Result<()> {
            let mut stdout = io::stdout();
            stdout.write_all(CELL_SIZE_QUERY)?;
            stdout.flush()
        }

        fn read_chunk(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize> {
            let deadline = Instant::now() + timeout;
            loop {
                let now = Instant::now();
                if now >= deadline {
                    return Ok(0);
                }
                let remaining = deadline.saturating_duration_since(now);
                let millis = remaining.as_millis().clamp(1, c_int::MAX as u128) as c_int;
                let mut fds = PollFd {
                    fd: STDIN_FILENO,
                    events: POLLIN,
                    revents: 0,
                };
                // SAFETY: fds 是本函数内有效的 pollfd 数组，nfds=1。
                let ready = unsafe { poll(&mut fds, 1, millis) };
                if ready < 0 {
                    let err = io::Error::last_os_error();
                    if err.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(err);
                }
                if ready == 0 {
                    return Ok(0);
                }
                if fds.revents & (POLLIN | POLLHUP | POLLERR) == 0 {
                    return Ok(0);
                }
                // SAFETY: buf 长度由调用方保证，STDIN_FILENO 是有效输入描述符。
                let count = unsafe { read(STDIN_FILENO, buf.as_mut_ptr().cast(), buf.len()) };
                if count < 0 {
                    let err = io::Error::last_os_error();
                    if err.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(err);
                }
                return Ok(count as usize);
            }
        }
    }

    pub(super) fn stdin_has_pending_input() -> bool {
        let mut fds = PollFd {
            fd: STDIN_FILENO,
            events: POLLIN,
            revents: 0,
        };
        // SAFETY: fds 是本函数内有效的 pollfd 数组，nfds=1，timeout=0 非阻塞。
        let ready = unsafe { poll(&mut fds, 1, 0) };
        ready > 0 && (fds.revents & (POLLIN | POLLHUP | POLLERR)) != 0
    }
}

#[cfg(test)]
#[path = "terminal_query_test.rs"]
mod tests;
