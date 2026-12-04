//! The skills and custom commands the user invokes with `/name args`, as in Claude Code. The host
//! knows them and loads them (their body may run shell commands); the screen sends what it gets.

use std::fmt;
use std::path::PathBuf;

use futures::future::BoxFuture;
use tmrw_core::ForkedSkill;

use crate::agents_panel::{AgentDraft, AgentRow};
use crate::memory_panel::MemoryDialog;
use crate::permissions_panel::{PermissionsDialog, RuleKind, RuleWhere};

/// What the host made of a `/name args` prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Expanded {
    /// The prompt the model gets.
    Prompt(String),
    /// An answer without the model: the skill is the model's alone, or a command of its body
    /// failed.
    Local(String),
    /// A skill of `context: fork`: the core runs it in its agent, without the model.
    Fork(ForkedSkill),
}

/// Where a command of the `/` menu comes from: its label in the menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// A command of tmrw itself.
    BuiltIn,
    /// A skill or custom command of the user or of the project.
    Skill,
    /// A skill or command a plugin brings.
    Plugin,
    /// A prompt of an MCP server, `/mcp__server__prompt`.
    Mcp,
}

impl Origin {
    /// The label the menu shows beside the command.
    pub fn label(self) -> &'static str {
        match self {
            Self::BuiltIn => "built-in",
            Self::Skill => "skill",
            Self::Plugin => "plugin",
            Self::Mcp => "MCP",
        }
    }
}

/// A command the `/` menu offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuCommand {
    /// What follows the slash.
    pub name: String,
    /// What the menu says of it: its `argument-hint`, then its description.
    pub summary: String,
    pub origin: Origin,
}

/// How `skillOverrides` shows a skill, from the least hidden to the most.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shown {
    On,
    NameOnly,
    UserInvocableOnly,
    Off,
}

impl Shown {
    const ALL: [Self; 4] = [Self::On, Self::NameOnly, Self::UserInvocableOnly, Self::Off];

    /// Its name in the settings.
    pub fn name(self) -> &'static str {
        match self {
            Self::On => "on",
            Self::NameOnly => "name-only",
            Self::UserInvocableOnly => "user-invocable-only",
            Self::Off => "off",
        }
    }

    /// The mark the `/skills` dialog shows before the name.
    pub fn icon(self) -> &'static str {
        match self {
            Self::On => "●",
            Self::NameOnly => "◐",
            Self::UserInvocableOnly => "◌",
            Self::Off => "○",
        }
    }

    /// The next one, toward `off` when `forward`, around.
    pub(crate) fn step(self, forward: bool) -> Self {
        let at = Self::ALL
            .iter()
            .position(|shown| *shown == self)
            .unwrap_or(0);
        let len = Self::ALL.len();
        Self::ALL[if forward {
            (at + 1) % len
        } else {
            (at + len - 1) % len
        }]
    }
}

/// A skill of the `/skills` dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillRow {
    pub name: String,
    /// `project`, `user`, `plugin`...
    pub source: String,
    /// About what its line costs in the listing of the `Skill` tool.
    pub tokens: usize,
    pub shown: Shown,
    /// A plugin's: `/plugin` manages it, not the dialog.
    pub plugin: bool,
}

/// What the screen asks of the host for the skills and commands of the session.
pub trait SlashCommands: Send + Sync + fmt::Debug {
    /// Whether `name` is a skill or command the user may invoke.
    fn knows(&self, name: &str) -> bool;

    /// The skills, commands and MCP prompts the person may invoke now, for the `/` menu.
    fn menu(&self) -> Vec<MenuCommand> {
        Vec::new()
    }

    /// The skills of the `/skills` dialog; `None` when the host has no dialog and `/skills`
    /// answers in text.
    fn skill_rows(&self) -> Option<Vec<SkillRow>> {
        None
    }

