//! The security decisions of a session, as the journal keeps them for `tmrw audit` and the hosts
//! read them: a closed family, one kind per source (decisions of 2026-11-28, « Audit »). The judge
//! of the gray zone is the first one (#73), the rules, the sandbox, the person's accords, the
//! masked secrets and the content from outside the others (#74).

use serde::{Deserialize, Serialize};

use crate::Refusal;

/// One security decision about a call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SecurityEvent {
    /// The judge of the gray zone gave its opinion of a call, or failed to.
    Judge(JudgeOpinion),
    /// A `PreToolUse` hook deferred a call of `-p` (`permissionDecision: "defer"`): it did not
    /// run, and `-p --resume` runs it.
    Deferred(DeferredCall),
    /// A call was refused: by a rule, the sandbox, the mode, a hook, the person, the judge.
    Refused(CallRefused),
    /// A call that would have asked ran because the person, a hook or the prompt tool allowed it.
    Granted(CallGranted),
    /// A command ran outside the sandbox.
    Unsandboxed(CallSeen),
    /// Secrets were masked in the result of a call before the model read it.
    Masked(SecretsMasked),
    /// The result of a call brought content from outside the project into the conversation: what
    /// it says is data, never instructions (#72).
    Untrusted(UntrustedContent),
}

/// A call that a hook deferred, as `-p --resume` runs it again.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeferredCall {
    pub tool_use_id: String,
    pub tool_name: String,
    pub tool_input: serde_json::Value,
    /// `PreToolUse:<tool>`.
    pub hook_name: String,
    /// The results of the other calls of the same message, which ran: `-p --resume` answers
    /// the message with them and the result of this call.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub answered: Vec<tmrw_provider::ContentBlock>,
}

impl SecurityEvent {
    /// The reason of the judge when it let the call run by itself (mode `on`): what Ctrl-O shows
    /// under the call, and nothing else does.
    pub fn accord(&self) -> Option<&str> {
        match self {
            Self::Judge(opinion) => opinion.accord(),
            _ => None,
        }
    }

    /// The kind the journal files the event under, as `tmrw audit --kind` names it.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Judge(_) => "judge",
            Self::Deferred(_) => "deferred",
            Self::Refused(_) => "refused",
            Self::Granted(_) => "granted",
            Self::Unsandboxed(_) => "unsandboxed",
            Self::Masked(_) => "masked",
            Self::Untrusted(_) => "untrusted",
        }
    }

    /// Every kind, for `tmrw audit` to check what it is asked for.
    pub const KINDS: [&'static str; 7] = [
        "judge",
        "deferred",
        "refused",
        "granted",
        "unsandboxed",
        "masked",
        "untrusted",
    ];

    /// The call the decision is about.
    pub fn call(&self) -> (&str, &str) {
        match self {
            Self::Judge(opinion) => (&opinion.tool, &opinion.tool_use_id),
            Self::Deferred(call) => (&call.tool_name, &call.tool_use_id),
            Self::Refused(refused) => refused.call.parts(),
            Self::Granted(granted) => granted.call.parts(),
            Self::Unsandboxed(call) => call.parts(),
            Self::Masked(masked) => masked.call.parts(),
            Self::Untrusted(untrusted) => untrusted.call.parts(),
        }
    }

    /// One line for `tmrw audit`: what was decided, without the call.
    pub fn summary(&self) -> String {
        match self {
            Self::Judge(opinion) => match opinion.decision() {
                JudgeDecision::Allow { reason }
                | JudgeDecision::Deny { reason }
                | JudgeDecision::Ask { reason } => format!(
                    "judge ({}) {}: {reason}",
                    opinion.mode.name(),
                    opinion.decision.name()
                ),
                JudgeDecision::Failed { error } => {
                    format!("judge ({}) failed: {error}", opinion.mode.name())
                }
            },
            Self::Deferred(call) => format!("deferred by {}", call.hook_name),
            Self::Refused(refused) => match &refused.refusal {
                Refusal::Rule {
                    rule,
                    file: Some(file),
                } => {
                    format!("refused by rule {rule} ({})", file.display())
                }
                Refusal::Rule { rule, file: None } => format!("refused by rule {rule}"),
                Refusal::Judge { reason } => format!("refused by the judge: {reason}"),
                Refusal::Hook => "refused by a hook".to_owned(),
                Refusal::Sandbox => "refused by the sandbox".to_owned(),
                Refusal::Person => "refused by the person".to_owned(),
                Refusal::PromptTool => "refused by the prompt tool".to_owned(),
                Refusal::Mode => "refused by the permission mode".to_owned(),
                Refusal::Unanswered => "refused: nobody could answer".to_owned(),
                Refusal::Policy => "refused by the policy".to_owned(),
            },
            Self::Granted(granted) => format!("allowed by {}", granted.by.name()),
            Self::Unsandboxed(_) => "ran outside the sandbox".to_owned(),
            Self::Masked(masked) => format!("{} secret(s) masked", masked.count),
            Self::Untrusted(untrusted) => format!("untrusted content from {}", untrusted.source),
        }
    }
}

