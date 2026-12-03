//! The role of a subagent (ADR 0015): the prompt of its agent definition. It opens the
//! conversation after the environment instead of replacing the system prompt, so that agents of
//! every role send the main conversation's prefix (tools, system prompt, project context) and read
//! it from the cache.

const OPENING: &str = "<system-reminder>\n# role\n";
const CLOSING: &str = "\n</system-reminder>\n";

const PLANNER: &str = "You are the planner. Cut the goal into pull requests of size M at most \
(one reviewable change each, about a day of work). For each PR give a short key, a title, its \
scope (files, modules, what stays out), the keys of the PRs it depends on, and its criteria: \
each criterion is a fact a reviewer can check, with a proof command (a named test, a script) \
whenever one can decide it. Order PRs so that independent ones can run in parallel. Group every \
open product, design or architecture question in one list, each with your recommendation; a PR \
that depends on an answer names the question in after_questions, and every other PR must not \
wait. Answer only with the JSON of the schema.";

/// The role block of a subagent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentRole {
    text: String,
}

impl AgentRole {
    /// `prompt` is the body of the agent definition.
    pub fn new(prompt: &str) -> Self {
        Self {
            text: format!("{OPENING}{}{CLOSING}", prompt.trim()),
        }
    }

    /// The role of the planner session: a goal cut into PRs of size M, as a JSON plan.
    pub fn planner() -> Self {
        Self::new(PLANNER)
    }

    /// The text of the block, which the subagent writes once, at its start.
    pub fn render(&self) -> &str {
        &self.text
    }

    /// Whether `text` is a role block rendered by [`AgentRole::render`], as the journal holds it.
    pub fn is_role(text: &str) -> bool {
        text.starts_with(OPENING)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_block_holds_the_prompt_of_the_agent_and_is_recognized() {
        let role = AgentRole::new("You review code.\n");

        assert_eq!(
            role.render(),
            "<system-reminder>\n# role\nYou review code.\n</system-reminder>\n"
        );
        assert!(AgentRole::is_role(role.render()));
        assert!(!AgentRole::is_role("review src"));
        assert!(!crate::Environment::is_environment(role.render()));
        assert!(!crate::Instructions::is_context(role.render()));
    }
}
