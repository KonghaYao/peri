use crate::kit::acp_events::{SessionPhase, fold::apply_fold_pass};
use crate::kit::tui_render_unit::{TuiSubAgentGroup, common_render_prefix};
use std::collections::{HashMap, HashSet};

use super::{
    BodyGapGroupCache, FoldKey, FoldState, GROUP_CUT_CAP, GroupCut, GroupCutAnchor, TuiRenderUnit,
    build_collapsed_group, is_body_unit,
};
use crate::kit::tui_render_unit::history_overlap;

/// 重建 `[input_base..]` 后缀的分组输出（追加到 `grouped`，切点追加到 `cuts`）。
pub(super) fn rebuild_grouped_suffix(
    suffix: im::Vector<TuiRenderUnit>,
    input_base: usize,
    grouped: &mut im::Vector<TuiRenderUnit>,
    cuts: &mut Vec<GroupCut>,
    overrides: &std::collections::HashMap<FoldKey, FoldState>,
    detail_hashes: &std::collections::HashSet<u64>,
) {
    // 单游标推进：正文段与过程段共享同一个迭代器，避免对每段重复 skip 开头。
    let mut iter = suffix.iter().enumerate().peekable();
    while let Some((offset, unit)) = iter.next() {
        if is_body_unit(unit, detail_hashes) {
            grouped.push_back(unit.clone());
            // 正文逐条透传：每个边界都是稳定切点，尾部变化时可就近复用前缀。
            cuts.push(GroupCut {
                input: input_base + offset + 1,
                output: grouped.len(),
                anchor: GroupCutAnchor::AfterBody,
            });
            continue;
        }
        let mut run = vec![unit.clone()];
        let mut consumed = offset + 1;
        while let Some((next_offset, next)) = iter.peek() {
            if is_body_unit(next, detail_hashes) {
                break;
            }
            run.push((**next).clone());
            consumed = next_offset + 1;
            iter.next();
        }
        cuts.push(GroupCut {
            input: input_base + offset,
            output: grouped.len(),
            anchor: GroupCutAnchor::AfterBody,
        });
        grouped.push_back(build_collapsed_group(run, overrides));
        cuts.push(GroupCut {
            input: input_base + consumed,
            output: grouped.len(),
            anchor: GroupCutAnchor::AfterGroup,
        });
    }
}

/// A body closes a process group on either side. Regroup only through the seam; the
/// remainder, including the live tail's Working marker, still has the same inputs.
pub(super) fn group_prepended_page(
    cached: &BodyGapGroupCache,
    input: &im::Vector<TuiRenderUnit>,
    overrides: &std::collections::HashMap<FoldKey, FoldState>,
    detail_hashes: &std::collections::HashSet<u64>,
) -> Option<(im::Vector<TuiRenderUnit>, Vec<GroupCut>)> {
    let run = history_overlap(&cached.input, input);
    if run.len == 0
        || run.old_start + run.len != cached.input.len()
        || run.new_start + run.len != input.len()
    {
        return None;
    }
    let mut old_output = 0;
    let mut in_group = false;
    let mut old_body = 0;
    for (slot, unit) in cached.input.iter().enumerate() {
        let body = is_body_unit(unit, detail_hashes);
        if slot >= run.old_start && body {
            old_body = slot;
            break;
        }
        old_output += usize::from(body || !in_group);
        in_group = !body;
        old_body = slot + 1;
    }
    if old_body == cached.input.len() {
        return None;
    }
    let new_body = run.new_start + (old_body - run.old_start);
    let mut before = input.clone();
    before.split_off(new_body);
    let mut grouped = im::Vector::new();
    let mut cuts = Vec::new();
    rebuild_grouped_suffix(before, 0, &mut grouped, &mut cuts, overrides, detail_hashes);
    let new_output = grouped.len();
    grouped = crate::kit::tui_render_unit::prepend_units(
        grouped,
        cached.grouped.clone().split_off(old_output),
    );
    cuts.extend(
        cached
            .cuts
            .iter()
            .filter(|cut| cut.input > old_body)
            .map(|cut| GroupCut {
                input: new_body + (cut.input - old_body),
                output: new_output + (cut.output - old_output),
                anchor: cut.anchor,
            }),
    );
    if cuts.len() > GROUP_CUT_CAP {
        cuts.drain(..cuts.len() - GROUP_CUT_CAP);
    }
    Some((grouped, cuts))
}

