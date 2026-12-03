//! The dialog of `/agents`, as Claude Code 2.1.330 shows it: "Create new agent", then the agents
//! of the session by source; an agent opens its actions (view, edit, delete), a creation asks where
//! the file goes and how it is written, by the model or by hand.

use std::path::PathBuf;

/// Where an agent of the dialog comes from, in the order of the dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum AgentSource {
    /// `.claude/agents` of the project.
    Project,
    /// `~/.claude/agents`.
    User,
    /// A plugin's.
    Plugin,
    /// `--agents`.
    Cli,
    /// Built into tmrw.
    BuiltIn,
}

impl AgentSource {
    /// The heading of its agents in the dialog.
    fn heading(self) -> &'static str {
        match self {
            Self::Project => "Project agents (.claude/agents)",
            Self::User => "User agents (~/.claude/agents)",
            Self::Plugin => "Plugin agents",
            Self::Cli => "CLI arg agents (--agents)",
            Self::BuiltIn => "Built-in agents (always available)",
        }
    }

    /// Whether the dialog edits and deletes its agents: those of a file of the person's.
    fn editable(self) -> bool {
        matches!(self, Self::Project | Self::User)
    }
}

/// An agent of the `/agents` dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentRow {
    pub name: String,
    pub description: String,
    pub source: AgentSource,
    /// The file it is read from; `None` for a built-in agent or one of `--agents`.
    pub file: Option<PathBuf>,
    /// `tools`, `None` for all of them.
    pub tools: Option<Vec<String>>,
    pub model: Option<String>,
    pub color: Option<String>,
    /// The system prompt.
    pub prompt: String,
}

impl AgentRow {
    /// What "View agent" shows.
    pub(crate) fn page(&self) -> String {
        let mut page = String::new();
        if let Some(file) = &self.file {
            page.push_str(&format!("Location: {}\n", file.display()));
        }
        page.push_str(&format!("Description: {}\n", self.description));
        let tools = self
            .tools
            .as_ref()
            .map_or_else(|| "All tools".to_owned(), |tools| tools.join(", "));
        page.push_str(&format!("Tools: {tools}\n"));
        page.push_str(&format!(
            "Model: {}\n",
            self.model.as_deref().unwrap_or("inherit")
        ));
        if let Some(color) = &self.color {
            page.push_str(&format!("Color: {color}\n"));
        }
        page.push_str(&format!("\nSystem prompt:\n\n{}\n", self.prompt));
        page
    }
}

/// An agent the dialog asks the host to write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentDraft {
    /// `~/.claude/agents` rather than the project's `.claude/agents`.
    pub personal: bool,
    pub name: String,
    pub description: String,
}

/// What a key of the dialog asks of the screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AgentsOutcome {
    Stay,
    Close,
    View(AgentRow),
    Edit(PathBuf),
    Delete(String),
    Create(AgentDraft),
    /// The model writes the agent that `description` describes, in the folder `personal` names.
    Generate {
        personal: bool,
        description: String,
    },
}

/// A key of the dialog, as the screen reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AgentsKey {
    Up,
    Down,
    Enter,
    Back,
    Char(char),
    Backspace,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Step {
    List,
    Actions(usize),
    ConfirmDelete(usize),
    Location,
    Method {
        personal: bool,
    },
    Describe {
        personal: bool,
        text: String,
    },
    Name {
        personal: bool,
        text: String,
    },
    Description {
        personal: bool,
        name: String,
        text: String,
    },
}

/// A row of the dialog as it draws.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Drawn {
    Title(String),
    Heading(String),
    Item { text: String, selected: bool },
    Field(String),
    Note(String),
}

#[derive(Debug)]
pub(crate) struct AgentsPanel {
    /// By source, in the order of the dialog.
    rows: Vec<AgentRow>,
    step: Step,
    selected: usize,
    error: Option<String>,
}

const ACTIONS: [&str; 4] = ["View agent", "Edit agent", "Delete agent", "Back"];

