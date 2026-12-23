use crate::kit::message_area::grid::{TextLineSource, ZoneTransition};
use crate::kit::tui_render_unit::TuiRenderUnit;

/// entry 在时间轴上的起止列区间（§7）：文本区 = 基准列，过程区 = 右移 `indent`。
///
/// 相邻判定只看「本 entry 起点 zone」与「前一个产出行 entry 的终点 zone」——
/// 文本区进入过程区画进入台阶、过程区回到文本区画退出台阶，同区接续不画符。
#[derive(Clone, Copy, PartialEq, Eq)]
enum EntryZone {
    Text,
    Process,
}

/// entry 起点 zone（§7）：AssistantBubble 有 reasoning 时 reasoning 先行 → 过程区；
/// 短回复（`text` 字符数 < `BRIEF_REPLY_MAX_CHARS`，见 `TuiAssistantBubble::is_brief`）
/// 整体并入过程区（缩进形态）；其余 AssistantBubble 与 UserBubble、turn 边界
/// Divider 属文本区；其余变体（工具卡片 / 子 Agent 组 / 系统 / 交互 / Todo）
/// 整体属过程区。human（user 气泡）不参与短回复缩进。
fn start_zone(vm: &TuiRenderUnit) -> EntryZone {
    match vm {
        TuiRenderUnit::TuiAssistantBubble(data) if data.reasoning.is_some() || data.is_brief() => {
            EntryZone::Process
        }
        TuiRenderUnit::TuiAssistantBubble(_)
        | TuiRenderUnit::TuiUserBubble(_)
        | TuiRenderUnit::TuiDivider(_) => EntryZone::Text,
        _ => EntryZone::Process,
    }
}

/// entry 终点 zone（§7）：AssistantBubble 正文非空且非短回复 → 文本区；否则等于
/// 起点（纯 reasoning 块与短回复整块留在过程区）；Divider 属文本区。
fn end_zone(vm: &TuiRenderUnit) -> EntryZone {
    match vm {
        TuiRenderUnit::TuiAssistantBubble(data) if !data.text.is_empty() && !data.is_brief() => {
            EntryZone::Text
        }
        TuiRenderUnit::TuiAssistantBubble(_) => start_zone(vm),
        TuiRenderUnit::TuiUserBubble(_) | TuiRenderUnit::TuiDivider(_) => EntryZone::Text,
        _ => EntryZone::Process,
    }
}

/// entry 是否产出渲染行——0 行 entry（空 bubble / 空 user prompt）不参与相邻判定（§7）。
/// 判定条件与 `render::vm_to_lines_with_options` 的 0 行早返回同源，两处须同步。
#[must_use]
pub(super) fn produces_lines(vm: &TuiRenderUnit) -> bool {
    match vm {
        TuiRenderUnit::TuiAssistantBubble(data) => {
            !(data.text.is_empty() && data.reasoning.is_none())
        }
        TuiRenderUnit::TuiUserBubble(data) => {
            data.reminder.is_some() || !data.text.is_empty() || !data.attachments.is_empty()
        }
        _ => true,
    }
}

/// 台阶线色来源：按 entry 类型映射文本区左侧线条色——user 气泡用
/// `text.secondary`、assistant 正文用 `accent`、Divider 用 `text.secondary`（与
/// `── label ──` 同色）；主题值在渲染层解析（`render/helpers.rs::text_line_color`）。
#[must_use]
fn text_line_source(vm: &TuiRenderUnit) -> TextLineSource {
    match vm {
        TuiRenderUnit::TuiUserBubble(_) => TextLineSource::User,
        TuiRenderUnit::TuiDivider(_) => TextLineSource::Divider,
        // 文本区 entry 只剩 AssistantBubble（含正文）→ 正文竖线色。
        _ => TextLineSource::Assistant,
    }
}

/// 透明分隔线的作用范围：Chat 只对两条有正文 assistant 回复间的无标签分隔线
/// 透明（turn 边界分隔线保持既有台阶布局）；Quest 展开正文的每条无标签 post
/// 分隔线都透明（含 Answer→FollowUp 与 FollowUp→Answer）。
#[derive(Clone, Copy, PartialEq, Eq)]
enum DividerScope {
    Chat,
    QuestPosts,
}

