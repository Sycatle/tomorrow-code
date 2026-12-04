//! The trust screen, before the session starts: Claude Code's "Accessing workspace:", with the list
//! of what the folder runs without asking (hook commands with their event, MCP servers with their
//! command, helpers, allow rules, added directories, plugins). When what a trusted folder runs has
//! changed, the screen shows the changes alone. Ctrl+O opens the files that declare them, one
//! after the other, in the user's editor.

use std::io;
use std::path::PathBuf;

use crossterm::event::{
    Event as Input, EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers,
};
use futures::StreamExt;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Paragraph, Wrap};

use crate::editor::{Editor, Place};
use crate::terminal::{self, TerminalGuard};
use crate::theme::Theme;

/// How an item stands against what the person trusted before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustChange {
    /// On a first opening: everything the folder runs.
    Kept,
    Added,
    Removed,
}

/// One thing the folder runs, as the screen names it: `PostToolUse Edit → pnpm prettier`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustItem {
    pub text: String,
    pub change: TrustChange,
}

/// The things of one kind (hooks, MCP servers…) and the files that declare them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustGroup {
    pub title: String,
    /// Relative to [`TrustPrompt::files_root`].
    pub files: Vec<PathBuf>,
    pub items: Vec<TrustItem>,
}

/// What the trust screen puts to the person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustPrompt {
    pub folder: String,
    /// What the files of the groups are relative to.
    pub files_root: PathBuf,
    /// The home folder: Yes lasts for the session only.
    pub home: bool,
    /// The folder was trusted and what it runs changed: the groups hold the changes alone.
    pub changed: bool,
    pub groups: Vec<TrustGroup>,
}

/// The person's answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustAnswer {
    Yes,
    No,
    /// Ctrl+C: the person leaves without starting.
    Quit,
}

const FIRST_QUESTION: &str = "Quick safety check: Is this a project you created or one you trust? \
(Like your own code, a well-known open source project, or work from your team). If not, take a \
moment to review what's in this folder first.";
const ABILITIES: &str = "tmrw'll be able to read, edit, and execute files here.";
const HOME: &str = " This is your home folder, so Yes lasts for this session only.";
const APPLY: &str =
    "These will apply without asking. Only proceed if you trust this configuration.";
const CHANGED: &str = "This folder changed what it runs since you trusted it";

impl TrustPrompt {
    fn choices(&self) -> [&'static str; 2] {
        match self.changed {
            true => ["Yes, trust the changes", "No, keep the previous ones"],
            false => [
                "Yes, I trust this folder",
                "No, continue without these permissions",
            ],
        }
    }

    /// The files of the groups, each once, in the order they show.
    fn files(&self) -> Vec<PathBuf> {
        let mut files = Vec::new();
        for file in self.groups.iter().flat_map(|group| &group.files) {
            if !files.contains(file) {
                files.push(file.clone());
            }
        }
        files
    }

