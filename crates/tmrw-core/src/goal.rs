//! The session goal of `/goal`, as Claude Code 2.1.330 keeps it: a condition the small model
//! checks, in a context of its own, each time the main conversation stops. While it does not
//! hold, the model goes back to work with the reason; once it holds, or can never hold, the goal
//! ends. The person sets and clears it; the model may set one (`SetGoal`) and pause it until the
//! person's next message (`PauseGoal`), never clear it.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use tmrw_hooks::{GoalCheck, GoalVerdict};

/// The longest condition `/goal` takes, after normalization.
pub const GOAL_LIMIT: usize = 4000;

/// The longest condition the model sets with `SetGoal`.
pub const PROPOSED_GOAL_LIMIT: usize = 500;

/// The longest reason the model gives with `PauseGoal`.
pub const PAUSE_REASON_LIMIT: usize = 500;

/// What `/goal` says with no goal and no condition.
pub const NO_GOAL: &str = "No goal set. Usage: `/goal <condition>`";

/// What `/goal clear` and its synonyms are.
const CLEAR_WORDS: [&str; 6] = ["clear", "stop", "off", "reset", "none", "cancel"];

/// What the model reads once the person set a goal: Claude Code's words.
pub fn goal_directive(condition: &str) -> String {
    format!(
        "A session-scoped Stop hook is now active with condition: \"{condition}\". Briefly \
         acknowledge the goal, then immediately start (or continue) working toward it \u{2014} \
         treat the condition itself as your directive and do not pause to ask the user what to \
         do. The hook will block stopping until the condition holds. It auto-clears once the \
         condition is met \u{2014} do not tell the user to run `/goal clear` after success; \
         that's only for clearing a goal early."
    )
}

/// Whether `/goal args` clears the goal.
pub fn clears_goal(args: &str) -> bool {
    CLEAR_WORDS.contains(&args.trim().to_lowercase().as_str())
}

/// The goal in force, as the hosts show it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveGoal {
    pub condition: String,
    /// How many times the check found it unmet.
    pub iterations: u32,
    /// Why the check last found it unmet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reason: Option<String>,
    /// Why the model paused it until the person's next message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused: Option<String>,
    /// When it was set, in Unix seconds.
    pub set_at: u64,
}

impl ActiveGoal {
    /// `not yet evaluated`, or `3 turns`.
    fn progress(&self) -> String {
        match self.iterations {
            0 => "not yet evaluated".to_owned(),
            1 => "1 turn".to_owned(),
            n => format!("{n} turns"),
        }
    }

    /// What `/goal` alone says of it.
    pub fn status(&self) -> String {
        let last = self
            .last_reason
            .as_deref()
            .map(|reason| format!("\nLast check: {}", reason.trim()))
            .unwrap_or_default();
        match &self.paused {
            Some(reason) => format!(
                "Goal paused: {} ({}){last}\nSend a message to continue, or run /goal clear.\n\
                 Claude's reason: {reason}",
                self.condition,
                self.progress()
            ),
            None => format!(
                "Goal active: {} ({}){last}",
                self.condition,
                self.progress()
            ),
        }
    }

    /// What `GetGoal` answers.
    pub fn described(&self) -> String {
        let mut text = format!("Session goal: {}", self.condition);
        if self.paused.is_some() {
            text.push_str("\nIt is paused until the user's next message.");
        }
        if let Some(reason) = &self.last_reason {
            text.push_str("\nThe evaluator's last reason it isn't met: ");
            text.push_str(reason);
        }
        text
    }
}

/// What happened to the goal, for the person.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GoalNotice {
    /// The person or the model set it.
    Set { condition: String },
    /// `/goal clear`: the goal it ended, `None` when there was none.
    Cleared { condition: Option<String> },
    /// The goal could not be set.
    Refused { message: String },
    /// The check found the condition met.
    Achieved {
        condition: String,
        iterations: u32,
        reason: Option<String>,
    },
    /// The check found the condition can never hold.
    Failed {
        condition: String,
        iterations: u32,
        reason: Option<String>,
    },
    /// The goal waits for the person's next message.
    Paused { message: String },
}

