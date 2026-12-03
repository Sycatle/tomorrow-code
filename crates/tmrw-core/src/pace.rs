//! The effort by kind of step (#81): when no level is chosen (decision L12-1), a table (kind of
//! step × family of model) decides the effort of each call. The kind is read from the prompt and
//! from what the tools answered: a failure or the same calls again raise the effort at once, a
//! run of successes brings it down only after a few (hysteresis).

use serde_json::Value;
use tmrw_context::Family;
use tmrw_provider::Effort;

/// How many successful steps in a row bring the effort down from debugging.
const DOWN_AFTER: u32 = 3;

/// How many successful steps in a row bring the effort down after the session was stuck.
const DOWN_AFTER_STUCK: u32 = 6;

/// What a step of a turn does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StepKind {
    /// The turn asks for a plan.
    Plan,
    /// The first call of a turn: the first attempt.
    FirstTry,
    /// Calls that go on after tools that answered well.
    ToolLoop,
    /// After a failure, or the same calls again.
    Debug,
    /// The turn asks for a proof or a review.
    Review,
}

impl StepKind {
    /// The effort of the kind on a model of `family`.
    fn effort(self, family: Family) -> Effort {
        let deep = match family {
            Family::Claude | Family::Gpt => Effort::XHigh,
            Family::Gemini | Family::Local | Family::Generic => Effort::High,
        };
        match self {
            Self::Plan => deep,
            Self::Debug | Self::Review => Effort::High,
            Self::FirstTry => Effort::Medium,
            Self::ToolLoop => Effort::Low,
        }
    }

    /// The kind a prompt opens: a plan, a proof or a review, else a first attempt.
    fn of_prompt(text: &str) -> Self {
        let lowered = text.to_lowercase();
        let has = |words: &[&str]| {
            lowered
                .split(|c: char| !c.is_alphanumeric())
                .any(|word| words.contains(&word))
        };
        if has(&["plan", "design", "architecture", "architect"]) {
            Self::Plan
        } else if has(&["review", "prove", "proof", "verify", "audit"]) {
            Self::Review
        } else {
            Self::FirstTry
        }
    }
}

/// The table and where the steps of the turn stand.
#[derive(Debug, Clone)]
pub(crate) struct Pacer {
    family: Family,
    kind: StepKind,
    /// The kind the prompt opened, which the loop falls back to after a run of successes.
    opened: StepKind,
    successes: u32,
    /// The session was stuck: the effort is one level above the table until a longer run of
    /// successes.
    stuck: bool,
    /// The calls of the last step, to see the same ones again.
    last_calls: Vec<(String, Value)>,
}

impl Pacer {
    pub(crate) fn new(model: &str) -> Self {
        Self {
            family: Family::of(model),
            kind: StepKind::FirstTry,
            opened: StepKind::FirstTry,
            successes: 0,
            stuck: false,
            last_calls: Vec::new(),
        }
    }

    /// A prompt opens a turn: the effort of its first call.
    pub(crate) fn prompted(&mut self, text: &str) -> Effort {
        self.opened = StepKind::of_prompt(text);
        self.kind = self.opened;
        self.successes = 0;
        self.stuck = false;
        self.last_calls.clear();
        self.effort()
    }

    /// The session is stuck: the effort of the next call is above the table's, and comes down
    /// only after [`DOWN_AFTER_STUCK`] steps that went well.
    pub(crate) fn stuck(&mut self) -> Effort {
        self.stuck = true;
        self.kind = StepKind::Debug;
        self.successes = 0;
        self.effort()
    }

    /// The model made the calls `made` (tool and input), and one of them `failed` or none: the
    /// effort of the next call. A failure, or the very calls of the step before, raise it at
    /// once; it comes down only after [`DOWN_AFTER`] steps that went well.
    pub(crate) fn stepped(&mut self, made: Vec<(String, Value)>, failed: bool) -> Effort {
        let repeated = !made.is_empty() && made == self.last_calls;
        self.last_calls = made;
        if failed || repeated {
            self.kind = StepKind::Debug;
            self.successes = 0;
            return self.effort();
        }
        self.successes += 1;
        if self.stuck && self.successes >= DOWN_AFTER_STUCK {
            self.stuck = false;
        }
        self.kind = match self.kind {
            StepKind::Debug if self.stuck || self.successes < DOWN_AFTER => StepKind::Debug,
            StepKind::Plan | StepKind::Review => self.opened,
            _ => StepKind::ToolLoop,
        };
        self.effort()
    }

    fn effort(&self) -> Effort {
        let effort = self.kind.effort(self.family);
        match self.stuck {
            true => match effort {
                Effort::Low => Effort::Medium,
                Effort::Medium => Effort::High,
                Effort::High => Effort::XHigh,
                Effort::XHigh | Effort::Max => Effort::Max,
            },
            false => effort,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn call(command: &str) -> Vec<(String, Value)> {
        vec![("Bash".to_owned(), json!({ "command": command }))]
    }

    #[test]
    fn a_failure_raises_at_once_and_the_effort_comes_down_after_a_run_of_successes() {
        let mut pacer = Pacer::new("claude-sonnet-4-5");
        assert_eq!(pacer.prompted("fix the parser"), Effort::Medium);
        assert_eq!(pacer.stepped(call("ls"), false), Effort::Low);
        assert_eq!(pacer.stepped(call("test"), true), Effort::High);
        assert_eq!(pacer.stepped(call("a"), false), Effort::High);
        assert_eq!(pacer.stepped(call("b"), false), Effort::High);
        assert_eq!(pacer.stepped(call("c"), false), Effort::Low);
        assert_eq!(pacer.kind, StepKind::ToolLoop);
    }

    #[test]
    fn the_same_calls_again_are_debugging_and_a_plan_reasons_deep() {
        let mut pacer = Pacer::new("gpt-5.5");
        assert_eq!(pacer.prompted("Plan the migration"), Effort::XHigh);
        pacer.stepped(call("ls"), false);
        assert_eq!(pacer.stepped(call("ls"), false), Effort::High);
        assert_eq!(pacer.kind, StepKind::Debug);
    }
}
