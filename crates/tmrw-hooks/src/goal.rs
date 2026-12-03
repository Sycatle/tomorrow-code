//! The stop check of a session goal (`/goal`): Claude Code 2.1.330 sets it as a session `Stop`
//! hook of type `prompt` whose prompt is the condition. The small model judges the conversation
//! in a context of its own, with the words of the model hooks of `Stop`.

use std::sync::Arc;
use std::time::Duration;

use crate::judge::{Judge, Judgement};
use crate::model::{DECIDES, STOP_SYSTEM, verdict};

/// How long the check may take, as a `prompt` hook.
const TIMEOUT: Duration = Duration::from_secs(30);

/// What the check found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GoalVerdict {
    /// The condition holds: the goal ends.
    Met(Option<String>),
    /// It does not yet: the model goes back to work, told why.
    Unmet(Option<String>),
    /// It never can: the goal ends unmet.
    Impossible(Option<String>),
    /// The check timed out.
    TimedOut,
    /// The check could not judge.
    Failed(String),
}

/// Judges whether the condition of a goal holds in a conversation.
#[derive(Clone)]
pub struct GoalCheck {
    judge: Arc<dyn Judge>,
}

impl std::fmt::Debug for GoalCheck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("GoalCheck")
    }
}

impl GoalCheck {
    pub fn new(judge: Arc<dyn Judge>) -> Self {
        Self { judge }
    }

    /// Whether `condition` holds in `transcript`, the conversation of session `session`.
    pub async fn check(&self, condition: &str, session: &str, transcript: String) -> GoalVerdict {
        let judgement = Judgement {
            system: format!("{STOP_SYSTEM}\n\n{DECIDES}"),
            prompt: format!(
                "Based on the conversation transcript above, has the following stopping \
                 condition been satisfied? Answer based on transcript evidence only.\n\
                 Condition: {condition}"
            ),
            model: None,
            investigate: false,
            session: session.to_owned(),
            transcript: Some(transcript),
            transcript_path: String::new(),
        };
        let answer = match tokio::time::timeout(TIMEOUT, self.judge.judge(judgement)).await {
            Err(_) => return GoalVerdict::TimedOut,
            Ok(Err(error)) => return GoalVerdict::Failed(error),
            Ok(Ok(answer)) => answer,
        };
        match verdict(&answer) {
            Err(error) => GoalVerdict::Failed(error),
            Ok((true, reason, _)) => GoalVerdict::Met(reason),
            Ok((false, reason, true)) => GoalVerdict::Impossible(reason),
            Ok((false, reason, false)) => GoalVerdict::Unmet(reason),
        }
    }
}
