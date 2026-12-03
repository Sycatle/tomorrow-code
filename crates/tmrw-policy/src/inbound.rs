//! Which messages from other sessions a session accepts (`crossSessionInbound`,
//! `dialogExpiry`), as Claude Code 2.1.330 reads them: the user's settings set the level, the
//! project's and the local ones can only harden it, the managed ones have the last word. A value
//! that is not one holds the messages (user, project) or refuses them (managed) until fixed.

use std::time::Duration;

use serde_json::Value;

use crate::Source;

/// How long the user has to answer a held message when no setting says.
const DEFAULT_EXPIRY: Duration = Duration::from_secs(300);

/// What `crossSessionInbound` says, from the most open to the most closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Level {
    /// Every message is delivered.
    Allow,
    /// Delivered, except to a session in bypass permissions or of another class of mode.
    Auto,
    /// Every message waits for the user.
    Ask,
    /// No message is accepted.
    Deny,
}

impl Level {
    fn parse(value: &Value) -> Option<Self> {
        match value.as_str()? {
            "allow" => Some(Self::Allow),
            "auto" => Some(Self::Auto),
            "ask" => Some(Self::Ask),
            "deny" => Some(Self::Deny),
            _ => None,
        }
    }
}

/// What becomes of a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Deliver,
    /// Waits for the user's approval.
    Hold,
    /// Not accepted: the sender is told `why`.
    Refuse(String),
}

/// The policy of one session for the messages it receives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboundPolicy {
    level: Level,
    expiry: Duration,
    /// The managed settings are invalid: nothing is accepted.
    managed_invalid: bool,
    /// A setting of the user, the project or the local files is invalid: everything is held.
    held_invalid: bool,
}

impl Default for InboundPolicy {
    fn default() -> Self {
        Self {
            level: Level::Auto,
            expiry: DEFAULT_EXPIRY,
            managed_invalid: false,
            held_invalid: false,
        }
    }
}

impl InboundPolicy {
    /// Reads the settings `files` (each with its source) and the `managed` ones.
    pub fn read(files: &[(Source, Value)], managed: Option<&Value>) -> Self {
        let mut policy = Self::default();
        // The user's first; the project's and the local ones then only harden.
        let user = files.iter().filter(|(source, _)| *source == Source::User);
        let others = files.iter().filter(|(source, _)| *source != Source::User);
        for (source, json) in user.chain(others) {
            policy.take(*source, json, false);
        }
        if let Some(managed) = managed {
            policy.take(Source::User, managed, true);
        }
        policy
    }

    fn take(&mut self, source: Source, json: &Value, managed: bool) {
        let invalid = if managed {
            &mut self.managed_invalid
        } else {
            &mut self.held_invalid
        };
        if let Some(value) = json.get("crossSessionInbound") {
            match Level::parse(value) {
                Some(level) if managed || source == Source::User => self.level = level,
                Some(level) => self.level = self.level.max(level),
                None => *invalid = true,
            }
        }
        if let Some(value) = json.get("dialogExpiry") {
            match value.as_u64().filter(|seconds| *seconds > 0) {
                Some(seconds) => self.expiry = Duration::from_secs(seconds),
                None => *invalid = true,
            }
        }
    }

    /// How long a held message waits for the user.
    pub fn expiry(&self) -> Duration {
        self.expiry
    }

    /// What becomes of a message sent from a session in `from` mode to one in `to` mode.
    pub fn judge(&self, from: &str, to: &str) -> Verdict {
        if self.managed_invalid {
            return Verdict::Refuse(
                "the managed settings of this machine are invalid, so no session accepts messages"
                    .into(),
            );
        }
        if self.held_invalid {
            return Verdict::Hold;
        }
        match self.level {
            Level::Deny => Verdict::Refuse("this session accepts no messages".into()),
            Level::Ask => Verdict::Hold,
            Level::Allow => Verdict::Deliver,
            Level::Auto if to == "bypassPermissions" || class(from) != class(to) => Verdict::Hold,
            Level::Auto => Verdict::Deliver,
        }
    }
}

/// The class of a mode: sessions of one class trust each other's messages.
fn class(mode: &str) -> u8 {
    match mode {
        "bypassPermissions" => 2,
        "auto" => 1,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn project_only_hardens_and_managed_decides() {
        let files = [
            (Source::User, json!({"crossSessionInbound": "ask"})),
            (Source::Project, json!({"crossSessionInbound": "allow"})),
        ];
        let policy = InboundPolicy::read(&files, None);
        assert_eq!(policy.judge("default", "default"), Verdict::Hold);
        let managed = json!({"crossSessionInbound": "allow", "dialogExpiry": 30});
        let policy = InboundPolicy::read(&files, Some(&managed));
        assert_eq!(
            policy.judge("default", "bypassPermissions"),
            Verdict::Deliver
        );
        assert_eq!(policy.expiry(), Duration::from_secs(30));
    }

    #[test]
    fn default_holds_bypass_and_other_classes() {
        let policy = InboundPolicy::default();
        assert_eq!(policy.judge("default", "acceptEdits"), Verdict::Deliver);
        assert_eq!(policy.judge("default", "bypassPermissions"), Verdict::Hold);
        assert_eq!(policy.judge("auto", "default"), Verdict::Hold);
    }

    #[test]
    fn invalid_values_hold_or_refuse() {
        let user = [(Source::User, json!({"dialogExpiry": "soon"}))];
        assert_eq!(
            InboundPolicy::read(&user, None).judge("a", "a"),
            Verdict::Hold
        );
        let managed = json!({"crossSessionInbound": "sometimes"});
        assert!(matches!(
            InboundPolicy::read(&[], Some(&managed)).judge("a", "a"),
            Verdict::Refuse(_)
        ));
    }
}
