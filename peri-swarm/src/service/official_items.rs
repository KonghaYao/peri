//! 在现有原始条目页上生成官方 `AgentSessionItem` 视图。

use std::collections::{btree_map::Entry, BTreeMap, VecDeque};

use super::{resolve_window_after, turn_at_cursor, user_opens_turn, TURN_LOOKBACK_LIMIT};
use crate::domain::official_item::{
    map_group, GroupClass, ItemGroup, OfficialItemPage, OfficialSessionItem, TurnContext,
};
use crate::domain::{
    turn_id_for_item, ErrorCode, ErrorKind, ItemKind, ItemOrder, ItemPage, ItemView, ItemsWindow,
    LogicalId, ResourceWindow, SwarmError, TurnStatus, MAX_RESOURCE_LIMIT,
};
use crate::store::{store_failure, SwarmItemPage, SwarmStore};

/// 单次条目投影回扫最多读取的原始行页数。
const MAX_TURN_LOOKBACK_PAGES: usize = 10;

/// 每个原始页投影允许的 `turn_at_cursor` 回扫次数上限。
///
/// 历史多行（item 粒度之前）里根消息流与推理流/子 agent 流按 `seq` 交错，
/// 页内缺口需要重新确定 turn opener。SDK 不能把部分 `data` 当成完整结果；
/// 只有显式指定原始序号的调用方能独立使用原始行续读。
const MAX_TURN_LOOKBACKS: usize = 8;

const MAX_ITEM_PAGE_READS: usize = 100;
const MAX_SELECTED_RAW_ROWS: usize = 2000;

/// Anchor at the persisted opener: turn timestamps may tie, and an interrupted
/// turn need not have an assistant message marking its end.
pub(crate) async fn turn_item_page(
    store: &dyn SwarmStore,
    logical_id: &LogicalId,
    turn_id: &str,
    window: &ResourceWindow,
) -> Result<OfficialItemPage, SwarmError> {
    if !(1..=MAX_RESOURCE_LIMIT).contains(&window.limit) {
        return Err(SwarmError::invalid_query(format!(
            "limit must be within 1..={MAX_RESOURCE_LIMIT}"
        )));
    }
    let logical_id = logical_id.as_str();
    let turn = store
        .swarm_get_turn(logical_id, turn_id)
        .await
        .map_err(|error| store_failure("get_turn", error))?
        .filter(|row| row.subagent_id.is_none())
        .ok_or_else(|| {
            SwarmError::new(
                ErrorKind::NotFound,
                ErrorCode::UnknownAgent,
                "unknown turn for this session",
            )
            .with_details(serde_json::json!({ "logicalId": logical_id, "turnId": turn_id }))
        })?;
    let missing_opener = || SwarmError::upstream_unavailable("turn_opener");
    let opener_id = crate::domain::official::opening_item_id(turn_id).ok_or_else(missing_opener)?;
    let opener = store
        .swarm_get_item(logical_id, &opener_id)
        .await
        .map_err(|error| store_failure("get_item", error))?
        .ok_or_else(missing_opener)?;
    let last_seq = store
        .swarm_last_seq(logical_id)
        .await
        .map_err(|error| store_failure("last_seq", error))?;
    let mut cursor = opener.seq.checked_sub(1).ok_or_else(missing_opener)?;
    let mut has_output = false;
    let mut statuses = BTreeMap::new();
    let mut remaining = MAX_SELECTED_RAW_ROWS;
    let mut selection = TurnItemSelection::new(window);
    for _ in 0..MAX_ITEM_PAGE_READS {
        let page = store
            .swarm_item_page(logical_id, ItemOrder::Asc, Some(cursor), 64)
            .await
            .map_err(|error| store_failure("item_page", error))?;
        if cursor < opener.seq
            && !page
                .items
                .first()
                .is_some_and(|row| row.seq == opener.seq && row.item_id == opener_id)
        {
            return Err(missing_opener());
        }
        let rows: Vec<_> = page
            .rows
            .iter()
            .filter(|row| row.seq >= opener.seq)
            .map(|row| row.to_view())
            .collect();
        let mut groups = rows_by_id(&rows);
        for last in &page.items {
            if last.seq > last_seq {
                return selection.finish();
            }
            let frames = groups
                .remove(last.item_id.as_str())
                .ok_or_else(missing_opener)?;
            remaining = remaining
                .checked_sub(frames.len())
                .ok_or_else(SwarmError::items_scan_limit)?;
            let group = ItemGroup::new(frames);
            if last.seq == opener.seq
                && !matches!(&group, Some(item) if item.class == GroupClass::User)
            {
                return Err(missing_opener());
            }
            let Some(group) = group else { continue };
            if group.class == GroupClass::User
                && last.seq != opener.seq
                && opening_turn(
                    store,
                    logical_id,
                    &mut statuses,
                    &last.item_id,
                    true,
                    has_output,
                )
                .await?
                .is_some()
            {
                return selection.finish();
            }
            has_output |= group.class == GroupClass::CompleteAssistant;
            let context = TurnContext {
                id: turn_id,
                status: Some(turn.status),
            };
            if let Some(item) = map_group(&group, Some(context)) {
                if selection.push(item) {
                    return selection.finish();
                }
            }
        }
        if !page.has_more {
            return selection.finish();
        }
        cursor = page
            .next_cursor
            .filter(|next| *next > cursor)
            .ok_or_else(SwarmError::items_scan_limit)?;
        if cursor >= last_seq {
            return selection.finish();
        }
    }
    Err(SwarmError::items_scan_limit())
}

