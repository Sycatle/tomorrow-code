//! A list the user chooses from, over the conversation: the models of `/model`, the sessions of
//! `/resume`, the levels of `/effort`. Typing narrows it, the arrows move in it, Enter chooses and Esc leaves.

use std::collections::HashMap;

use tmrw_provider::Effort;

use crate::fuzzy::{self, Query};

/// What choosing an item does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Choice {
    Model(String),
    Session(String),
    Effort(Effort),
    /// A command or a skill of the palette, by its name.
    Command(String),
    /// The folded row of the sessions finished today: the list opens again with them, in the
    /// palette or in `/resume`.
    Unfold {
        palette: bool,
    },
    /// `/rewind`: the prompt to go back before, counted from the last one (1).
    RewindPoint(usize),
    /// `/rewind`: what to restore from before that prompt.
    Rewind {
        back: usize,
        conversation: bool,
        code: bool,
    },
    /// `/tasks`: the background task at this index of the session's.
    Task(usize),
    /// `/tasks`: stop every background task.
    StopTasks,
    /// `/export`: the conversation to the clipboard.
    ExportClipboard,
    /// `/export`: the conversation to a file of the project.
    ExportFile,
    /// `/theme`: the theme of this name.
    Theme(String),
    /// Leave things as they are.
    NeverMind,
    /// Accept the auto mode, on its screen of accord.
    AcceptAuto,
    /// Switch to this model, which a `PreModelSwitch` hook asked to confirm.
    ConfirmSwitch(String),
    /// A prompt typed earlier, back into the input (Ctrl+R).
    Prompt(String),
    /// `/add-dir <path>`: the directory added for this session, or remembered in the local
    /// settings too.
    AddDir {
        path: String,
        remember: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Item {
    pub choice: Choice,
    pub label: String,
    /// What is said beside the label, dimmed.
    pub detail: String,
    /// The one the session uses now.
    pub current: bool,
}

impl Item {
    pub fn new(choice: Choice, label: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            choice,
            label: label.into(),
            detail: detail.into(),
            current: false,
        }
    }

    #[must_use]
    pub fn current(mut self) -> Self {
        self.current = true;
        self
    }
}

/// A row to draw: the item, and whether the cursor is on it.
pub(crate) type Row<'a> = (&'a Item, bool);

#[derive(Debug)]
pub(crate) struct Picker {
    title: String,
    items: Vec<Item>,
    /// `items` lowercased, to match.
    lower: Vec<String>,
    filter: String,
    /// The indices of the items that match, best first.
    shown: Vec<usize>,
    /// The cursor, among `shown`.
    selected: usize,
    /// The first row drawn.
    top: usize,
    /// `/model`: the efforts of each model, which ←→ choose among, and the one chosen.
    efforts: Option<(Efforts, Option<Effort>)>,
    /// A line under the search field: in `/theme`, whether the code is coloured.
    note: Option<String>,
}

/// The efforts each model offers, by model.
type Efforts = HashMap<String, Vec<Effort>>;

impl Picker {
    /// The cursor starts on the current item when there is one.
    pub fn new(title: impl Into<String>, items: Vec<Item>) -> Self {
        let lower = items
            .iter()
            .map(|item| fuzzy::lower(&format!("{} {}", item.label, item.detail)))
            .collect();
        let mut picker = Self {
            title: title.into(),
            items,
            lower,
            filter: String::new(),
            shown: Vec::new(),
            selected: 0,
            top: 0,
            efforts: None,
            note: None,
        };
        picker.refilter();
        picker.selected = picker
            .shown
            .iter()
            .position(|at| picker.items[*at].current)
            .unwrap_or(0);
        picker
    }

    #[must_use]
    pub fn with_note(mut self, note: String) -> Self {
        self.note = Some(note);
        self
    }

    pub fn set_note(&mut self, note: String) {
        self.note = Some(note);
    }

    pub fn note(&self) -> Option<&str> {
        self.note.as_deref()
    }

    /// `/model`: ←→ choose the effort among those of the model under the cursor, from `current`.
    #[must_use]
    pub fn with_efforts(
        mut self,
        efforts: HashMap<String, Vec<Effort>>,
        current: Option<Effort>,
    ) -> Self {
        self.efforts = Some((efforts, current));
        self
    }

    /// The efforts of the model under the cursor and the one chosen, when the list has them.
    pub fn effort(&self) -> Option<(&[Effort], Option<Effort>)> {
        let (efforts, chosen) = self.efforts.as_ref()?;
        let Some(Choice::Model(model)) = self.chosen() else {
            return None;
        };
        let levels = efforts.get(model).map_or(&[][..], Vec::as_slice);
        let chosen = chosen
            .filter(|effort| levels.contains(effort))
            .or_else(|| levels.last().copied());
        Some((levels, chosen))
    }

