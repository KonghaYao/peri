//! Sorted, disjoint runs of checked indices, plus a tentative Shift range.
//! Shrinking that range restores any independent selections underneath it.

use std::ops::Range;

#[derive(Default, Debug, Clone)]
pub(super) struct Ranges {
    runs: Vec<Range<usize>>,
    active: Range<usize>,
}

impl Ranges {
    pub(super) fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        let Range { start, end } = self.active;
        let after = self.runs.partition_point(|r| r.end <= end);
        self.runs
            .iter()
            .take_while(move |r| r.start < start)
            .flat_map(move |r| r.start..r.end.min(start))
            .chain(self.active.clone())
            .chain(
                self.runs[after..]
                    .iter()
                    .flat_map(move |r| r.start.max(end)..r.end),
            )
    }

    pub(super) fn contains(&self, index: usize) -> bool {
        let i = self.runs.partition_point(|r| r.end <= index);
        self.active.contains(&index) || self.runs.get(i).is_some_and(|r| r.contains(&index))
    }

    pub(super) fn extend_to(&mut self, anchor: usize, index: usize) {
        self.active = anchor.min(index)..anchor.max(index).saturating_add(1);
    }

    pub(super) fn insert(&mut self, mut range: Range<usize>) {
        if range.is_empty() {
            return;
        }
        let first = self.runs.partition_point(|r| r.end < range.start);
        let end = self.runs.partition_point(|r| r.start <= range.end);
        if first < end {
            range.start = range.start.min(self.runs[first].start);
            range.end = range.end.max(self.runs[end - 1].end);
        }
        self.runs.splice(first..end, [range]);
    }

    pub(super) fn toggle(&mut self, index: usize) {
        let active = std::mem::take(&mut self.active);
        self.insert(active);
        let i = self.runs.partition_point(|r| r.end <= index);
        let next = index.saturating_add(1);
        if let Some(run) = self.runs.get(i).cloned().filter(|r| r.contains(&index)) {
            let sides = [run.start..index, next..run.end];
            self.runs
                .splice(i..=i, sides.into_iter().filter(|r| !r.is_empty()));
        } else {
            self.insert(index..next);
        }
    }

    pub(super) fn select_only(&mut self, index: usize) {
        self.runs.clear();
        self.active = index..index.saturating_add(1);
    }

    pub(super) fn truncate(&mut self, count: usize) {
        self.active = self.active.start.min(count)..self.active.end.min(count);
        self.runs
            .truncate(self.runs.partition_point(|r| r.start < count));
        if let Some(last) = self.runs.last_mut() {
            last.end = last.end.min(count);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggling_inside_a_large_shift_selection_splits_only_one_run() {
        let mut selected = Ranges::default();
        selected.extend_to(0, 999_999_999);
        selected.toggle(100);
        assert_eq!(selected.runs, [0..100, 101..1_000_000_000]);
        selected.toggle(100);
        assert_eq!(selected.runs.len(), 1);
        assert_eq!(selected.runs[0], 0..1_000_000_000);
    }
}