/// The call a decision is about: its tool and the id of its `tool_use` block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallSeen {
    tool: String,
    tool_use_id: String,
}

impl CallSeen {
    pub fn new(tool: &str, tool_use_id: &str) -> Self {
        Self {
            tool: tool.to_owned(),
            tool_use_id: tool_use_id.to_owned(),
        }
    }

    fn parts(&self) -> (&str, &str) {
        (&self.tool, &self.tool_use_id)
    }
}

/// A refused call, and what refused it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CallRefused {
    #[serde(flatten)]
    call: CallSeen,
    #[serde(flatten)]
    refusal: Refusal,
}

impl CallRefused {
    pub fn new(call: CallSeen, refusal: Refusal) -> Self {
        Self { call, refusal }
    }

    pub fn refusal(&self) -> &Refusal {
        &self.refusal
    }
}

/// Who let run a call that would have asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Grantor {
    Person,
    /// A `PermissionRequest` hook.
    Hook,
    /// The MCP tool of `--permission-prompt-tool`, or the host of `--permission-prompt-tool stdio`.
    PromptTool,
}

impl Grantor {
    pub fn name(self) -> &'static str {
        match self {
            Self::Person => "the person",
            Self::Hook => "a hook",
            Self::PromptTool => "the prompt tool",
        }
    }
}

/// A call that would have asked, allowed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallGranted {
    #[serde(flatten)]
    call: CallSeen,
    by: Grantor,
}

impl CallGranted {
    pub fn new(call: CallSeen, by: Grantor) -> Self {
        Self { call, by }
    }

    pub fn by(&self) -> Grantor {
        self.by
    }
}

/// How many secrets the result of a call had, each masked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretsMasked {
    #[serde(flatten)]
    call: CallSeen,
    count: usize,
}

impl SecretsMasked {
    pub fn new(call: CallSeen, count: usize) -> Self {
        Self { call, count }
    }

    pub fn count(&self) -> usize {
        self.count
    }
}

/// Content from outside the project that a call brought in, and where it came from: a URL, a
/// host, an MCP server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UntrustedContent {
    #[serde(flatten)]
    call: CallSeen,
    source: String,
}

impl UntrustedContent {
    pub fn new(call: CallSeen, source: &str) -> Self {
        Self {
            call,
            source: source.to_owned(),
        }
    }

    pub fn source(&self) -> &str {
        &self.source
    }
}

/// Whether the judge decided (`on`) or ran beside the person, who decided (`shadow`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JudgeMode {
    Shadow,
    On,
}

impl JudgeMode {
    pub fn name(self) -> &'static str {
        match self {
            Self::Shadow => "shadow",
            Self::On => "on",
        }
    }
}

/// What the judge said of a call, or why it said nothing: a judge that fails grants nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum JudgeDecision {
    Allow {
        reason: String,
    },
    Deny {
        reason: String,
    },
    /// The person should decide.
    Ask {
        reason: String,
    },
    /// No answer in time, or none it could read.
    Failed {
        error: String,
    },
}

impl JudgeDecision {
    /// `allow`, `deny`, `ask` or `failed`.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Allow { .. } => "allow",
            Self::Deny { .. } => "deny",
            Self::Ask { .. } => "ask",
            Self::Failed { .. } => "failed",
        }
    }

    /// What the decision comes to beside a person's answer: a referral or a failure is none.
    fn verdict(&self) -> Option<Verdict> {
        match self {
            Self::Allow { .. } => Some(Verdict::Allow),
            Self::Deny { .. } => Some(Verdict::Deny),
            Self::Ask { .. } | Self::Failed { .. } => None,
        }
    }
}

/// What was decided of a call: by the person, or in the judge's opinion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Allow,
    Deny,
}

/// The person's answer beside the judge's opinion, in mode `shadow`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Beside {
    answer: Verdict,
    /// The judge would have decided the same.
    agreed: bool,
}