/// Scan in chronological order to distinguish a steer from a new turn.
/// Newest-first pages need only a rolling window up to the exclusive cursor.
struct TurnItemSelection<'a> {
    window: &'a ResourceWindow,
    pending_cursor: Option<&'a str>,
    data: VecDeque<OfficialSessionItem>,
}

impl<'a> TurnItemSelection<'a> {
    fn new(window: &'a ResourceWindow) -> Self {
        Self {
            window,
            pending_cursor: window.after.as_deref(),
            data: VecDeque::new(),
        }
    }

    fn push(&mut self, item: OfficialSessionItem) -> bool {
        let desc = self.window.order == ItemOrder::Desc;
        if let Some(after) = self.pending_cursor {
            if item.id() == Some(after) {
                self.pending_cursor = None;
                return desc;
            }
            if !desc {
                return false;
            }
        }
        if desc && self.data.len() == self.window.fetch_limit() as usize {
            self.data.pop_front();
        }
        self.data.push_back(item);
        !desc && self.data.len() == self.window.fetch_limit() as usize
    }

    fn finish(self) -> Result<OfficialItemPage, SwarmError> {
        if self.pending_cursor.is_some() {
            return Err(
                SwarmError::invalid_query("after must name a visible item of this turn")
                    .with_details(serde_json::json!({ "field": "after" })),
            );
        }
        let mut data = Vec::from(self.data);
        if self.window.order == ItemOrder::Desc {
            data.reverse();
        }
        let mut page = OfficialItemPage::from_rows(data, self.window.limit as usize);
        reconcile_calls(&mut page.data, self.window.order);
        Ok(page)
    }
}

pub(crate) async fn item_page(
    store: &dyn SwarmStore,
    logical_id: &LogicalId,
    window: ItemsWindow,
    last_item_seq: u64,
) -> Result<ItemPage, SwarmError> {
    let mut cursor = resolve_window_after(store, logical_id, &window).await?;
    let logical_id = logical_id.as_str();
    let mut items = Vec::new();
    // 组会因并发追加而改变最大 seq 并被后续页再次选中；按 seq 保持集合语义。
    let mut seen = std::collections::BTreeSet::new();
    let mut reads = 0;
    let (mut data, next_cursor, has_more) = loop {
        let page = store
            .swarm_item_page(logical_id, window.order, cursor, window.limit)
            .await
            .map_err(|error| store_failure("item_page", error))?;
        reads += 1;
        let rows: Vec<_> = page.rows.iter().map(|row| row.to_view()).collect();
        // 只有尚未纳入的 seq 计入 2000 行预算；重复帧不重复计数。
        let new_rows: std::collections::BTreeSet<_> = rows
            .iter()
            .map(|row| row.seq)
            .filter(|seq| !seen.contains(seq))
            .collect();
        if items.len() + new_rows.len() > MAX_SELECTED_RAW_ROWS {
            return Err(SwarmError::items_scan_limit());
        }
        // 每个存储页独立投影；前面已经确认没有投影的页不再消耗回扫预算。
        let raw_cursor = window.after.is_some() && window.after_id.is_none();
        let data = project_page(store, logical_id, &page, &rows, raw_cursor).await?;
        for row in rows {
            if seen.insert(row.seq) {
                items.push(row);
            }
        }
        if !data.is_empty() || !page.has_more {
            break (data, page.next_cursor, page.has_more);
        }
        let next = page
            .next_cursor
            .filter(|&next| {
                cursor.is_none_or(|previous| match window.order {
                    ItemOrder::Asc => next > previous,
                    ItemOrder::Desc => next < previous,
                })
            })
            .ok_or_else(SwarmError::items_scan_limit)?;
        if window.order == ItemOrder::Asc && next >= last_item_seq {
            // `last_item_seq` 是请求开始时的观察上界；之后追加的条目不属于本次请求。
            break (data, page.next_cursor, page.has_more);
        }
        if reads == MAX_ITEM_PAGE_READS {
            return Err(SwarmError::items_scan_limit());
        }
        cursor = Some(next);
    };
    // 各页按组最大 seq 选入，多帧组的早期帧可能和其他页交错。
    items.sort_unstable_by_key(|row| row.seq);
    if window.order == ItemOrder::Desc {
        items.reverse();
    }
    reconcile_calls(&mut data, window.order);
    Ok(ItemPage::new(
        logical_id,
        items,
        data,
        next_cursor,
        last_item_seq,
        has_more,
        window.order,
    ))
}

