//! The wrapped lines of each entry of the conversation, kept between frames.

use ratatui::text::Line;

#[derive(Debug)]
struct Slot {
    width: usize,
    revision: u64,
    lines: Vec<Line<'static>>,
}

/// One slot per entry. A slot is rebuilt only when the width or the revision of its entry no
/// longer matches, so a frame costs the lines it shows rather than the whole history.
#[derive(Debug, Default)]
pub struct LineCache {
    slots: Vec<Option<Slot>>,
}

impl LineCache {
    /// Makes the slot of entry `at` current, building it with `build` if it is stale, and returns
    /// how many lines it holds.
    pub fn fit(
        &mut self,
        at: usize,
        width: usize,
        revision: u64,
        build: impl FnOnce() -> Vec<Line<'static>>,
    ) -> usize {
        if self.slots.len() <= at {
            self.slots.resize_with(at + 1, || None);
        }
        let slot = &mut self.slots[at];
        match slot {
            Some(slot) if slot.width == width && slot.revision == revision => slot.lines.len(),
            _ => {
                let lines = build();
                let len = lines.len();
                *slot = Some(Slot {
                    width,
                    revision,
                    lines,
                });
                len
            }
        }
    }

    /// The lines of entry `at` as of the last [`fit`](Self::fit); empty for an entry never fitted.
    /// The text of the entry `at` as the screen last drew it, without the trailing blank rows.
    pub fn text(&self, at: usize) -> String {
        let rows: Vec<String> = self
            .lines(at)
            .iter()
            .map(|line| line.to_string().trim_end().to_owned())
            .collect();
        rows.join("\n").trim_end().to_owned()
    }

    pub fn lines(&self, at: usize) -> &[Line<'static>] {
        self.slots
            .get(at)
            .and_then(Option::as_ref)
            .map_or(&[], |slot| &slot.lines)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    fn lines(count: usize) -> Vec<Line<'static>> {
        vec![Line::from("x"); count]
    }

    #[test]
    fn a_slot_is_built_once_while_nothing_changes() {
        let mut cache = LineCache::default();
        let builds = Cell::new(0);
        let build = || {
            builds.set(builds.get() + 1);
            lines(2)
        };

        assert_eq!(cache.fit(0, 80, 0, build), 2);
        assert_eq!(cache.fit(0, 80, 0, build), 2);

        assert_eq!(builds.get(), 1);
        assert_eq!(cache.lines(0).len(), 2);
    }

    #[test]
    fn a_new_width_or_revision_rebuilds_only_that_slot() {
        let mut cache = LineCache::default();
        let builds = Cell::new(0);
        let build = |count| {
            builds.set(builds.get() + 1);
            lines(count)
        };
        cache.fit(0, 80, 0, || build(1));
        cache.fit(1, 80, 0, || build(1));
        assert_eq!(builds.get(), 2);

        cache.fit(0, 80, 0, || build(1));
        cache.fit(1, 80, 1, || build(3));
        assert_eq!(builds.get(), 3, "the revision of entry 1 changed");
        assert_eq!(cache.lines(1).len(), 3);

        cache.fit(0, 40, 0, || build(1));
        cache.fit(1, 40, 1, || build(3));
        assert_eq!(builds.get(), 5, "a new width rebuilds every slot");
    }

    #[test]
    fn an_entry_never_fitted_has_no_lines() {
        assert!(LineCache::default().lines(7).is_empty());
    }
}