    /// The text of the screen above the choices.
    fn body(&self, theme: &Theme) -> Vec<Line<'static>> {
        let bold = Style::default().add_modifier(Modifier::BOLD);
        let dim = Style::default().fg(theme.dim);
        let mut lines = vec![Line::styled(self.folder.clone(), bold), Line::default()];
        if self.changed {
            lines.push(Line::styled(CHANGED, Style::default().fg(theme.warn)));
        } else {
            lines.push(Line::raw(FIRST_QUESTION));
            lines.push(Line::raw(match self.home {
                true => format!("{ABILITIES}{HOME}"),
                false => ABILITIES.to_owned(),
            }));
        }
        for group in &self.groups {
            lines.push(Line::default());
            let files = group
                .files
                .iter()
                .map(|file| file.display().to_string())
                .collect::<Vec<_>>()
                .join(" · ");
            lines.push(Line::from(vec![
                Span::styled(group.title.clone(), bold),
                Span::styled(format!("  {files}"), dim),
            ]));
            for item in &group.items {
                lines.push(match item.change {
                    TrustChange::Kept => Line::raw(format!("  {}", item.text)),
                    TrustChange::Added => {
                        Line::styled(format!("  + {}", item.text), Style::default().fg(theme.ok))
                    }
                    TrustChange::Removed => Line::styled(
                        format!("  - {}", item.text),
                        Style::default().fg(theme.error),
                    ),
                });
            }
        }
        if !self.changed && !self.groups.is_empty() {
            lines.push(Line::default());
            lines.push(Line::styled(APPLY, dim));
        }
        lines
    }

    /// The choices, the one under the cursor marked, and the keys.
    fn foot(&self, theme: &Theme, cursor: usize) -> Vec<Line<'static>> {
        let mut lines = self
            .choices()
            .iter()
            .enumerate()
            .map(|(index, choice)| match index == cursor {
                true => Line::from(vec![
                    Span::styled("❯ ", Style::default().fg(theme.accent)),
                    Span::raw(*choice),
                ]),
                false => Line::raw(format!("  {choice}")),
            })
            .collect::<Vec<_>>();
        let mut keys = "enter confirm · esc cancel".to_owned();
        if !self.files().is_empty() {
            keys.push_str(" · ctrl+o open the file");
        }
        lines.push(Line::default());
        lines.push(Line::styled(keys, Style::default().fg(theme.dim)));
        lines
    }

    fn draw(&self, frame: &mut Frame<'_>, theme: &Theme, cursor: usize, scroll: u16) {
        let block = Block::new()
            .borders(crate::spinner::panel_edges())
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(theme.warn))
            .title(Span::styled(
                "Accessing workspace:",
                Style::default().fg(theme.warn).add_modifier(Modifier::BOLD),
            ));
        let inner = block.inner(frame.area());
        frame.render_widget(block, frame.area());
        let foot = self.foot(theme, cursor);
        let [body, _, choices] = Layout::vertical([
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(u16::try_from(foot.len()).unwrap_or(u16::MAX)),
        ])
        .areas(inner);
        frame.render_widget(
            Paragraph::new(self.body(theme))
                .wrap(Wrap { trim: false })
                .scroll((scroll, 0)),
            body,
        );
        frame.render_widget(Paragraph::new(foot), choices);
    }
}

/// What a key does on the screen.
enum Step {
    Stay,
    Answer(TrustAnswer),
    Open,
}

/// The cursor on the choices and the scroll of the list.
#[derive(Default)]
struct Cursor {
    choice: usize,
    scroll: u16,
}

impl Cursor {
    fn key(&mut self, key: KeyEvent) -> Step {
        if key.kind == KeyEventKind::Release {
            return Step::Stay;
        }
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char('c' | 'd') if control => Step::Answer(TrustAnswer::Quit),
            KeyCode::Char('o') if control => Step::Open,
            KeyCode::Up | KeyCode::Char('k') => {
                self.choice = 0;
                Step::Stay
            }
            KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab => {
                self.choice = 1;
                Step::Stay
            }
            KeyCode::Char('1') => Step::Answer(TrustAnswer::Yes),
            KeyCode::Char('2') | KeyCode::Esc => Step::Answer(TrustAnswer::No),
            KeyCode::Enter => Step::Answer(match self.choice {
                0 => TrustAnswer::Yes,
                _ => TrustAnswer::No,
            }),
            KeyCode::PageDown => {
                self.scroll = self.scroll.saturating_add(5);
                Step::Stay
            }
            KeyCode::PageUp => {
                self.scroll = self.scroll.saturating_sub(5);
                Step::Stay
            }
            _ => Step::Stay,
        }
    }
}