impl AgentsPanel {
    pub fn new(mut rows: Vec<AgentRow>) -> Self {
        rows.sort_by(|a, b| a.source.cmp(&b.source).then_with(|| a.name.cmp(&b.name)));
        Self {
            rows,
            step: Step::List,
            selected: 0,
            error: None,
        }
    }

    /// The rows again, after a creation or a deletion, back on the list.
    pub fn refresh(&mut self, rows: Vec<AgentRow>) {
        *self = Self::new(rows);
    }

    /// The choices of the step, for ↑↓.
    fn choices(&self) -> usize {
        match &self.step {
            Step::List => self.rows.len() + 1,
            Step::Actions(at) => self.actions(*at).len(),
            Step::Location | Step::Method { .. } => 2,
            _ => 0,
        }
    }

    fn actions(&self, at: usize) -> Vec<&'static str> {
        match self.rows[at].source.editable() && self.rows[at].file.is_some() {
            true => ACTIONS.to_vec(),
            false => vec![ACTIONS[0], ACTIONS[3]],
        }
    }

    fn go(&mut self, step: Step) {
        self.step = step;
        self.selected = 0;
        self.error = None;
    }

    pub fn handle(&mut self, key: AgentsKey) -> AgentsOutcome {
        match key {
            AgentsKey::Up => self.selected = self.selected.saturating_sub(1),
            AgentsKey::Down => {
                self.selected = (self.selected + 1).min(self.choices().saturating_sub(1));
            }
            AgentsKey::Back => return self.back(),
            AgentsKey::Char(ch) if !ch.is_control() => {
                if let Some(text) = self.field() {
                    text.push(ch);
                }
            }
            AgentsKey::Backspace => {
                if let Some(text) = self.field() {
                    text.pop();
                }
            }
            AgentsKey::Enter => return self.enter(),
            AgentsKey::Char(_) => {}
        }
        AgentsOutcome::Stay
    }

    fn field(&mut self) -> Option<&mut String> {
        match &mut self.step {
            Step::Describe { text, .. }
            | Step::Name { text, .. }
            | Step::Description { text, .. } => Some(text),
            _ => None,
        }
    }

    fn back(&mut self) -> AgentsOutcome {
        let step = match &self.step {
            Step::List => return AgentsOutcome::Close,
            Step::Actions(_) | Step::Location => Step::List,
            Step::ConfirmDelete(at) => Step::Actions(*at),
            Step::Method { .. } => Step::Location,
            Step::Describe { personal, .. } | Step::Name { personal, .. } => Step::Method {
                personal: *personal,
            },
            Step::Description { personal, .. } => Step::Name {
                personal: *personal,
                text: String::new(),
            },
        };
        self.go(step);
        AgentsOutcome::Stay
    }

    fn enter(&mut self) -> AgentsOutcome {
        match std::mem::replace(&mut self.step, Step::List) {
            Step::List => match self.selected {
                0 => self.go(Step::Location),
                at => self.go(Step::Actions(at - 1)),
            },
            Step::Actions(at) => match self.actions(at)[self.selected] {
                "View agent" => {
                    self.step = Step::Actions(at);
                    return AgentsOutcome::View(self.rows[at].clone());
                }
                "Edit agent" => {
                    self.step = Step::Actions(at);
                    if let Some(file) = self.rows[at].file.clone() {
                        return AgentsOutcome::Edit(file);
                    }
                }
                "Delete agent" => self.go(Step::ConfirmDelete(at)),
                _ => self.go(Step::List),
            },
            Step::ConfirmDelete(at) => return AgentsOutcome::Delete(self.rows[at].name.clone()),
            Step::Location => {
                let personal = self.selected == 1;
                self.go(Step::Method { personal });
            }
            Step::Method { personal } => match self.selected {
                0 => self.go(Step::Describe {
                    personal,
                    text: String::new(),
                }),
                _ => self.go(Step::Name {
                    personal,
                    text: String::new(),
                }),
            },
            Step::Describe { personal, text } => {
                if text.trim().is_empty() {
                    self.step = Step::Describe { personal, text };
                    self.error = Some("Describe what the agent should do".to_owned());
                    return AgentsOutcome::Stay;
                }
                return AgentsOutcome::Generate {
                    personal,
                    description: text.trim().to_owned(),
                };
            }
            Step::Name { personal, text } => {
                let name = text.trim().to_owned();
                match self.invalid_name(&name) {
                    Some(error) => {
                        self.step = Step::Name { personal, text };
                        self.error = Some(error);
                    }
                    None => self.go(Step::Description {
                        personal,
                        name,
                        text: String::new(),
                    }),
                }
            }
            Step::Description {
                personal,
                name,
                text,
            } => {
                if text.trim().is_empty() {
                    self.step = Step::Description {
                        personal,
                        name,
                        text,
                    };
                    self.error = Some("Description is required".to_owned());
                    return AgentsOutcome::Stay;
                }
                return AgentsOutcome::Create(AgentDraft {
                    personal,
                    name,
                    description: text.trim().to_owned(),
                });
            }
        }
        AgentsOutcome::Stay
    }

    /// Why `name` cannot name a new agent, in the words of Claude Code.
    fn invalid_name(&self, name: &str) -> Option<String> {
        let chars_ok = name
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-');
        let ends_ok = !name.starts_with('-') && !name.ends_with('-');
        if !(3..=50).contains(&name.len()) || !chars_ok || !ends_ok {
            return Some(
                "Agent identifier must be 3-50 characters: lowercase letters, numbers and hyphens, starting and ending with a letter or number".to_owned(),
            );
        }
        self.rows
            .iter()
            .any(|row| row.name == name)
            .then(|| format!("Agent identifier \"{name}\" already exists"))
    }

    /// A failure of the host, under the step.
    pub fn fail(&mut self, error: String) {
        self.error = Some(error);
    }

    /// The rows of the dialog for `height` lines.
    pub fn drawn(&self, height: usize) -> Vec<Drawn> {
        let mut out = Vec::new();
        match &self.step {
            Step::List => {
                out.push(Drawn::Title(
                    "Agents · ↑↓ choose · Enter opens · Esc closes".to_owned(),
                ));
                out.push(Drawn::Item {
                    text: "Create new agent".to_owned(),
                    selected: self.selected == 0,
                });
                let mut source = None;
                for (at, row) in self.rows.iter().enumerate() {
                    if source != Some(row.source) {
                        source = Some(row.source);
                        out.push(Drawn::Heading(row.source.heading().to_owned()));
                    }
                    let model = row.model.as_deref().unwrap_or("inherit");
                    out.push(Drawn::Item {
                        text: format!("{} · {model}", row.name),
                        selected: self.selected == at + 1,
                    });
                }
                if self.rows.is_empty() {
                    out.push(Drawn::Note("No agents found".to_owned()));
                }
            }
            Step::Actions(at) => {
                let row = &self.rows[*at];
                out.push(Drawn::Title(format!("{} · Esc goes back", row.name)));
                out.push(Drawn::Note(row.description.clone()));
                for (index, action) in self.actions(*at).iter().enumerate() {
                    out.push(Drawn::Item {
                        text: (*action).to_owned(),
                        selected: self.selected == index,
                    });
                }
            }
            Step::ConfirmDelete(at) => {
                out.push(Drawn::Title("Delete agent".to_owned()));
                out.push(Drawn::Note(format!(
                    "Are you sure you want to delete the agent \"{}\"? Enter deletes, Esc cancels.",
                    self.rows[*at].name
                )));
            }
            Step::Location => {
                out.push(Drawn::Title(
                    "Create new agent · Choose location".to_owned(),
                ));
                for (index, text) in ["Project (.claude/agents/)", "Personal (~/.claude/agents/)"]
                    .iter()
                    .enumerate()
                {
                    out.push(Drawn::Item {
                        text: (*text).to_owned(),
                        selected: self.selected == index,
                    });
                }
            }
            Step::Method { .. } => {
                out.push(Drawn::Title(
                    "Create new agent · Creation method".to_owned(),
                ));
                for (index, text) in ["Generate with Claude (recommended)", "Manual configuration"]
                    .iter()
                    .enumerate()
                {
                    out.push(Drawn::Item {
                        text: (*text).to_owned(),
                        selected: self.selected == index,
                    });
                }
            }
            Step::Describe { text, .. } => {
                out.push(Drawn::Title("Create new agent · Describe what this agent should do and when it should be used".to_owned()));
                out.push(Drawn::Field(text.clone()));
                out.push(Drawn::Note("Enter submits · Esc goes back".to_owned()));
            }
            Step::Name { text, .. } => {
                out.push(Drawn::Title(
                    "Create new agent · Agent type (identifier)".to_owned(),
                ));
                out.push(Drawn::Field(text.clone()));
                out.push(Drawn::Note(
                    "A unique identifier, such as code-reviewer or test-runner".to_owned(),
                ));
            }
            Step::Description { text, .. } => {
                out.push(Drawn::Title(
                    "Create new agent · Description (tell Claude when to use this agent)"
                        .to_owned(),
                ));
                out.push(Drawn::Field(text.clone()));
                out.push(Drawn::Note(
                    "Enter writes the file and opens it in your editor for the system prompt"
                        .to_owned(),
                ));
            }
        }
        if let Some(error) = &self.error {
            out.push(Drawn::Note(error.clone()));
        }
        let selected = out
            .iter()
            .position(|row| matches!(row, Drawn::Item { selected: true, .. }))
            .unwrap_or(0);
        let height = height.max(2);
        if out.len() > height && selected >= height - 1 {
            let skip = selected + 2 - height;
            out.drain(1..=skip);
        }
        out.truncate(height);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(name: &str, source: AgentSource) -> AgentRow {
        AgentRow {
            name: name.into(),
            description: "d".into(),
            source,
            file: source
                .editable()
                .then(|| PathBuf::from(format!("{name}.md"))),
            tools: None,
            model: None,
            color: None,
            prompt: String::new(),
        }
    }

    #[test]
    fn a_manual_agent_is_named_then_described() {
        let mut panel = AgentsPanel::new(vec![row("Explore", AgentSource::BuiltIn)]);
        panel.handle(AgentsKey::Enter);
        panel.handle(AgentsKey::Enter);
        panel.handle(AgentsKey::Down);
        panel.handle(AgentsKey::Enter);
        "Explore".chars().for_each(|ch| {
            panel.handle(AgentsKey::Char(ch));
        });
        panel.handle(AgentsKey::Enter);
        assert!(panel.error.is_some());
        for _ in 0..7 {
            panel.handle(AgentsKey::Backspace);
        }
        "reviewer".chars().for_each(|ch| {
            panel.handle(AgentsKey::Char(ch));
        });
        panel.handle(AgentsKey::Enter);
        "Reviews".chars().for_each(|ch| {
            panel.handle(AgentsKey::Char(ch));
        });
        assert_eq!(
            panel.handle(AgentsKey::Enter),
            AgentsOutcome::Create(AgentDraft {
                personal: false,
                name: "reviewer".into(),
                description: "Reviews".into(),
            })
        );
    }

    #[test]
    fn a_built_in_agent_is_only_viewed() {
        let mut panel = AgentsPanel::new(vec![
            row("Explore", AgentSource::BuiltIn),
            row("mine", AgentSource::Project),
        ]);
        panel.handle(AgentsKey::Down);
        panel.handle(AgentsKey::Down);
        panel.handle(AgentsKey::Enter);
        assert_eq!(panel.choices(), 2);
        panel.handle(AgentsKey::Back);
        panel.handle(AgentsKey::Down);
        panel.handle(AgentsKey::Enter);
        panel.handle(AgentsKey::Down);
        panel.handle(AgentsKey::Down);
        panel.handle(AgentsKey::Enter);
        assert_eq!(
            panel.handle(AgentsKey::Enter),
            AgentsOutcome::Delete("mine".into())
        );
    }
}
