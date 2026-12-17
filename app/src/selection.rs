use std::collections::BTreeSet;

#[derive(Default)]
pub struct Selection {
    pub cursor: usize,
    anchor: usize,
    selected: BTreeSet<i64>,
}

impl Selection {
    pub fn contains(&self, id: i64) -> bool {
        self.selected.contains(&id)
    }

    pub fn update(&mut self, ids: &[i64], index: usize, control: bool, shift: bool) {
        let Some(&id) = ids.get(index) else { return };
        if shift {
            if !control {
                self.selected.clear();
            }
            let start = self.anchor.min(index);
            let end = self.anchor.max(index);
            self.selected.extend(ids[start..=end].iter().copied());
        } else {
            self.anchor = index;
            if !control {
                self.selected.clear();
            }
            if !self.selected.insert(id) {
                self.selected.remove(&id);
            }
        }
        self.cursor = index;
    }

    pub fn select_all(&mut self, ids: impl IntoIterator<Item = i64>) {
        self.selected = ids.into_iter().collect();
    }

    pub fn refresh(&mut self, previous: &[i64], current: &[i64], reset: bool) {
        let index_of = |index| {
            previous
                .get(index)
                .and_then(|id| current.iter().position(|other| other == id))
        };
        if reset || current.is_empty() {
            *self = Self::default();
            self.selected.extend(current.first());
        } else {
            let had_selection = !self.selected.is_empty();
            self.cursor = index_of(self.cursor).unwrap_or(0);
            self.anchor = index_of(self.anchor).unwrap_or(self.cursor);
            self.selected.retain(|id| current.contains(id));
            if had_selection && self.selected.is_empty() {
                self.selected.insert(current[self.cursor]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supports_range_toggle_select_all_and_refresh() {
        let mut selection = Selection::default();
        let ids = [10, 20, 30, 40, 50];
        selection.refresh(&[], &ids, true);
        assert_eq!(selection.selected, BTreeSet::from([10]));
        selection.update(&ids, 2, true, false);
        assert_eq!(selection.selected, BTreeSet::from([10, 30]));
        selection.update(&ids, 4, false, true);
        assert_eq!(selection.selected, BTreeSet::from([30, 40, 50]));
        selection.update(&ids, 0, false, true);
        assert_eq!(selection.selected, BTreeSet::from([10, 20, 30]));
        selection.update(&ids, 0, true, false);
        assert_eq!(selection.selected, BTreeSet::from([20, 30]));
        selection.select_all(ids);
        let updated = [60, 10, 20, 30, 50];
        selection.refresh(&ids, &updated, false);
        assert_eq!(selection.selected, BTreeSet::from([10, 20, 30, 50]));
        assert_eq!(selection.cursor, 1);
        selection.refresh(&updated, &[60, 50], true);
        assert_eq!(selection.selected, BTreeSet::from([60]));
    }
}