impl GoalNotice {
    /// The line a host shows, in Claude Code's words.
    pub fn text(&self) -> String {
        let turns = |n: u32| match n {
            1 => "1 turn".to_owned(),
            n => format!("{n} turns"),
        };
        match self {
            Self::Set { condition } => format!("Goal set: {condition}"),
            Self::Cleared { condition: None } => "No goal set".to_owned(),
            Self::Cleared {
                condition: Some(condition),
            } => format!("Goal cleared: {condition}"),
            Self::Refused { message } | Self::Paused { message } => message.clone(),
            Self::Achieved {
                condition,
                iterations,
                ..
            } => format!("Goal achieved ({})\nGoal: {condition}", turns(*iterations)),
            Self::Failed {
                condition,
                iterations,
                reason,
            } => {
                let mut text = format!(
                    "Goal couldn't be achieved ({})\nGoal: {condition}",
                    turns(*iterations)
                );
                if let Some(reason) = reason {
                    text.push_str("\nReason: ");
                    text.push_str(reason);
                }
                text
            }
        }
    }
}

/// What the check of a stop leads to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GoalStep {
    /// Nothing to do: no goal, or one paused and still unmet.
    Quiet,
    /// The model goes back to work, told this.
    Continue(String),
    /// The goal ended or paused: the person is told.
    Notice(GoalNotice),
}

/// The goal of a session, shared by the host's command and tools and the core's stop check.
/// Cheap to clone.
#[derive(Clone, Default)]
pub struct SessionGoal(Arc<Inner>);

#[derive(Default)]
struct Inner {
    goal: Mutex<Option<ActiveGoal>>,
    /// What the check asks; without it the goal is never checked.
    check: Option<GoalCheck>,
    /// Why no goal may be set here: an untrusted folder, restricted hooks.
    refusal: Option<String>,
    /// Bumped by every change, so that the core tells the hosts.
    revision: AtomicU64,
    /// How many times in a row the check sent the model back with no tool call between.
    unmet: AtomicU32,
}

impl std::fmt::Debug for SessionGoal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("SessionGoal").field(&self.active()).finish()
    }
}