    /// Saves the visibilities the `/skills` dialog changed in the project's `skillOverrides`,
    /// and applies them to the session.
    ///
    /// # Errors
    /// Why the settings could not be written.
    fn save_visibility(&self, changes: &[(String, Shown)]) -> Result<(), String> {
        let _ = changes;
        Err("the host keeps no settings".to_owned())
    }

    /// The agents of the `/agents` dialog; `None` when the host has no dialog.
    fn agent_rows(&self) -> Option<Vec<AgentRow>> {
        None
    }

    /// Writes the file of a new agent, `name` and `description` in its frontmatter, and returns
    /// its path.
    ///
    /// # Errors
    /// Why the file could not be written.
    fn create_agent(&self, draft: &AgentDraft) -> Result<PathBuf, String> {
        let _ = draft;
        Err("the host keeps no agents".to_owned())
    }

    /// Deletes the file of the agent `name`.
    ///
    /// # Errors
    /// Why the file could not be deleted.
    fn delete_agent(&self, name: &str) -> Result<(), String> {
        let _ = name;
        Err("the host keeps no agents".to_owned())
    }

    /// The `agents` folder of the project, or the user's when `personal`.
    fn agents_dir(&self, personal: bool) -> Option<PathBuf> {
        let _ = personal;
        None
    }

    /// What the `/memory` dialog shows; `None` when the host has no dialog and `/memory`
    /// answers in text.
    fn memory_dialog(&self) -> Option<MemoryDialog> {
        None
    }

    /// Turns the auto memory on or off in the user's settings, as the `/memory` dialog does.
    ///
    /// # Errors
    /// Why the settings could not be written.
    fn set_auto_memory(&self, on: bool) -> Result<(), String> {
        let _ = on;
        Err("the host keeps no settings".to_owned())
    }

    /// Turns the Auto-dream on or off in the user's settings, as the `/memory` dialog does.
    ///
    /// # Errors
    /// Why the settings could not be written.
    fn set_auto_dream(&self, on: bool) -> Result<(), String> {
        let _ = on;
        Err("the host keeps no settings".to_owned())
    }

    /// What the `/permissions` dialog shows; `None` when the host has no dialog and
    /// `/permissions` answers in text.
    fn permissions_dialog(&self) -> Option<PermissionsDialog> {
        None
    }

    /// Adds `rule` to the `kind` list, saved in `place`: what the person is told.
    fn add_permission_rule(&self, kind: RuleKind, rule: &str, place: RuleWhere) -> String {
        let _ = (kind, rule, place);
        "the host keeps no rules".to_owned()
    }

    /// Removes `rule`: what the person is told.
    fn remove_permission_rule(&self, rule: &str) -> String {
        let _ = rule;
        "the host keeps no rules".to_owned()
    }

    /// Grants the exact calls of the rows `rows` of the blocked calls of the dialog, without a
    /// rule. Unless `now`, the model is told with the next prompt. The calls approved, and what
    /// the model reads; `None` when none was.
    fn approve_blocked(&self, rows: &[usize], now: bool) -> Option<(Vec<String>, String)> {
        let _ = (rows, now);
        None
    }

    /// The prompt of a background pass over the auto memory (the consolidation when it is due,
    /// else the extraction every few turns) after the turn number `turn`, `None` when the
    /// Auto-dream is off or nothing is due.
    fn background_memory_task(&self, turn: usize) -> Option<String> {
        let _ = turn;
        None
    }

    /// What the small model guesses the person types next, from the end of the conversation
    /// `transcript`; `None` when it has no guess or no model.
    fn suggest_prompt(&self, transcript: String) -> BoxFuture<'static, Option<String>> {
        let _ = transcript;
        Box::pin(async { None })
    }

    /// `text`, a prompt that names one, as the model gets it in the session `session`.
    fn expand(&self, text: &str, session: &str) -> BoxFuture<'static, Expanded>;
}

/// The name a prompt `/name args` invokes.
pub(crate) fn invoked(text: &str) -> Option<&str> {
    let rest = text.trim_start().strip_prefix('/')?;
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    Some(&rest[..end]).filter(|name| !name.is_empty())
}
