//! What the skills invoked in a turn change until the next prompt, as in Claude Code: the tools
//! their `allowed-tools` allow and their `disallowed-tools` deny, their effort and their model.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use serde::{Deserialize, Serialize};
use tmrw_provider::Effort;

/// The effort and the model a skill asks for the rest of its turn.
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Steering {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// What the skills invoked in a turn change until the next prompt.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TurnGrants {
    allowed: Vec<String>,
    disallowed: Vec<String>,
    steering: Steering,
}

impl TurnGrants {
    pub(crate) fn new(allowed: Vec<String>, disallowed: Vec<String>, steering: Steering) -> Self {
        Self {
            allowed,
            disallowed,
            steering,
        }
    }

    /// The permission rules that allow what the mode alone would ask.
    pub fn allowed(&self) -> &[String] {
        &self.allowed
    }

    /// The permission rules that deny.
    pub fn disallowed(&self) -> &[String] {
        &self.disallowed
    }

    pub fn steering(&self) -> &Steering {
        &self.steering
    }

    /// These grants and then `later`'s: the rules of both, and the effort and the model of the
    /// later one where it names them.
    fn then(&mut self, later: TurnGrants) {
        self.allowed.extend(later.allowed);
        self.disallowed.extend(later.disallowed);
        if later.steering.effort.is_some() {
            self.steering.effort = later.steering.effort;
        }
        if later.steering.model.is_some() {
            self.steering.model = later.steering.model;
        }
    }
}

/// The skills of one conversation.
#[derive(Debug, Default)]
struct Turn {
    /// What the `/name` the person typed grants, from the prompt that carries it on.
    typed: Option<TurnGrants>,
    /// What the skills of the turn in progress grant, together.
    current: TurnGrants,
}

/// The skills invoked in the turn of each conversation, by session id. Cheap to clone: the
/// `Skill` tool, the commands the person types, the permissions and the core share one.
#[derive(Debug, Clone, Default)]
pub struct SkillTurns(Arc<Mutex<HashMap<String, Turn>>>);

impl SkillTurns {
    fn turns(&self) -> MutexGuard<'_, HashMap<String, Turn>> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The model loaded a skill in the turn of `session`: what it grants applies at once.
    pub fn invoked(&self, session: &str, grants: TurnGrants) {
        self.turns()
            .entry(session.to_owned())
            .or_default()
            .current
            .then(grants);
    }

    /// The person typed `/name` in the prompt `session` takes next: what the skill grants applies
    /// from that prompt on.
    pub fn typed(&self, session: &str, grants: TurnGrants) {
        self.turns().entry(session.to_owned()).or_default().typed = Some(grants);
    }

    /// `session` takes a prompt: what the skills of the last turn granted ends, and what the one
    /// the prompt invokes grants begins.
    pub fn prompted(&self, session: &str) {
        let mut turns = self.turns();
        let Some(turn) = turns.get_mut(session) else {
            return;
        };
        turn.current = turn.typed.take().unwrap_or_default();
        // A conversation whose turn has no skill holds nothing.
        if turn.current == TurnGrants::default() {
            turns.remove(session);
        }
    }

    /// What the skills invoked in the turn of `session` grant now.
    pub fn current(&self, session: &str) -> TurnGrants {
        self.turns()
            .get(session)
            .map(|turn| turn.current.clone())
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grants(allowed: &str, effort: Option<Effort>, model: Option<&str>) -> TurnGrants {
        TurnGrants::new(
            vec![allowed.to_owned()],
            Vec::new(),
            Steering {
                effort,
                model: model.map(str::to_owned),
            },
        )
    }

    #[test]
    fn a_loaded_skill_applies_at_once_and_ends_with_the_next_prompt() {
        let turns = SkillTurns::default();
        turns.invoked("s", grants("Bash(git:*)", Some(Effort::Low), None));
        turns.invoked("s", grants("Read", None, Some("haiku")));
        let current = turns.current("s");
        assert_eq!(current.allowed(), ["Bash(git:*)", "Read"]);
        assert_eq!(current.steering().effort, Some(Effort::Low));
        assert_eq!(current.steering().model.as_deref(), Some("haiku"));
        assert_eq!(turns.current("other"), TurnGrants::default());
        turns.prompted("s");
        assert_eq!(turns.current("s"), TurnGrants::default());
    }

    #[test]
    fn a_typed_skill_waits_for_its_prompt_and_lasts_its_turn() {
        let turns = SkillTurns::default();
        turns.invoked("s", grants("Read", None, None));
        turns.typed("s", grants("Write", Some(Effort::Max), None));
        assert_eq!(turns.current("s").allowed(), ["Read"]);
        turns.prompted("s");
        assert_eq!(turns.current("s").allowed(), ["Write"]);
        assert_eq!(turns.current("s").steering().effort, Some(Effort::Max));
        turns.prompted("s");
        assert_eq!(turns.current("s"), TurnGrants::default());
    }
}