/// A local fold edit invalidates an output slot. A stream update invalidates an
/// input unit. Reuse only cuts before both, and reopen the tail if its run grew.
pub(super) fn reusable_prefix(
    grouped: &im::Vector<TuiRenderUnit>,
    cuts: &[GroupCut],
    input: &im::Vector<TuiRenderUnit>,
    stable: usize,
    dirty_slot: usize,
    details: &HashSet<u64>,
) -> (usize, im::Vector<TuiRenderUnit>, Vec<GroupCut>) {
    let Some(index) = cuts.iter().rposition(|cut| {
        cut.input <= stable
            && cut.output <= dirty_slot
            && super::cut_stable(cut.anchor, input, cut.input, details)
    }) else {
        return (0, im::Vector::new(), Vec::new());
    };
    let cut = cuts[index];
    let mut prefix = grouped.clone();
    prefix.truncate(cut.output);
    (cut.input, prefix, cuts[..=index].to_vec())
}

pub(super) fn regroup(
    suffix: im::Vector<TuiRenderUnit>,
    base: usize,
    grouped: &mut im::Vector<TuiRenderUnit>,
    cuts: &mut Vec<GroupCut>,
    overrides: &HashMap<FoldKey, FoldState>,
    details: &HashSet<u64>,
    running: bool,
) -> usize {
    let changed_from = grouped.len();
    rebuild_grouped_suffix(suffix, base, grouped, cuts, overrides, details);
    if cuts.len() > GROUP_CUT_CAP {
        cuts.drain(..cuts.len() - GROUP_CUT_CAP);
    }
    super::mark_working_group(grouped, changed_from, running)
}

/// Child transcripts have their own fold overrides and stream lifetime. Keep the
/// raw input and cuts local so opening a panel cannot displace chat's history cache.
#[derive(Default)]
pub(crate) struct DetailProjection {
    raw: im::Vector<TuiRenderUnit>,
    cuts: Vec<GroupCut>,
    running: bool,
    language: u64,
}

impl DetailProjection {
    /// Returns the grouped stable prefix and whether the underlying transcript changed.
    pub(crate) fn update(
        &mut self,
        group: &TuiSubAgentGroup,
        language: u64,
        dirty_slot: Option<usize>,
        folds: &mut HashMap<FoldKey, FoldState>,
        grouped: &mut im::Vector<TuiRenderUnit>,
    ) -> (usize, bool) {
        let input = &group.view_models;
        let stable = common_render_prefix(&self.raw, input);
        let incoming = stable != self.raw.len() || stable != input.len();
        let reset = self.running != group.is_running || self.language != language;
        if !incoming && !reset && dirty_slot.is_none() {
            return (grouped.len(), false);
        }
        // Parent history detail targets belong to a different transcript.
        let details = HashSet::new();
        let (base, mut next, mut cuts) = reusable_prefix(
            grouped,
            &self.cuts,
            input,
            if reset { 0 } else { stable },
            dirty_slot.unwrap_or(usize::MAX),
            &details,
        );
        let mut suffix = input.skip(base);
        let phase = if group.is_running {
            SessionPhase::PromptRunning
        } else {
            SessionPhase::Idle
        };
        apply_fold_pass(&mut suffix, phase, folds);
        regroup(
            suffix,
            base,
            &mut next,
            &mut cuts,
            folds,
            &details,
            group.is_running,
        );
        let unchanged = common_render_prefix(grouped, &next);
        if !folds.is_empty() && unchanged < grouped.len() {
            let mut removed = HashSet::new();
            visit_keys(grouped, unchanged, |key| {
                if folds.contains_key(&key) {
                    removed.insert(key);
                }
            });
            visit_keys(&next, unchanged, |key| {
                removed.remove(&key);
            });
            for key in removed {
                folds.remove(&key);
            }
        }
        self.raw = input.clone();
        self.cuts = cuts;
        self.running = group.is_running;
        self.language = language;
        *grouped = next;
        (unchanged, incoming)
    }
}

fn visit_keys(items: &im::Vector<TuiRenderUnit>, start: usize, mut visit: impl FnMut(FoldKey)) {
    for index in start..items.len() {
        let item = &items[index];
        if let Some(key) = FoldKey::of(item) {
            visit(key);
        }
        if let TuiRenderUnit::TuiCollapsedGroup(group) = item {
            for key in group.view_models.iter().filter_map(FoldKey::of) {
                visit(key);
            }
        }
    }
}
