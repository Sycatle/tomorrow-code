//! The commands of a session, as the core reaches them: the host knows the skills, the custom
//! commands and the prompts of the MCP servers; [`Command::Commands`](crate::Command::Commands)
//! asks it for the list a client shows after `/`.

use serde::{Deserialize, Serialize};

/// How `skillOverrides` shows a skill, from the least hidden to the most.
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillShown {
    On,
    NameOnly,
    UserInvocableOnly,
    Off,
}

/// Where a command comes from.
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandKind {
    BuiltIn,
    Skill,
    Plugin,
    Mcp,
}

/// A command the `/` menu offers.
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandEntry {
    /// What follows the slash.
    pub name: String,
    /// Its `argument-hint`, then its description.
    pub summary: String,
    pub kind: CommandKind,
    /// How a skill is shown to the model and to the person; `None` for the rest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shown: Option<SkillShown>,
    /// About what the line of a skill costs in the listing of the `Skill` tool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<u32>,
    /// About what the agent of a skill of `context: fork` reads as its instructions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork_tokens: Option<u32>,
}

/// The commands of a session, and the visibility of its skills.
pub trait CommandCatalog: Send + Sync {
    /// Every command the person may invoke now.
    fn entries(&self) -> Vec<CommandEntry>;

    /// Saves how `name` is shown from now on.
    fn show(&self, name: &str, shown: SkillShown) -> Result<(), String>;
}
