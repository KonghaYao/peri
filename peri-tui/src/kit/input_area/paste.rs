//! 输入区的粘贴处置：Ctrl+V 剪贴板与终端 bracketed paste。
//!
//! **图片走上传式**：剪贴板图片字节经 base64 直接进入 `PENDING_ATTACHMENTS`，
//! 提交/入队时以 `MessageContent::Blocks` 的 image block 上行。不再落盘
//! `~/.peri/images`，也不再插入 `@image <path>` 文本（程序生成面）。
//! `@image <path>` 文本形式仍可由用户手输——其读取面不在本模块。
//!
//! 阻塞系统 I/O（剪贴板读取、PNG 编码）全部在独立线程执行，不阻塞 UI 线程。
//!
//! Ctrl+V 读的是**本机**剪贴板；SSH、herdr 与无显示环境下本机剪贴板不是用户面前的
//! 剪贴板，读不到内容时给出终端原生粘贴引导，不静默吞掉按键（终端原生粘贴走
//! bracketed paste，不受影响）。

use std::borrow::Cow;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use base64::Engine;
use fluent_bundle::FluentValue;
use ratatui_kit::prelude::{EventResult, State};

use crate::i18n;
use peri_tui_components::textarea::TextAreaState;

use crate::kit::clipboard;
use crate::kit::image_safety::MAX_IMAGE_BYTES;

/// 在启动线程前获取许可；释放覆盖正常返回、错误和 panic，避免重复按键叠加整图分配。
#[derive(Default, Clone)]
pub(super) struct PasteGate(Arc<AtomicBool>);

pub(super) struct PastePermit(Arc<AtomicBool>);

impl PasteGate {
    pub(super) fn try_acquire(&self) -> Option<PastePermit> {
        self.0
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| PastePermit(self.0.clone()))
    }
}

impl Drop for PastePermit {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

fn notify(message: String, secs: u64) {
    *NOTIFICATION.state().write() = Some(Notification {
        message,
        until: peri_time::monotonic_now() + std::time::Duration::from_secs(secs),
    });
}

/// 标准 base64（与 `ContentBlock::Image` 的 wire 载荷一致）。
fn base64_encode(data: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(data)
}

/// 图片字节 → 待发送附件（上传式：base64 直接进 composer，不落盘）。
///
/// 同时登记进进程内上传仓库：composer 预览与提交后的转录区都按摘要查表，
/// 载荷只在仓库里被编码线程消费。
fn attach_image(bytes: Vec<u8>, media_type: &str) {
    let attachment = PendingAttachment::image(media_type, base64_encode(&bytes));
    crate::kit::steer_state::retain_attachment_uploads(std::slice::from_ref(&attachment));
    PENDING_ATTACHMENTS.state().write().push(attachment);
}

/// 本机剪贴板一次粘贴尝试的终态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PasteOutcome {
    /// 文本已插入，或图片附件已挂上。
    Pasted,
    /// 剪贴板为空、类型不支持，或本机读不到剪贴板——尚未向用户解释。
    Unavailable,
    /// 已单独通知过用户（图片损坏或超限），不叠加提示。
    Notified,
}

/// Ctrl+V：剪贴板 → 输入区。
///
/// 顺序：macOS 原生 PNG → arboard RGBA（编码为 PNG）→ 文本。图片成功即进
/// `PENDING_ATTACHMENTS`，不修改编辑器文本。粘贴不触发 slash/mention 弹窗。
///
/// [Why 远端补提示] 终端原生粘贴（Cmd+V / Ctrl+Shift+V，走 bracketed paste）不受此
/// 路径影响；但远端与无显示环境下本机剪贴板不是用户的剪贴板，arboard 读不到也不能
/// 静默——给出引导（见 [`terminal_paste_hint`]）。
pub(super) fn handle_clipboard_paste(state: State<TextAreaState>, gate: &PasteGate) -> EventResult {
    let Some(permit) = gate.try_acquire() else {
        notify(i18n::tr("paste-in-progress"), 2);
        return EventResult::Consumed;
    };
    super::submit::exit_history_mode_if_active();
    super::exit_entry_focus_on_edit();
    // Clipboard reads finish off-thread. Defer a requested target exchange
    // until both the editor and attachment slots are done receiving this paste.
    let busy = crate::kit::quest::session_active().then(|| {
        crate::kit::quest::composer::PASTING.set(true);
        QuestPaste
    });
    std::thread::spawn(move || {
        let _permit = permit;
        let _busy = busy;
        let outcome = paste_from_local_clipboard(&state);
        if let Some(key) = terminal_paste_hint(outcome, clipboard::system_clipboard_is_authority())
        {
            notify(i18n::tr(key), 5);
        }
    });
    *PREDICTION.state().write() = PredictionState::default();
    EventResult::Consumed
}