async fn project_page(
    store: &dyn SwarmStore,
    logical_id: &str,
    page: &SwarmItemPage,
    rows: &[ItemView],
    raw_cursor: bool,
) -> Result<Vec<OfficialSessionItem>, SwarmError> {
    let mut mapped = project_items(store, logical_id, rows, raw_cursor).await?;
    // 按组最大 seq 的顺序取投影；每个 item_id 只会从映射中移除一次。
    Ok(page
        .items
        .iter()
        .filter_map(|row| mapped.remove(row.item_id.as_str()))
        .collect())
}

async fn project_items(
    store: &dyn SwarmStore,
    logical_id: &str,
    items: &[ItemView],
    raw_cursor: bool,
) -> Result<BTreeMap<String, OfficialSessionItem>, SwarmError> {
    let Some(min_seq) = items.iter().map(|row| row.seq).min() else {
        return Ok(BTreeMap::new());
    };
    let mut has_output = false;
    let mut current = None;
    let mut statuses = BTreeMap::new();
    // 多帧条目跨过未入页的条目时，原始行的 seq 可能不连续。缺口中也可能有开轮或完成帧。
    let mut seqs: Vec<_> = items.iter().map(|row| row.seq).collect();
    seqs.sort_unstable();
    // 相同边界只回扫一次：缺口起点去重后再按条目顺序消费。
    let seed_bounds: Vec<_> = (min_seq > 1)
        .then_some(min_seq)
        .into_iter()
        .chain(
            seqs.windows(2)
                .filter_map(|pair| (pair[1] - pair[0] > 1).then_some(pair[1])),
        )
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut seed_at = seed_bounds.into_iter().peekable();
    let mut lookbacks = 0usize;

    let mut groups: Vec<_> = rows_by_id(items)
        .into_values()
        .filter_map(ItemGroup::new)
        .collect();
    groups.sort_unstable_by_key(|group| group.selected.seq);

    let mut mapped = BTreeMap::new();
    for group in groups {
        // Leave pending gaps for the next visible group. Internal receipts
        // cannot advance a turn or justify an expensive history read.
        if !group.selected.source.is_root()
            || matches!(
                group.selected.kind,
                ItemKind::Receipt | ItemKind::ToolUpdate | ItemKind::Approval
            )
        {
            continue;
        }
        let id = &group.selected.item_id;
        let mut seed = None;
        while let Some(seq) = seed_at.next_if(|&seq| seq <= group.selected.seq) {
            seed = Some(seq - 1);
        }
        // An existing reservation proves the new opener without reading any
        // preceding turns. A steer has no such row and must still be seeded.
        if seed.is_some()
            && group.class == GroupClass::User
            && turn_status(store, logical_id, &mut statuses, &turn_id_for_item(id))
                .await?
                .is_some()
        {
            seed = None;
        }
        if let Some(up_to) = seed {
            if lookbacks == MAX_TURN_LOOKBACKS {
                tracing::warn!(
                    logical_id,
                    max = MAX_TURN_LOOKBACKS,
                    "swarm items turn lookup budget exhausted"
                );
                if raw_cursor {
                    break;
                }
                return Err(SwarmError::items_scan_limit());
            }
            lookbacks += 1;
            let mut persisted = BTreeMap::new();
            let previous = match turn_at_cursor(
                store,
                logical_id,
                up_to,
                &mut persisted,
                Some(MAX_TURN_LOOKBACK_PAGES),
            )
            .await
            {
                Ok(previous) => previous,
                Err(error)
                    if error.code() == ErrorCode::UpstreamUnavailable
                        && error.details()["operation"] == TURN_LOOKBACK_LIMIT =>
                {
                    if raw_cursor {
                        break;
                    }
                    return Err(SwarmError::items_scan_limit());
                }
                Err(error) => return Err(error),
            };
            has_output = previous
                .as_ref()
                .is_some_and(|turn| turn.completed_at.is_some());
            current = previous.map(|turn| turn.turn_id);
            statuses.extend(
                persisted
                    .into_iter()
                    .map(|(id, row)| (id, Some(row.status))),
            );
        }
        if group.class == GroupClass::User {
            if let Some(candidate) = opening_turn(
                store,
                logical_id,
                &mut statuses,
                id,
                current.is_some(),
                has_output,
            )
            .await?
            {
                current = Some(candidate);
                has_output = false;
            }
        }
        let Some(turn_id) = current.as_deref() else {
            continue;
        };
        if group.class == GroupClass::CompleteAssistant {
            // 边界不取决于 payload 是否能进入 data。
            has_output = true;
        }
        let status = match group.class {
            GroupClass::UnfinishedAssistant => {
                turn_status(store, logical_id, &mut statuses, turn_id).await?
            }
            // 调用行自身没有终态：同一 turn 已终止时按 `incomplete` 兜底。
            _ if group.selected.kind == ItemKind::ToolCall => {
                turn_status(store, logical_id, &mut statuses, turn_id).await?
            }
            _ => None,
        };
        if let Some(item) = map_group(
            &group,
            Some(TurnContext {
                id: turn_id,
                status,
            }),
        ) {
            mapped.insert(id.clone(), item);
        }
    }
    Ok(mapped)
}