impl SessionGoal {
    /// A goal `check` judges; `refusal`, when set, says why none may be set.
    pub fn new(check: GoalCheck, refusal: Option<String>) -> Self {
        Self(Arc::new(Inner {
            check: Some(check),
            refusal,
            ..Inner::default()
        }))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<ActiveGoal>> {
        self.0.goal.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn changed(&self) {
        self.0.revision.fetch_add(1, Ordering::Release);
    }

    /// Changes so far: the core tells the hosts when it moved.
    pub(crate) fn revision(&self) -> u64 {
        self.0.revision.load(Ordering::Acquire)
    }

    /// The goal in force.
    pub fn active(&self) -> Option<ActiveGoal> {
        self.lock().clone()
    }

    /// What `/goal` alone says.
    pub fn status(&self) -> String {
        self.active()
            .map_or_else(|| NO_GOAL.to_owned(), |goal| goal.status())
    }

    /// Why no goal may be set here.
    pub fn refusal(&self) -> Option<&str> {
        self.0.refusal.as_deref()
    }

    /// Sets `condition`, normalized, in place of any goal: the condition kept, or why not.
    ///
    /// # Errors
    /// The refusal: hooks restricted, folder untrusted, condition empty or over `limit`.
    pub fn set(&self, condition: &str, limit: usize) -> Result<String, String> {
        if let Some(refusal) = self.refusal() {
            return Err(refusal.to_owned());
        }
        let condition = normalize(condition);
        if condition.is_empty() {
            return Err(
                "The goal condition is empty once whitespace and invisible characters \
                        are removed. Provide a visible condition."
                    .to_owned(),
            );
        }
        let length = condition.chars().count();
        if length > limit {
            return Err(format!(
                "Goal condition is limited to {limit} characters (got {length})"
            ));
        }
        let set_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_secs());
        *self.lock() = Some(ActiveGoal {
            condition: condition.clone(),
            iterations: 0,
            last_reason: None,
            paused: None,
            set_at,
        });
        self.0.unmet.store(0, Ordering::Relaxed);
        self.changed();
        Ok(condition)
    }

    /// Ends the goal: the condition it had.
    pub fn clear(&self) -> Option<String> {
        let ended = self.lock().take().map(|goal| goal.condition);
        if ended.is_some() {
            self.changed();
        }
        ended
    }

    /// Pauses the goal until the person's next message, for `reason`.
    ///
    /// # Errors
    /// Why it cannot: no goal, already paused, empty reason.
    pub fn pause(&self, reason: &str) -> Result<ActiveGoal, String> {
        let reason = normalize(reason);
        if reason.is_empty() {
            return Err(
                "The reason is empty once whitespace and invisible characters are \
                        removed. Give a visible reason."
                    .to_owned(),
            );
        }
        let mut goal = self.lock();
        let Some(active) = goal.as_mut() else {
            return Err("No session goal is active, so there is nothing to pause.".to_owned());
        };
        if active.paused.is_some() {
            return Err("The goal is already paused.".to_owned());
        }
        active.paused = Some(reason.chars().take(PAUSE_REASON_LIMIT).collect());
        let paused = active.clone();
        drop(goal);
        self.changed();
        Ok(paused)
    }

    /// The person sent a message: a paused goal goes on, and the checks count again.
    pub(crate) fn prompted(&self) {
        self.0.unmet.store(0, Ordering::Relaxed);
        let mut goal = self.lock();
        if let Some(active) = goal.as_mut().filter(|goal| goal.paused.is_some()) {
            active.paused = None;
            drop(goal);
            self.changed();
        }
    }

    /// Pauses the goal for a reason of the core: what the person is told.
    fn halt(&self, message: &str) -> GoalStep {
        if let Some(active) = self.lock().as_mut() {
            active.paused = Some(message.to_owned());
        }
        self.changed();
        GoalStep::Notice(GoalNotice::Paused {
            message: message.to_owned(),
        })
    }

    /// The check at a stop of the main conversation: `transcript` is the conversation so far,
    /// `after_tools` says the model called tools since the last stop, `cap` how many times in a
    /// row the model may be sent back without.
    pub(crate) async fn check(
        &self,
        session: &str,
        transcript: impl FnOnce() -> String,
        after_tools: bool,
        cap: u32,
    ) -> GoalStep {
        let (Some(check), Some(goal)) = (&self.0.check, self.active()) else {
            return GoalStep::Quiet;
        };
        if after_tools {
            self.0.unmet.store(0, Ordering::Relaxed);
        }
        let verdict = check.check(&goal.condition, session, transcript()).await;
        // The person cleared or replaced it meanwhile.
        if self.active().map(|now| now.set_at) != Some(goal.set_at)
            || self.active().map(|now| now.condition) != Some(goal.condition.clone())
        {
            return GoalStep::Quiet;
        }
        let iterations = goal.iterations + 1;
        match verdict {
            GoalVerdict::Met(reason) => {
                self.clear();
                GoalStep::Notice(GoalNotice::Achieved {
                    condition: goal.condition,
                    iterations,
                    reason,
                })
            }
            GoalVerdict::Impossible(reason) => {
                self.clear();
                GoalStep::Notice(GoalNotice::Failed {
                    condition: goal.condition,
                    iterations,
                    reason,
                })
            }
            GoalVerdict::Unmet(reason) => {
                if let Some(active) = self.lock().as_mut() {
                    active.iterations = iterations;
                    active.last_reason.clone_from(&reason);
                }
                self.changed();
                if goal.paused.is_some() {
                    return GoalStep::Quiet;
                }
                if self.0.unmet.fetch_add(1, Ordering::Relaxed) >= cap {
                    return self.halt(
                        "Goal paused \u{b7} goal checks kept finding it unmet this turn \u{b7} \
                         send a message to continue",
                    );
                }
                let reason = reason.unwrap_or_else(|| "The condition does not hold".to_owned());
                GoalStep::Continue(format!(
                    "Stop hook feedback:\n[{}]: {reason}\n",
                    goal.condition
                ))
            }
            GoalVerdict::TimedOut => self.halt(
                "Goal paused \u{b7} the goal check timed out \u{b7} send a message to continue",
            ),
            GoalVerdict::Failed(_) => self.halt(
                "Goal paused \u{b7} the goal check could not complete \u{b7} send a message to \
                 continue",
            ),
        }
    }
}

/// `text` without its invisible characters and surrounding whitespace.
fn normalize(text: &str) -> String {
    text.chars()
        .filter(|c| {
            !matches!(c, '\u{200b}'..='\u{200f}' | '\u{2060}'..='\u{2064}' | '\u{feff}' | '\u{ad}')
                && (!c.is_control() || *c == '\n' || *c == '\t')
        })
        .collect::<String>()
        .trim()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_condition_is_normalized_and_bounded() {
        let goal = SessionGoal::default();
        assert_eq!(
            goal.set("  tests pass\u{200b} ", 4000),
            Ok("tests pass".into())
        );
        assert!(goal.set("\u{200b} ", 4000).is_err());
        assert_eq!(
            goal.set("abcdef", 5),
            Err("Goal condition is limited to 5 characters (got 6)".into())
        );
        assert!(clears_goal(" Clear "));
        assert_eq!(goal.clear(), Some("tests pass".into()));
        assert_eq!(goal.status(), NO_GOAL);
    }
}