struct QuestPaste;
impl Drop for QuestPaste {
    fn drop(&mut self) {
        crate::kit::quest::composer::PASTING.set(false);
    }
}

/// 无内容可粘贴时的引导 key：只在系统剪贴板不是用户剪贴板（SSH、herdr、无显示环境）
/// 且本次尚无说明时给——本机读不到内容时保持既有静默，已通知过的失败不叠加。
fn terminal_paste_hint(
    outcome: PasteOutcome,
    system_clipboard_is_authority: bool,
) -> Option<&'static str> {
    match outcome {
        PasteOutcome::Unavailable if !system_clipboard_is_authority => Some("paste-terminal-hint"),
        _ => None,
    }
}

/// 本机剪贴板 → 输入区（macOS PNG → arboard 图片 → arboard 文本）。
fn paste_from_local_clipboard(state: &State<TextAreaState>) -> PasteOutcome {
    #[cfg(target_os = "macos")]
    match read_pasteboard_png_bytes() {
        Ok(Some(bytes)) => {
            attach_image(bytes, "image/png");
            return PasteOutcome::Pasted;
        }
        Ok(None) => {}
        Err(_) => {
            notify(i18n::tr("paste-image-failed"), 4);
            return PasteOutcome::Notified;
        }
    }
    // ── 图片粘贴分支（arboard RGBA → PNG）──
    // arboard 的 get_image() 需要新的 Clipboard 实例（之前的 cb 可能已被消费）
    if let Some(arboard::ImageData {
        bytes: image_bytes,
        width,
        height,
    }) = arboard::Clipboard::new()
        .ok()
        .and_then(|mut clipboard| clipboard.get_image().ok())
    {
        // arboard may already own the clipboard allocation.  Move it out
        // instead of cloning every RGBA byte before encoding.
        let rgba = image_bytes.into_owned();
        if rgba.is_empty() {
            // 空图片字节：与既有实现一致地结束本次粘贴，不回退文本分支。
            return PasteOutcome::Unavailable;
        }
        match super::image::png_encode_bytes(&rgba, width, height, max_upload_bytes()) {
            Ok(png) => {
                attach_image(png, "image/png");
                return PasteOutcome::Pasted;
            }
            Err(_) => {
                // 编码失败或超过上传上限：明确告知（不再静默丢弃图片）。
                notify(i18n::tr("paste-image-failed"), 4);
                return PasteOutcome::Notified;
            }
        }
    }

    // ── 文本粘贴分支 ──
    let Ok(mut clipboard) = arboard::Clipboard::new() else {
        return PasteOutcome::Unavailable;
    };
    let Ok(text) = clipboard.get_text() else {
        return PasteOutcome::Unavailable;
    };
    if text.is_empty() {
        return PasteOutcome::Unavailable;
    }
    insert_pasted_text(state, &text);
    PasteOutcome::Pasted
}

/// 单次粘贴的字符上限——防止误粘超大日志冻结终端。
/// 10_000 chars 足够覆盖正常长 paste（代码片段、命令输出）。
pub(super) const MAX_PASTE_CHARS: usize = 10_000;

/// 归一化 CRLF/CR 为 `\n`。
///
/// 部分终端（VSCode、iTerm2）在 bracketed paste 中使用 `\r` 作为换行分隔符；
/// `render_multiline_with_cursor` 只按 `\n` 拆分行，未归一化的 `\r` 会导致换行在
/// 渲染时不可见。
#[must_use]
fn normalize_paste_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// 按字符上限截断：超限返回 `(截断文本, 原始字符数)`，未超限借用原文。
fn cap_paste_chars(text: &str) -> (Cow<'_, str>, Option<usize>) {
    let total = text.chars().count();
    if total > MAX_PASTE_CHARS {
        (
            Cow::Owned(text.chars().take(MAX_PASTE_CHARS).collect()),
            Some(total),
        )
    } else {
        (Cow::Borrowed(text), None)
    }
}

