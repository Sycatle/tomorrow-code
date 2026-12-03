//! The skills an agent's definition names (`skills:`), loaded into its context before its task,
//! as Claude Code 2.1.330 preloads them.

use super::{Injector, Skills};

/// Claude Code preloads the first 32 different names of a definition.
const MAX_PRELOADED: usize = 32;

/// A skill loaded into an agent's context before its task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preloaded {
    name: String,
    content: String,
}

impl Preloaded {
    /// The text blocks of the message that carries it, as Claude Code writes it: the frame of
    /// a loaded skill, then its instructions.
    pub fn blocks(&self) -> [String; 2] {
        let name = &self.name;
        let frame = format!(
            "<command-message>{name}</command-message>\n<command-name>{name}</command-name>\n\
             <skill-format>true</skill-format>"
        );
        [frame, self.content.clone()]
    }
}

/// What preloading the skills of an agent gives: the skills loaded, in the order of the
/// definition, and what could not be, in Claude Code's words.
#[derive(Debug, Default)]
pub struct Preloads {
    pub loaded: Vec<Preloaded>,
    pub warnings: Vec<String>,
}

impl Skills {
    /// The skills `names` of the agent `agent`, loaded without arguments for its conversation
    /// `session`, the `!` commands of their bodies run by `shell`. A name given twice is loaded
    /// once, and a name no skill answers to is told and skipped.
    pub async fn preload(
        &self,
        agent: &str,
        names: &[String],
        session: &str,
        shell: &dyn Injector,
    ) -> Preloads {
        let mut preloads = Preloads::default();
        let mut distinct: Vec<&str> = Vec::new();
        for name in names.iter().map(|name| name.trim()) {
            if !name.is_empty() && !distinct.contains(&name) {
                distinct.push(name);
            }
        }
        if distinct.len() > MAX_PRELOADED {
            preloads.warnings.push(format!(
                "[Agent: {agent}] Warning: the skills list has {} different names; only the first \
                 {MAX_PRELOADED} are preloaded",
                distinct.len()
            ));
            distinct.truncate(MAX_PRELOADED);
        }
        for name in distinct {
            let Some(def) = self.find(name) else {
                preloads.warnings.push(format!(
                    "[Agent: {agent}] Warning: Skill '{name}' specified in frontmatter was not found"
                ));
                continue;
            };
            match def.load("", session, shell, super::Invoker::Other).await {
                Ok(content) => preloads.loaded.push(Preloaded {
                    name: name.to_owned(),
                    content,
                }),
                Err(error) => preloads.warnings.push(format!(
                    "[Agent: {agent}] Warning: Skill '{name}' could not be preloaded: {error}"
                )),
            }
        }
        preloads
    }
}
