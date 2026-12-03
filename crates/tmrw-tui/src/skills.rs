//! The skills and custom commands the user invokes with `/name args`, as in Claude Code. The host
//! knows them and loads them (their body may run shell commands); the screen sends what it gets.

use std::fmt;

use futures::future::BoxFuture;
use tmrw_core::ForkedSkill;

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

/// What the screen asks of the host for the skills and commands of the session.
pub trait SlashCommands: Send + Sync + fmt::Debug {
    /// Whether `name` is a skill or command the user may invoke.
    fn knows(&self, name: &str) -> bool;

    /// `text`, a prompt that names one, as the model gets it in the session `session`.
    fn expand(&self, text: &str, session: &str) -> BoxFuture<'static, Expanded>;
}

/// The name a prompt `/name args` invokes.
pub(crate) fn invoked(text: &str) -> Option<&str> {
    let rest = text.trim_start().strip_prefix('/')?;
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    Some(&rest[..end]).filter(|name| !name.is_empty())
}