    /// ← (`up` false) or → moves the effort of the model under the cursor.
    pub fn shift_effort(&mut self, up: bool) {
        let Some((levels, chosen)) = self.effort() else {
            return;
        };
        let Some(at) = chosen.and_then(|chosen| levels.iter().position(|level| *level == chosen))
        else {
            return;
        };
        let at = match up {
            true => (at + 1).min(levels.len() - 1),
            false => at.saturating_sub(1),
        };
        let next = levels[at];
        if let Some((_, chosen)) = self.efforts.as_mut() {
            *chosen = Some(next);
        }
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn filter(&self) -> &str {
        &self.filter
    }

    /// How many items match what is typed.
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.shown.len()
    }

    pub fn is_empty(&self) -> bool {
        self.shown.is_empty()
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

    /// The choice under the cursor; `None` when nothing matches.
    pub fn chosen(&self) -> Option<&Choice> {
        self.shown
            .get(self.selected)
            .map(|at| &self.items[*at].choice)
    }

    /// The rows that fit `height`, scrolled so that the cursor is among them.
    pub fn window(&mut self, height: usize) -> Vec<Row<'_>> {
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
            .map(|(row, at)| (&self.items[*at], row == self.selected))
            .collect()
    }

    fn refilter(&mut self) {
        let query = Query::new(&self.filter);
        let mut scored: Vec<(i32, usize)> = self
            .lower
            .iter()
            .enumerate()
            .filter_map(|(at, lower)| query.score(lower).map(|score| (score, at)))
            .collect();
        // Stable: the order of the list is kept among equals.
        scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        self.shown = scored.into_iter().map(|(_, at)| at).collect();
        self.selected = 0;
        self.top = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn models() -> Picker {
        Picker::new(
            "Model",
            vec![
                Item::new(
                    Choice::Model("claude-opus-4-5".into()),
                    "claude-opus-4-5",
                    "",
                ),
                Item::new(
                    Choice::Model("claude-sonnet-4-5".into()),
                    "claude-sonnet-4-5",
                    "",
                )
                .current(),
                Item::new(
                    Choice::Model("claude-haiku-4-5".into()),
                    "claude-haiku-4-5",
                    "",
                ),
            ],
        )
    }

    fn chosen(picker: &Picker) -> Option<String> {
        match picker.chosen()? {
            Choice::Model(name) | Choice::Session(name) | Choice::Command(name) => {
                Some(name.clone())
            }
            Choice::Effort(effort) => Some(effort.as_str().to_owned()),
            _ => None,
        }
    }

    #[test]
    fn the_cursor_starts_on_the_current_item_and_stays_in_the_list() {
        let mut picker = models();
        assert_eq!(chosen(&picker).as_deref(), Some("claude-sonnet-4-5"));

        picker.down();
        picker.down();
        assert_eq!(chosen(&picker).as_deref(), Some("claude-haiku-4-5"));
        picker.up();
        picker.up();
        picker.up();
        assert_eq!(chosen(&picker).as_deref(), Some("claude-opus-4-5"));
    }

    #[test]
    fn typing_narrows_the_list_and_backspace_widens_it() {
        let mut picker = models();

        "hai".chars().for_each(|ch| picker.type_char(ch));
        assert_eq!(picker.len(), 1);
        assert_eq!(chosen(&picker).as_deref(), Some("claude-haiku-4-5"));

        picker.type_char('z');
        assert_eq!(picker.len(), 0);
        assert_eq!(picker.chosen(), None);

        for _ in 0..4 {
            picker.backspace();
        }
        assert_eq!(picker.filter(), "");
        assert_eq!(picker.len(), 3);
        assert_eq!(
            chosen(&picker).as_deref(),
            Some("claude-opus-4-5"),
            "list order kept"
        );
    }

    #[test]
    fn the_window_follows_the_cursor() {
        let items = (0..30)
            .map(|n| Item::new(Choice::Session(format!("s{n}")), format!("session {n}"), ""))
            .collect();
        let mut picker = Picker::new("Resume", items);
        assert_eq!(picker.window(5).len(), 5);

        for _ in 0..12 {
            picker.down();
        }
        let rows = picker.window(5);
        assert_eq!(rows.len(), 5);
        assert_eq!(rows[4].0.label, "session 12");
        assert!(rows[4].1, "the cursor is the last row shown");

        for _ in 0..40 {
            picker.down();
        }
        assert_eq!(chosen(&picker).as_deref(), Some("s29"));
        for _ in 0..40 {
            picker.up();
        }
        assert_eq!(picker.window(5)[0].0.label, "session 0");
    }
}