/// 超限时明确告知用户截断位置，不静默丢内容。
fn notify_paste_truncated() {
    notify(
        i18n::tr_args(
            "paste-truncated",
            &[("max".into(), FluentValue::from(MAX_PASTE_CHARS as i64))],
        ),
        2,
    );
}

/// 终端 bracketed paste（`Event::Paste`）：归一化换行 + 上限截断后插入。
pub(super) fn handle_bracketed_paste(state: State<TextAreaState>, paste_text: &str) -> EventResult {
    let normalized = normalize_paste_newlines(paste_text);
    let (bounded, original_chars) = cap_paste_chars(&normalized);
    if let Some(original_chars) = original_chars {
        tracing::warn!(
            original_chars,
            capped_at = MAX_PASTE_CHARS,
            "InputArea: paste 截断——超出字符上限"
        );
        notify_paste_truncated();
    }
    super::exit_entry_focus_on_edit();
    let mut s = state.write();
    s.insert_str(&bounded);
    super::popup::update_popup_prefix(&s);
    *PREDICTION.state().write() = PredictionState::default();
    EventResult::Consumed
}

/// 插入粘贴文本：超过字符上限截断并通知（Ctrl+V 文本分支语义）。
fn insert_pasted_text(state: &State<TextAreaState>, text: &str) {
    let (bounded, original_chars) = cap_paste_chars(text);
    if let Some(original_chars) = original_chars {
        tracing::warn!(
            original_chars,
            capped_at = MAX_PASTE_CHARS,
            "InputArea: clipboard paste 截断——超出字符上限"
        );
        notify_paste_truncated();
    }
    state.write().insert_str(&bounded);
}

/// 上传字节上限（与 ImageMiddleware 的 20MB 校验同源）。
#[must_use]
fn max_upload_bytes() -> usize {
    MAX_IMAGE_BYTES as usize
}

/// macOS 原生剪贴板 PNG 字节。
///
/// PNG 缺席返回 `Ok(None)`（调用方回落到 arboard 的 RGBA 路径）；PNG 存在但
/// 超限或头部非法则返回 `Err`——超限/坏数据不得触发更昂贵的解码路径。
#[cfg(target_os = "macos")]
pub(super) fn read_pasteboard_png_bytes() -> anyhow::Result<Option<Vec<u8>>> {
    objc2::rc::autoreleasepool(|_| {
        let pasteboard = objc2_app_kit::NSPasteboard::generalPasteboard();
        pasteboard_png_bytes(&pasteboard)
    })
}

#[cfg(target_os = "macos")]
fn pasteboard_png_bytes(
    pasteboard: &objc2_app_kit::NSPasteboard,
) -> anyhow::Result<Option<Vec<u8>>> {
    // SAFETY: The live pasteboard and framework PNG type have the Objective-C types required by this call.
    // The platform API has no safe equivalent for reading this typed representation.
    let Some(data) = (unsafe { pasteboard.dataForType(objc2_app_kit::NSPasteboardTypePNG) }) else {
        return Ok(None);
    };
    anyhow::ensure!(
        data.len() as u64 <= MAX_IMAGE_BYTES,
        "clipboard PNG exceeds byte limit"
    );
    // SAFETY: 保持 NSData 存活且不修改内容，借用仅在同步校验与拷贝期间有效。
    let bytes = unsafe { data.as_bytes_unchecked() };
    // 只读 IHDR，不分配像素缓冲；完整解码仍由使用图片的受限入口负责。
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.read_header_info()?;
    Ok(Some(bytes.to_vec()))
}

#[cfg(test)]
#[path = "paste_test.rs"]
mod tests;

use crate::kit::atoms::NOTIFICATION;

use crate::kit::atoms::Notification;

use crate::kit::atoms::PENDING_ATTACHMENTS;

use crate::kit::atoms::PREDICTION;

use crate::kit::atoms::PendingAttachment;

use crate::kit::atoms::PredictionState;