fn rows_by_id(items: &[ItemView]) -> BTreeMap<&str, Vec<&ItemView>> {
    let mut by_id: BTreeMap<&str, Vec<&ItemView>> = BTreeMap::new();
    for row in items {
        by_id.entry(&row.item_id).or_default().push(row);
    }
    by_id
}

async fn opening_turn(
    store: &dyn SwarmStore,
    logical_id: &str,
    statuses: &mut BTreeMap<String, Option<TurnStatus>>,
    id: &str,
    has_turn: bool,
    has_output: bool,
) -> Result<Option<String>, SwarmError> {
    let candidate = turn_id_for_item(id);
    // 有明确边界时无需查询持久 turn；否则只有持久 opener 能把 steer 判为新 turn。
    let existing = has_turn
        && !has_output
        && turn_status(store, logical_id, statuses, &candidate)
            .await?
            .is_some();
    Ok(user_opens_turn(has_turn, has_output, existing).then_some(candidate))
}

async fn turn_status(
    store: &dyn SwarmStore,
    logical_id: &str,
    statuses: &mut BTreeMap<String, Option<TurnStatus>>,
    turn_id: &str,
) -> Result<Option<TurnStatus>, SwarmError> {
    match statuses.entry(turn_id.to_owned()) {
        Entry::Occupied(entry) => Ok(*entry.get()),
        Entry::Vacant(entry) => {
            let status = store
                .swarm_get_turn(logical_id, turn_id)
                .await
                .map_err(|error| store_failure("get_turn", error))?
                .map(|row| row.status);
            Ok(*entry.insert(status))
        }
    }
}

fn reconcile_calls(data: &mut [OfficialSessionItem], order: ItemOrder) {
    let mut outputs = BTreeMap::new();
    let mut record_output = |item: &OfficialSessionItem| {
        if let OfficialSessionItem::FunctionCallOutput {
            turn_id,
            call_id,
            status,
            ..
        } = item
        {
            outputs
                .entry(turn_id.clone())
                .or_insert_with(BTreeMap::new)
                .entry(call_id.clone())
                .or_insert(*status);
        }
    };
    match order {
        ItemOrder::Asc => data.iter().rev().for_each(&mut record_output),
        ItemOrder::Desc => data.iter().for_each(&mut record_output),
    }
    for item in data.iter_mut() {
        if let OfficialSessionItem::FunctionCall {
            turn_id,
            call_id,
            status,
            ..
        } = item
        {
            if let Some(output_status) = outputs.get(turn_id).and_then(|calls| calls.get(call_id)) {
                *status = *output_status;
            }
        }
    }
}

#[cfg(test)]
#[path = "official_items_test.rs"]
mod tests;
