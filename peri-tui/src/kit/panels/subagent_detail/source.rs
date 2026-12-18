//! Reuse the resolved occurrence while animation or layout changes without a publication.
use std::collections::HashMap;

use super::navigation;
use super::sub_agent_detail_panel::{live_task_for, project_live_detail};
use crate::kit::atoms::{BgDisplayEntry, BgLiveDetail, BgLiveStatus, ViewModelsSnapshot};
use crate::kit::tui_render_unit::{
    SubAgentProjection, TuiRenderUnit, TuiSubAgentGroup, find_subagent_group_in_view_models,
};

#[derive(Default)]
pub(super) struct GroupSelection {
    selected: Option<String>,
    snapshot_generation: Option<u64>,
    live: Option<LiveRevision>,
    group: Option<TuiSubAgentGroup>,
    projection: SubAgentProjection,
    pub(super) running_tool_starts: Option<std::sync::Arc<HashMap<String, peri_time::Instant>>>,
}

struct LiveRevision {
    owner: String,
    revision: u64,
    status: BgLiveStatus,
    omitted: bool,
    nested: im::Vector<TuiRenderUnit>,
}

impl LiveRevision {
    fn matches(&self, owner: &str, detail: &BgLiveDetail) -> bool {
        self.owner == owner
            && self.revision == detail.preview_updated
            && self.status == detail.status
            && self.omitted == detail.preview_omitted
            && ((self.nested.is_empty() && detail.nested_units.is_empty())
                || self.nested.ptr_eq(&detail.nested_units))
    }
}

impl GroupSelection {
    pub(super) fn resolve(
        &mut self,
        snapshot: &ViewModelsSnapshot,
        live: &HashMap<String, BgLiveDetail>,
        display: &[BgDisplayEntry],
        selected: Option<&str>,
    ) -> Option<&TuiSubAgentGroup> {
        let id = selected?;
        let previous_owner = self.live.as_ref().map(|record| record.owner.as_str());
        let direct = live_task_for(live, display, id, previous_owner);
        let legacy = direct.is_some_and(|(key, detail)| {
            key != id && detail.subagent_instance_id.as_deref() != Some(id)
        });
        let ancestor = (direct.is_none() || legacy)
            .then(|| {
                navigation::background_ancestor(|parent| {
                    live_task_for(live, display, parent, previous_owner)
                })
            })
            .flatten();
        let task = direct.filter(|_| ancestor.is_none());
        let detail = task.or(ancestor);
        let generation = (task.is_none() || legacy).then_some(snapshot.generation);
        let same_live = match (&self.live, detail) {
            (Some(previous), Some((owner, detail))) => previous.matches(owner, detail),
            (None, None) => true,
            _ => false,
        };
        // A periodic task snapshot can update its label without publishing any child entries.
        let metadata_current = match (task, &self.group) {
            (Some((owner, detail)), Some(group)) if group.instance_id == owner => {
                group.agent_name == detail.agent_name.as_deref().unwrap_or(&detail.summary)
                    && group.agent_id == detail.agent_id.as_deref().unwrap_or(id)
                    && group.is_error == detail.subagent_is_error
                    && group.error_reason == detail.subagent_result
                    // Live task details are always background; a cached foreground
                    // group must not be reused for the same occurrence.
                    && group.is_background
            }
            _ => true,
        };
        if self.selected.as_deref() != Some(id)
            || self.snapshot_generation != generation
            || !same_live
            || !metadata_current
        {
            // A precise occurrence in either transcript wins over a legacy agent-ID alias.
            let from_units = if task.is_none() || legacy {
                ancestor
                    .and_then(|(_, detail)| {
                        find_subagent_group_in_view_models(&detail.nested_units, id)
                    })
                    .or_else(|| find_subagent_group_in_view_models(&snapshot.items, id))
                    .filter(|group| task.is_none() || group.instance_id == id)
            } else {
                None
            };
            let projected = task.filter(|_| from_units.is_none());
            if previous_owner != projected.map(|(owner, _)| owner) {
                self.projection = SubAgentProjection::default();
            }
            self.running_tool_starts = projected.and_then(|(_, detail)| {
                let starts: HashMap<_, _> = detail
                    .tool_cards
                    .iter()
                    .filter(|tool| tool.output_summary.is_none())
                    .map(|tool| (tool.tool_id.clone(), tool.started_at))
                    .collect();
                (!starts.is_empty()).then(|| std::sync::Arc::new(starts))
            });
            self.group = if let Some((owner, detail)) = projected {
                let previous = self
                    .live
                    .as_ref()
                    .filter(|before| before.owner == owner)
                    .map(|before| &before.nested);
                Some(project_live_detail(
                    owner,
                    detail,
                    id,
                    &mut self.projection,
                    previous,
                ))
            } else {
                from_units.cloned()
            };
            self.selected = Some(id.to_owned());
            self.snapshot_generation = generation;
            self.live = detail.map(|(owner, detail)| LiveRevision {
                owner: owner.to_owned(),
                revision: detail.preview_updated,
                status: detail.status,
                omitted: detail.preview_omitted,
                nested: detail.nested_units.clone(),
            });
        }
        self.group.as_ref()
    }
}
