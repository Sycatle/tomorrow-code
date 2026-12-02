//! What the skills invoked in a turn change in the requests until the next prompt, as in Claude
//! Code: their effort and their model ([`tmrw_tools::SkillTurns`]).

use tmrw_provider::{ClaudeModel, Effort};
use tmrw_tools::SkillTurns;

/// The effort and the model the skills of the turn of one conversation ask for.
#[derive(Debug, Default)]
pub(crate) struct TurnSteering {
    /// Where the skills invoked tell what they ask; `None` for a session that takes none.
    turns: Option<SkillTurns>,
    /// The model the requests of the turn go to, in place of the session's.
    model: Option<String>,
    /// The effort the turn asks for, as last read.
    effort: Option<Effort>,
}

impl TurnSteering {
    pub(crate) fn new(turns: Option<SkillTurns>) -> Self {
        Self {
            turns,
            ..Self::default()
        }
    }

    /// `session` takes a prompt: what the skills of its last turn asked for ends there, and what
    /// the one the prompt invokes asks for begins.
    pub(crate) fn prompted(&self, session: &str) {
        if let Some(turns) = &self.turns {
            turns.prompted(session);
        }
    }

    /// Reads what the skills of the turn of `session`, on `model`, ask for now. Returns the
    /// effort of the turn when it changed since the last read.
    pub(crate) fn read(&mut self, session: &str, model: &str) -> Option<Option<Effort>> {
        let steering = self.turns.as_ref()?.current(session).steering().clone();
        self.model = steering
            .model
            .as_deref()
            .and_then(|asked| other_claude_model(model, asked));
        (steering.effort != self.effort).then(|| {
            self.effort = steering.effort;
            steering.effort
        })
    }

    /// The model the requests of the turn go to, when a skill asked for another one.
    pub(crate) fn model(&self) -> Option<&str> {
        self.model.as_deref()
    }
}

/// The model `asked` names (an alias of Claude Code or a full name) when it is another Claude
/// model than `model`: a session on another provider keeps its own.
fn other_claude_model(model: &str, asked: &str) -> Option<String> {
    let asked = ClaudeModel::alias(asked).unwrap_or(asked);
    (asked != model && ClaudeModel::parse(model).is_some() && ClaudeModel::parse(asked).is_some())
        .then(|| asked.to_owned())
}

#[cfg(test)]
mod tests {
    use tmrw_tools::{SkillDef, Skills};

    use super::*;

    fn turns_with(header: &str) -> (SkillTurns, tmrw_tools::TurnGrants) {
        let def = SkillDef::parse(
            &format!("---\n{header}\n---\nBody\n"),
            "s",
            "/s/SKILL.md".into(),
            tmrw_tools::Form::Skill,
        );
        let skills = Skills::from_defs(vec![def]);
        (
            SkillTurns::default(),
            skills.find("s").unwrap().for_the_turn(),
        )
    }

    #[test]
    fn a_skill_steers_its_turn_to_its_effort_and_model_until_the_next_prompt() {
        let (turns, grants) = turns_with("effort: high\nmodel: haiku");
        let mut steering = TurnSteering::new(Some(turns.clone()));
        assert_eq!(steering.read("a", "claude-opus-5-5"), None);
        turns.invoked("a", grants);
        assert_eq!(
            steering.read("a", "claude-opus-5-5"),
            Some(Some(Effort::High))
        );
        assert_eq!(steering.model(), Some("claude-haiku-5-5"));
        assert_eq!(steering.read("a", "claude-opus-5-5"), None, "unchanged");
        steering.prompted("a");
        assert_eq!(steering.read("a", "claude-opus-5-5"), Some(None));
        assert_eq!(steering.model(), None);
    }

    #[test]
    fn a_session_on_another_provider_keeps_its_model() {
        assert_eq!(other_claude_model("gpt-6", "haiku"), None);
        assert_eq!(other_claude_model("claude-haiku-5-5", "haiku"), None);
        assert_eq!(
            other_claude_model("claude-opus-5-5", "claude-sonnet-5-5"),
            Some("claude-sonnet-5-5".into())
        );
        assert_eq!(other_claude_model("claude-opus-5-5", "gpt-6"), None);
    }
}