/// 无标签分隔线是否是当前范围内的透明装饰：透明线不画台阶行，也不进入相邻
/// entry 的前驱扫描。Chat 只认直接相邻且两边都有实际正文的 assistant 气泡；
/// 纯 reasoning 邻接、turn 边界与带标签分隔线照旧。Quest 的无标签 post 分隔线
/// 全部透明；透明与过程区列对齐共用这一判定。
fn transparent_divider(
    items: &im::Vector<TuiRenderUnit>,
    slot: usize,
    vm: &TuiRenderUnit,
    scope: DividerScope,
) -> bool {
    let TuiRenderUnit::TuiDivider(divider) = vm else {
        return false;
    };
    if divider.label.is_some() || slot == 0 {
        return false;
    }
    match scope {
        DividerScope::Chat => {
            items
                .get(slot - 1)
                .is_some_and(TuiRenderUnit::has_assistant_text)
                && items
                    .get(slot + 1)
                    .is_some_and(TuiRenderUnit::has_assistant_text)
        }
        DividerScope::QuestPosts => true,
    }
}

/// 跳过零行 entry 与透明分隔线，取前一个产出行 entry 的槽位与终点 zone。
fn previous_producing(
    items: &im::Vector<TuiRenderUnit>,
    slot: usize,
    scope: DividerScope,
) -> Option<(usize, EntryZone)> {
    for index in (0..slot).rev() {
        let previous = &items[index];
        if !produces_lines(previous) || transparent_divider(items, index, previous, scope) {
            continue;
        }
        return Some((index, end_zone(previous)));
    }
    None
}

/// 计算 slot 的过程区转场形态（§6）：由「本 entry 起点 zone」与「前一个产出行
/// entry 终点 zone」的差异决定——文本区 → 过程区 = [`ZoneTransition::EnterProcess`]
/// （入口画 ` ╰─╮`），过程区 → 文本区 = [`ZoneTransition::ExitProcess`]（入口画
/// ` ╭─╯`），同区接续或时间轴首个 entry = [`ZoneTransition::None`]。台阶线色
/// 随所接文本的左侧线条（[`TextLineSource`]）：进入台阶接上方文本 entry、
/// 退出台阶接下方（承担台阶的当前）文本 entry，转场处颜色不断链。
///
/// 透明分隔线不画台阶行：前一帖结束在过程区时返回
/// [`ZoneTransition::DividerProcessTrack`]（连接符落在过程区基准列），否则
/// [`ZoneTransition::None`]。Chat 的 turn 分隔线、带标签分隔线与纯 reasoning
/// 邻接仍按普通 entry 判定，台阶画在分隔线上方，分隔线留在文本区基准列。
///
/// [Why] 转场由「转场后的首个 entry」承担：判定只依赖前驱（后向依赖），追加新
/// entry 只需渲染自身，不回溯翻转任何已渲染 slot；`AssistantBubble` 内部
/// reasoning → 正文的转场由该 entry 渲染时自画（entry 内部事务，无跨 slot 依赖）。
/// 区间首 slot 也读 `items[slot - 1]`——相邻关系不因重建区间而变。
/// 分隔线的缩进同样随 `transition` 进入渲染缓存，上一帖跨越短回复阈值时
/// 该 slot 的转场翻转并触发重排。
///
/// transcript_index 的按需物化同用此判定，保证按需重渲染与常驻渲染同列。
pub(crate) fn zone_transition(items: &im::Vector<TuiRenderUnit>, slot: usize) -> ZoneTransition {
    zone_transition_in_scope(items, slot, DividerScope::Chat)
}

/// Quest 展开正文的时间轴转场：无标签 post 分隔线（包括追问边界）与 Chat
/// 共用同一缩进渲染路径，但全部透明；上一帖结束在过程区时接续过程区基准列。
pub(crate) fn zone_transition_quest(
    items: &im::Vector<TuiRenderUnit>,
    slot: usize,
) -> ZoneTransition {
    zone_transition_in_scope(items, slot, DividerScope::QuestPosts)
}

fn zone_transition_in_scope(
    items: &im::Vector<TuiRenderUnit>,
    slot: usize,
    scope: DividerScope,
) -> ZoneTransition {
    let Some(vm) = items.get(slot) else {
        return ZoneTransition::None;
    };
    if transparent_divider(items, slot, vm, scope) {
        return if previous_producing(items, slot, scope)
            .is_some_and(|(_, zone)| zone == EntryZone::Process)
        {
            ZoneTransition::DividerProcessTrack
        } else {
            ZoneTransition::None
        };
    }
    let start = start_zone(vm);
    let Some((previous_index, previous_zone)) = previous_producing(items, slot, scope) else {
        return ZoneTransition::None;
    };
    match (previous_zone, start) {
        (EntryZone::Text, EntryZone::Process) => {
            ZoneTransition::EnterProcess(text_line_source(&items[previous_index]))
        }
        (EntryZone::Process, EntryZone::Text) => ZoneTransition::ExitProcess(text_line_source(vm)),
        _ => ZoneTransition::None,
    }
}

#[cfg(test)]
#[path = "transcript_zone_test.rs"]
mod tests;
