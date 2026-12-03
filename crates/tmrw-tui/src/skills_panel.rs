//! The dialog of `/skills`, as Claude Code 2.1.330 shows it: the skills of the session, the most
//! costly first, a search field, and the visibility of each, which ←→ change and Enter saves in
//! the project's `skillOverrides`.

use crate::fuzzy::{self, Query};
use crate::skills::{Shown, SkillRow};

/// Said when a plugin skill's visibility is to change.
pub(crate) const PLUGIN_MANAGED: &str = "Plugin skills are managed via /plugin";

#[derive(Debug)]
pub(crate) struct SkillsPanel {
    rows: Vec<SkillRow>,
    /// The visibility each row was opened with, to tell what changed.
    opened: Vec<Shown>,
    filter: String,
    /// The indices of the rows that match, in the order of `rows`.
    shown: Vec<usize>,
    selected: usize,
    top: usize,
    /// A line under the list, such as why a plugin skill does not change.
    message: Option<&'static str>,
}

impl SkillsPanel {
    /// The rows, sorted by tokens, the most costly first.
    pub fn new(mut rows: Vec<SkillRow>) -> Self {
        rows.sort_by(|a, b| b.tokens.cmp(&a.tokens).then_with(|| a.name.cmp(&b.name)));
        let opened = rows.iter().map(|row| row.shown).collect();
        let mut panel = Self {
            rows,
            opened,
            filter: String::new(),
            shown: Vec::new(),
            selected: 0,
            top: 0,
            message: None,
        };
        panel.refilter();
        panel
    }

    pub fn filter(&self) -> &str {
        &self.filter
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn message(&self) -> Option<&'static str> {
        self.message
    }

    pub fn type_char(&mut self, ch: char) {
        if !ch.is_control() {
            self.filter.push(ch);
            self.refilter();
        }
    }

    pub fn backspace(&mut self) {
        if self.filter.pop().is_some() {
            self.refilter();
        }
    }

    pub fn up(&mut self) {
        self.selected = self.selected.saturating_sub(1);
    }

    pub fn down(&mut self) {
        self.selected = (self.selected + 1).min(self.shown.len().saturating_sub(1));
    }

    /// Moves the visibility of the skill under the cursor one step, `forward` toward `off`.
    pub fn cycle(&mut self, forward: bool) {
        let Some(&at) = self.shown.get(self.selected) else {
            return;
        };
        let row = &mut self.rows[at];
        if row.plugin {
            self.message = Some(PLUGIN_MANAGED);
            return;
        }
        self.message = None;
        row.shown = row.shown.step(forward);
    }

    /// The skills whose visibility changed since the dialog opened.
    pub fn changes(&self) -> Vec<(String, Shown)> {
        self.rows
            .iter()
            .zip(&self.opened)
            .filter(|(row, opened)| row.shown != **opened)
            .map(|(row, _)| (row.name.clone(), row.shown))
            .collect()
    }

    /// The rows that fit `height`, scrolled so that the cursor is among them, with whether the
    /// cursor is on each.
    pub fn window(&mut self, height: usize) -> Vec<(&SkillRow, bool)> {
        let height = height.max(1);
        if self.selected < self.top {
            self.top = self.selected;
        } else if self.selected >= self.top + height {
            self.top = self.selected + 1 - height;
        }
        self.shown
            .iter()
            .enumerate()
            .skip(self.top)
            .take(height)
            .map(|(row, at)| (&self.rows[*at], row == self.selected))
            .collect()
    }

    pub fn is_empty(&self) -> bool {
        self.shown.is_empty()
    }

    fn refilter(&mut self) {
        let query = Query::new(&self.filter);
        self.shown = self
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| {
                query
                    .score(&fuzzy::lower(&format!("{} {}", row.name, row.source)))
                    .is_some()
            })
            .map(|(at, _)| at)
            .collect();
        self.selected = 0;
        self.top = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(name: &str, tokens: usize, plugin: bool) -> SkillRow {
        SkillRow {
            name: name.into(),
            source: if plugin { "plugin" } else { "project" }.into(),
            tokens,
            shown: Shown::On,
            plugin,
        }
    }

    #[test]
    fn the_rows_go_by_tokens_and_a_change_is_kept_until_saved() {
        let mut panel = SkillsPanel::new(vec![
            row("small", 3, false),
            row("big", 40, false),
            row("tool:x", 9, true),
        ]);
        let names: Vec<_> = panel
            .window(9)
            .iter()
            .map(|(r, _)| r.name.clone())
            .collect();
        assert_eq!(names, ["big", "tool:x", "small"]);

        panel.cycle(true);
        panel.down();
        panel.cycle(true);
        assert_eq!(panel.message(), Some(PLUGIN_MANAGED));
        assert_eq!(panel.changes(), [("big".to_owned(), Shown::NameOnly)]);

        panel.type_char('z');
        assert!(panel.is_empty());
    }
}