/// Puts the trust screen up until the person answers, and gives the terminal back. The cursor
/// starts on No, as in Claude Code.
///
/// # Errors
/// The terminal cannot be set up, drawn on or read.
pub async fn ask_trust(prompt: &TrustPrompt, theme: Theme) -> io::Result<TrustAnswer> {
    let mut guard = TerminalGuard::enter()?;
    let editor = Editor::from_env(|name| std::env::var(name).ok());
    let files = prompt.files();
    let mut next_file = 0;
    let mut cursor = Cursor {
        choice: 1,
        scroll: 0,
    };
    let mut keys = EventStream::new();
    let answer = loop {
        guard
            .terminal()
            .draw(|frame| prompt.draw(frame, &theme, cursor.choice, cursor.scroll))?;
        let Some(input) = keys.next().await else {
            break TrustAnswer::Quit;
        };
        let Input::Key(key) = input? else {
            continue;
        };
        match cursor.key(key) {
            Step::Stay => {}
            Step::Answer(answer) => break answer,
            Step::Open if files.is_empty() => {}
            Step::Open => {
                let file = files[next_file % files.len()].display().to_string();
                next_file += 1;
                // The editor gets the terminal; the keys it reads are not the screen's.
                drop(keys);
                terminal::suspend();
                let opened = editor.open(&Place::file(&file), &prompt.files_root);
                terminal::resume()?;
                guard.terminal().clear()?;
                keys = EventStream::new();
                opened?;
            }
        }
    };
    guard.restore();
    Ok(answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(lines: &[Line<'_>]) -> String {
        lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn prompt(changed: bool, change: TrustChange) -> TrustPrompt {
        TrustPrompt {
            folder: "/work/acme".into(),
            files_root: PathBuf::from("/work/acme"),
            home: false,
            changed,
            groups: vec![TrustGroup {
                title: "Hooks".into(),
                files: vec![PathBuf::from(".claude/settings.json")],
                items: vec![TrustItem {
                    text: "Stop → ./notify.sh".into(),
                    change,
                }],
            }],
        }
    }

    #[test]
    fn a_first_opening_names_what_runs_and_asks_as_claude_code() {
        let prompt = prompt(false, TrustChange::Kept);
        let theme = Theme::default();
        let body = text(&prompt.body(&theme));
        assert!(
            body.starts_with("/work/acme\n\nQuick safety check:"),
            "{body}"
        );
        assert!(body.contains("Hooks  .claude/settings.json\n  Stop → ./notify.sh"));
        assert!(body.ends_with(APPLY));
        let foot = text(&prompt.foot(&theme, 1));
        assert_eq!(
            foot,
            "  Yes, I trust this folder\n❯ No, continue without these permissions\n\n\
             enter confirm · esc cancel · ctrl+o open the file"
        );
    }

    #[test]
    fn a_change_shows_the_diff_alone() {
        let prompt = prompt(true, TrustChange::Added);
        let theme = Theme::default();
        let body = text(&prompt.body(&theme));
        assert!(body.contains(CHANGED));
        assert!(!body.contains("Quick safety check"));
        assert!(body.contains("  + Stop → ./notify.sh"));
        assert!(text(&prompt.foot(&theme, 0)).starts_with("❯ Yes, trust the changes\n  No, keep"));
    }

    #[test]
    fn the_home_folder_is_trusted_for_the_session_only() {
        let mut prompt = prompt(false, TrustChange::Kept);
        prompt.home = true;
        assert!(text(&prompt.body(&Theme::default())).contains(HOME.trim()));
    }

    #[test]
    fn the_keys_answer() {
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        let mut cursor = Cursor {
            choice: 1,
            scroll: 0,
        };
        assert!(matches!(
            cursor.key(key(KeyCode::Enter)),
            Step::Answer(TrustAnswer::No)
        ));
        cursor.key(key(KeyCode::Up));
        assert!(matches!(
            cursor.key(key(KeyCode::Enter)),
            Step::Answer(TrustAnswer::Yes)
        ));
        assert!(matches!(
            cursor.key(key(KeyCode::Esc)),
            Step::Answer(TrustAnswer::No)
        ));
        let ctrl = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL);
        assert!(matches!(cursor.key(ctrl('o')), Step::Open));
        assert!(matches!(
            cursor.key(ctrl('c')),
            Step::Answer(TrustAnswer::Quit)
        ));
    }
}