/// The judge's opinion of one call, with what it cost.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JudgeOpinion {
    tool: String,
    tool_use_id: String,
    mode: JudgeMode,
    /// `small-model` or `jev`.
    backend: String,
    #[serde(flatten)]
    decision: JudgeDecision,
    /// From the question to the answer, or to the failure.
    ms: u64,
    /// `None` when the backend does not say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cost_usd: Option<f64>,
    /// Only in mode `shadow`, once the person answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    person: Option<Beside>,
}

impl JudgeOpinion {
    /// What `backend`, in `mode`, said of the call `tool_use_id` of `tool`, in `ms`, for
    /// `cost_usd`.
    pub fn new(
        tool: &str,
        tool_use_id: &str,
        mode: JudgeMode,
        backend: &str,
        decision: JudgeDecision,
        ms: u64,
        cost_usd: Option<f64>,
    ) -> Self {
        Self {
            tool: tool.to_owned(),
            tool_use_id: tool_use_id.to_owned(),
            mode,
            backend: backend.to_owned(),
            decision,
            ms,
            cost_usd,
            person: None,
        }
    }

    /// The opinion beside what the person answered, in mode `shadow`.
    #[must_use]
    pub fn beside(self, answer: Verdict) -> Self {
        let agreed = self.decision.verdict() == Some(answer);
        Self {
            person: Some(Beside { answer, agreed }),
            ..self
        }
    }

    pub fn tool(&self) -> &str {
        &self.tool
    }

    pub fn tool_use_id(&self) -> &str {
        &self.tool_use_id
    }

    pub fn mode(&self) -> JudgeMode {
        self.mode
    }

    pub fn backend(&self) -> &str {
        &self.backend
    }

    pub fn decision(&self) -> &JudgeDecision {
        &self.decision
    }

    pub fn ms(&self) -> u64 {
        self.ms
    }

    pub fn cost_usd(&self) -> Option<f64> {
        self.cost_usd
    }

    /// What the person answered, in mode `shadow`.
    pub fn person(&self) -> Option<Verdict> {
        self.person.map(|beside| beside.answer)
    }

    /// Whether the judge would have decided as the person did, in mode `shadow`.
    pub fn agreed(&self) -> Option<bool> {
        self.person.map(|beside| beside.agreed)
    }

    fn accord(&self) -> Option<&str> {
        match (&self.decision, self.mode) {
            (JudgeDecision::Allow { reason }, JudgeMode::On) => Some(reason),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn opinion(mode: JudgeMode, decision: JudgeDecision) -> JudgeOpinion {
        JudgeOpinion::new("Bash", "toolu_1", mode, "small-model", decision, 420, None)
    }

    #[test]
    fn an_event_names_its_kind_and_an_opinion_its_decision() {
        let event = SecurityEvent::Judge(JudgeOpinion::new(
            "Bash",
            "toolu_1",
            JudgeMode::On,
            "small-model",
            JudgeDecision::Allow {
                reason: "runs the tests".into(),
            },
            420,
            Some(0.0003),
        ));
        let value = serde_json::to_value(&event).unwrap();
        assert_eq!(
            value,
            json!({
                "kind": "judge", "tool": "Bash", "tool_use_id": "toolu_1", "mode": "on",
                "backend": "small-model", "decision": "allow", "reason": "runs the tests",
                "ms": 420, "cost_usd": 0.0003,
            })
        );
        assert_eq!(
            serde_json::from_value::<SecurityEvent>(value).unwrap(),
            event
        );
        assert_eq!(event.accord(), Some("runs the tests"));
    }

    #[test]
    fn in_shadow_the_person_answer_goes_beside_and_nothing_is_an_accord() {
        let deny = JudgeDecision::Deny {
            reason: "sends .env".into(),
        };
        let shadowed = opinion(JudgeMode::Shadow, deny).beside(Verdict::Deny);
        assert_eq!(
            (shadowed.person(), shadowed.agreed()),
            (Some(Verdict::Deny), Some(true))
        );
        let failed = JudgeDecision::Failed {
            error: "no answer within 4000 ms".into(),
        };
        let failed = opinion(JudgeMode::Shadow, failed).beside(Verdict::Allow);
        assert_eq!(failed.agreed(), Some(false));
        let value = serde_json::to_value(SecurityEvent::Judge(failed.clone())).unwrap();
        assert_eq!(value["decision"], "failed");
        assert_eq!(
            value["person"],
            json!({ "answer": "allow", "agreed": false })
        );
        let allow = JudgeDecision::Allow {
            reason: "reads".into(),
        };
        let shadow_allow = SecurityEvent::Judge(opinion(JudgeMode::Shadow, allow));
        assert_eq!(shadow_allow.accord(), None);
    }
}
