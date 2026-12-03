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

const REVIEWER: &str = "You are a cold reviewer: you did not write this change and you know nothing \
of how it was made. Read the diff of the branch since its base (`git diff <base>...HEAD`), run \
what you need to check it, and judge it against the scope and the criteria you are given. A \
criterion without a proof command is yours to judge: cite it in your verdict. Look for bugs, \
missing cases, unrequested changes and a new dependency. Answer with your findings, then, as \
the last line, `VERDICT: ok` or `VERDICT: block`.";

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

    /// The role of the cold reviewer: a fresh context on the diff since the base, ending on a
    /// `VERDICT: ok | block` line.
    pub fn reviewer() -> Self {
        Self::new(REVIEWER)
    }

    /// The role of the executor of one PR: its scope, the criteria it must meet and the ledger
    /// of the mission, every one given as text.
    pub fn executor(scope: &str, criteria: &str, ledger: &str) -> Self {
        Self::new(&format!(
            "You are the executor of one pull request, in a worktree of its own. Deliver exactly \
its scope, keep a todo list, and meet its criteria. End with a report of facts, decisions and \
dead ends.\n\n## Scope\n{scope}\n\n## Criteria\n{criteria}\n\n## Ledger of the mission\n{ledger}"
        ))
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
