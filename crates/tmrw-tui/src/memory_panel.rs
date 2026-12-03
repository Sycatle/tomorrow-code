//! The dialog of `/memory`, as Claude Code 2.1.330 shows it: the Auto-memory toggle, the
//! instruction files of the session (the user's and the project's `CLAUDE.md` even before they
//! exist, the @-imported ones under their importer), then the folders of the auto memory and of
//! the agents' memories. Enter opens a file in the editor, created if it is missing, or a folder
//! with the opener of the system.

use std::path::PathBuf;

/// What the host gives the `/memory` dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryDialog {
    pub auto_memory: AutoMemoryToggle,
    /// The Auto-dream row: `None` when the session has no auto memory.
    pub auto_dream: Option<AutoDreamRow>,
    /// The instruction files, in the order of the context message.
    pub files: Vec<MemoryRow>,
    /// The folders: the auto memory's, then each agent's.
    pub folders: Vec<MemoryRow>,
}

/// The Auto-memory row of the dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoMemoryToggle {
    pub on: bool,
    /// Why it cannot change, as Claude Code says it (`off in safe mode · …`); `None` when it can.
    pub held: Option<String>,
}

/// The Auto-dream row of the dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoDreamRow {
    pub on: bool,
    /// `running`, `never` or `last ran 3 days ago`.
    pub status: String,
}

/// A file or a folder of the dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryRow {
    pub label: String,
    /// `Saved in ~/.claude/CLAUDE.md`, `@-imported`, `project scope`...; empty for none.
    pub description: String,
    pub path: PathBuf,
}

/// What a key in the dialog leads to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MemoryOutcome {
    Stay,
    Close,
    /// The Auto-memory toggle goes to this state.
    Toggle(bool),
    /// The Auto-dream toggle goes to this state.
    ToggleDream(bool),
    /// A file to open in the editor, created if it is missing.
    Edit(PathBuf),
    /// A folder to open with the opener of the system, created if it is missing.
    Open(PathBuf),
}

#[derive(Debug)]
pub(crate) struct MemoryPanel {
    dialog: MemoryDialog,
    /// 0 is the Auto-memory toggle, 1 the Auto-dream one, then the files, then the folders.
    selected: usize,
}

impl MemoryPanel {
    pub fn new(dialog: MemoryDialog) -> Self {
        Self {
            dialog,
            selected: 2,
        }
    }

    fn len(&self) -> usize {
        2 + self.dialog.files.len() + self.dialog.folders.len()
    }

    pub fn up(&mut self) {
        self.selected = self.selected.saturating_sub(1);
    }

    pub fn down(&mut self) {
        self.selected = (self.selected + 1).min(self.len() - 1);
    }

    /// The toggle took the state `on`.
    pub fn toggled(&mut self, on: bool) {
        self.dialog.auto_memory.on = on;
    }

    /// The Auto-dream toggle took the state `on`.
    pub fn dream_toggled(&mut self, on: bool) {
        if let Some(dream) = self.dialog.auto_dream.as_mut() {
            dream.on = on;
        }
    }

    /// Enter on the row under the cursor.
    pub fn enter(&self) -> MemoryOutcome {
        let files = self.dialog.files.len();
        match self.selected {
            0 if self.dialog.auto_memory.held.is_none() => {
                MemoryOutcome::Toggle(!self.dialog.auto_memory.on)
            }
            0 => MemoryOutcome::Stay,
            1 => self
                .dialog
                .auto_dream
                .as_ref()
                .map_or(MemoryOutcome::Stay, |dream| {
                    MemoryOutcome::ToggleDream(!dream.on)
                }),
            at if at <= files + 1 => MemoryOutcome::Edit(self.dialog.files[at - 2].path.clone()),
            at => self
                .dialog
                .folders
                .get(at - 2 - files)
                .map_or(MemoryOutcome::Stay, |row| {
                    MemoryOutcome::Open(row.path.clone())
                }),
        }
    }

    /// The lines of the dialog, each with whether the cursor is on it: the title, the toggle,
    /// then the rows, the label and its description.
    pub fn lines(&self) -> Vec<(String, bool)> {
        let toggle = &self.dialog.auto_memory;
        let state = match toggle.on {
            true => "on",
            false => "off",
        };
        let mut lines = vec![(
            match &toggle.held {
                Some(held) => format!("Auto-memory  {held}"),
                None => format!("Auto-memory: {state}"),
            },
            self.selected == 0,
        )];
        lines.push((
            match &self.dialog.auto_dream {
                Some(dream) => format!(
                    "Auto-dream: {} · {}",
                    if dream.on { "on" } else { "off" },
                    dream.status
                ),
                None => "Auto-dream: unavailable".to_owned(),
            },
            self.selected == 1,
        ));
        let rows = self.dialog.files.iter().chain(&self.dialog.folders);
        for (at, row) in rows.enumerate() {
            let text = match row.description.as_str() {
                "" => row.label.clone(),
                description => format!("{}  {description}", row.label),
            };
            lines.push((text, self.selected == at + 2));
        }
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(label: &str) -> MemoryRow {
        MemoryRow {
            label: label.into(),
            description: String::new(),
            path: PathBuf::from(label),
        }
    }

    #[test]
    fn enter_toggles_edits_or_opens_as_the_row_says() {
        let mut panel = MemoryPanel::new(MemoryDialog {
            auto_memory: AutoMemoryToggle {
                on: true,
                held: None,
            },
            auto_dream: None,
            files: vec![row("User instructions")],
            folders: vec![row("Open auto-memory folder")],
        });
        assert_eq!(
            panel.enter(),
            MemoryOutcome::Edit(PathBuf::from("User instructions"))
        );
        panel.down();
        panel.down();
        assert_eq!(
            panel.enter(),
            MemoryOutcome::Open(PathBuf::from("Open auto-memory folder"))
        );
        panel.up();
        panel.up();
        panel.up();
        assert_eq!(panel.enter(), MemoryOutcome::Toggle(false));
    }
}
