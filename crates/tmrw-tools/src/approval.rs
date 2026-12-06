//! Asking a person before a call runs.
//!
//! A tool that must ask (the permission guard of the host) calls [`ask_user`]. The session that runs
//! the call has set an [`Approver`] around it: `tmrw-core` routes the question to the client and
//! waits for the answer. Without one, nobody can be asked.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};

tokio::task_local! {
    /// Who answers the questions of the call that runs. `tmrw-core` sets it around every tool call.
    pub static APPROVER: Arc<dyn Approver>;
}

/// What a person is asked about a call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    pub tool: String,
    /// The subagent that makes the call; `None` for the main conversation.
    pub agent: Option<String>,
    /// What the question is about, which decides what it shows and the answers it takes.
    pub topic: Topic,
}

impl Question {
    /// Whether `answer` answers this question: a refusal answers any question, a plain yes any
    /// but an inquiry, a mode to work in only a plan to approve, a rewritten input only a call,
    /// replies only an inquiry. A host
    /// replaces any other answer with a refusal, so that no client changes what the question does
    /// not offer.
    pub fn accepts(&self, answer: &Answer) -> bool {
        match answer {
            Answer::Deny { .. } => true,
            Answer::Allow => !matches!(self.topic, Topic::Inquiry(_)),
            Answer::AllowIn { .. } => matches!(self.topic, Topic::ExitPlan { .. }),
            Answer::Edited { .. } => matches!(self.topic, Topic::Call { .. }),
            Answer::Replied { .. } => matches!(self.topic, Topic::Inquiry(_)),
        }
    }
}

/// What a question is about: a call to let run, or a step of plan mode, which has Claude Code's
/// own choices. Each kind of question is a variant with what it shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Topic {
    /// Run the call or not.
    Call {
        /// The input of the call in a line: the command, the path, the URL.
        summary: String,
        /// Why the policy does not allow the call by itself.
        reason: String,
        /// The allow rule that would let the same calls run without asking again.
        rule: Option<String>,
        /// Claude Code's note on a command that may lose something; an irreversible one is
        /// shown in red and offers no rule.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        caution: Option<Caution>,
    },
    /// `EnterPlanMode`: plan before coding, or start now.
    EnterPlan,
    /// `ExitPlanMode`: the plan the model wrote, to approve with edits accepted or approved one by
    /// one, or to keep planning with what to change.
    ExitPlan {
        /// The plan; `None` when none was written.
        plan: Option<String>,
        /// Where the plan is kept.
        file: Option<String>,
    },
    /// `AskUserQuestion`: questions with choices that the person answers ([`Answer::Replied`])
    /// rather than allowing a call.
    Inquiry(Inquiry),
}

/// Claude Code's note on a command that may lose something (`Note: may discard uncommitted
/// changes`), and whether only a person's answer for this call lets it run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Caution {
    pub note: String,
    pub irreversible: bool,
}

/// Questions the model puts to the person, each with its choices: 1 to 4 questions of distinct
/// texts, each with 2 to 4 options of distinct labels. A client keys the answers by the text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RawInquiry")]
pub struct Inquiry {
    questions: Vec<InquiryQuestion>,
}

#[derive(Deserialize)]
struct RawInquiry {
    questions: Vec<InquiryQuestion>,
}

/// What a client sends back may be a form of an MCP server: the rules of [`Inquiry::form`].
impl TryFrom<RawInquiry> for Inquiry {
    type Error = String;

    fn try_from(raw: RawInquiry) -> Result<Self, String> {
        Self::form(raw.questions)
    }
}

impl Inquiry {
    /// # Errors
    /// What the questions break of the rules above, in a sentence for the model.
    pub fn new(questions: Vec<InquiryQuestion>) -> Result<Self, String> {
        if !(1..=4).contains(&questions.len()) {
            return Err(format!("ask 1 to 4 questions, not {}", questions.len()));
        }
        if let Some(question) = questions
            .iter()
            .find(|question| !(2..=4).contains(&question.options.len()))
        {
            return Err(format!(
                "\"{}\" has {} options; give 2 to 4",
                question.question,
                question.options.len()
            ));
        }
        // Claude Code's refine: the answers are keyed by question, and an option by its label.
        let mut texts = HashSet::new();
        let unique = questions.iter().all(|question| {
            let mut labels = HashSet::new();
            texts.insert(question.question.as_str())
                && question
                    .options
                    .iter()
                    .all(|option| labels.insert(option.label.as_str()))
        });
        if !unique {
            return Err(
                "Question texts must be unique, option labels must be unique within each question"
                    .into(),
            );
        }
        Ok(Self { questions })
    }

    /// The fields of a form an MCP server asks for: 1 to 4 questions of distinct texts, each
    /// with at most 4 options of distinct labels. A question without options is answered by
    /// writing.
    ///
    /// # Errors
    /// What the questions break of those rules.
    pub fn form(questions: Vec<InquiryQuestion>) -> Result<Self, String> {
        if !(1..=4).contains(&questions.len()) {
            return Err(format!("ask 1 to 4 questions, not {}", questions.len()));
        }
        let mut texts = HashSet::new();
        let fits = questions.iter().all(|question| {
            let mut labels = HashSet::new();
            question.options.len() <= 4
                && texts.insert(question.question.as_str())
                && question
                    .options
                    .iter()
                    .all(|option| labels.insert(option.label.as_str()))
        });
        if !fits {
            return Err("a form has distinct questions with at most 4 distinct options".into());
        }
        Ok(Self { questions })
    }

    pub fn questions(&self) -> &[InquiryQuestion] {
        &self.questions
    }

    /// The answers the model recommends: the options its labels mark "(Recommended)". `None`
    /// unless every question has one, as a question without a recommendation never applies by
    /// itself.
    pub fn recommended(&self) -> Option<BTreeMap<String, Reply>> {
        self.questions
            .iter()
            .map(|question| {
                let marked = question
                    .options
                    .iter()
                    .filter(|option| option.label.contains(RECOMMENDED))
                    .map(|option| option.label.clone())
                    .collect::<Vec<_>>();
                let picked = match question.multi_select {
                    true => marked,
                    false => marked.into_iter().take(1).collect(),
                };
                (!picked.is_empty()).then(|| (question.question.clone(), Reply::Picked(picked)))
            })
            .collect()
    }
}

/// One question and the options the person picks from; they may write their own answer too.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InquiryQuestion {
    pub question: String,
    /// A short label for the question, a dozen characters.
    pub header: String,
    pub options: Vec<InquiryOption>,
    /// Several options may be picked.
    #[serde(rename = "multiSelect", default)]
    pub multi_select: bool,
}

/// An option of a question.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InquiryOption {
    pub label: String,
    pub description: String,
    /// What the client shows when the option has the focus: a mockup, a snippet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
}

/// The mode an approved plan goes on in: Claude Code's two choices, and nothing else.
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ApprovedMode {
    /// The edits are accepted (`acceptEdits`).
    AcceptEdits,
    /// Each edit is approved (`default`).
    Default,
}

/// Why the auto mode cannot be reached now: Shift+Tab and the web pass it by, saying so.
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutoUnavailable {
    /// The fast tier is on: the auto mode is off while it is.
    FastMode,
    /// No classifier judges the calls: the judge's backend is unknown.
    NoClassifier,
    /// The user switched the judge off (`judge.mode: off`, `TMRW_JUDGE=off`).
    ClassifierOff,
}

/// Where an allow rule that the person gives from a question is kept: Claude Code's destinations
/// `session`, `localSettings` and `userSettings`, in tmrw's own files (ADR 0019).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RuleScope {
    /// The running session only: nothing is written.
    Session,
    /// This project, for this person: `.tmrw/tmrw.local.jsonc`.
    #[default]
    LocalSettings,
    /// Every project of this person: `~/.config/tmrw/tmrw.jsonc`.
    UserSettings,
}

impl RuleScope {
    /// The scope after this one, in the order a client goes through them.
    #[must_use]
    pub fn next(self) -> Self {
        match self {
            Self::LocalSettings => Self::UserSettings,
            Self::UserSettings => Self::Session,
            Self::Session => Self::LocalSettings,
        }
    }
}

#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Answer {
    Allow,
    /// Approve the plan, and work in `mode` from then on. Only [`Topic::ExitPlan`] takes it.
    AllowIn {
        mode: ApprovedMode,
    },
    /// Run the call with `updated_input`, which the person rewrote from the call's own (an edit
    /// retouched in their editor), as Claude Code's `updatedInput`; the model is told. Only
    /// [`Topic::Call`] takes it.
    Edited {
        updated_input: serde_json::Value,
    },
    /// `instruction` is what the person says to do instead; the model reads it.
    Deny {
        instruction: Option<String>,
    },
    /// The answers to an [`Inquiry`], by the text of the question. A question left out was not
    /// answered. Only [`Topic::Inquiry`] takes it.
    Replied {
        replies: BTreeMap<String, Reply>,
        /// What the person added to an answer, by the text of the question: Claude Code's
        /// `annotations[question].notes`.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        notes: BTreeMap<String, String>,
    },
}

/// The answer to one question of an [`Inquiry`].
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(rename = "InquiryReply"))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum Reply {
    /// The labels of the options picked, in their order.
    Picked(Vec<String>),
    /// What the person wrote instead.
    Wrote(String),
}

/// The mark the model puts on the option it recommends.
const RECOMMENDED: &str = "(Recommended)";

pub trait Approver: Send + Sync {
    /// Parks `question` in the inbox of a session nobody attends and resolves with the id of the
    /// decision, without waiting for its answer. `None` when the session has a person to ask.
    fn park(&self, _question: Question) -> Option<BoxFuture<'static, Result<String, String>>> {
        None
    }

    /// Resolves with the answer of the person. A question nobody can answer any more is a
    /// refusal.
    fn ask(&self, question: Question) -> BoxFuture<'static, Answer>;
}

/// Asks the approver of the running call. `None` when the call has none: nobody can be asked.
/// Parks the question in the inbox through the approver of the running call: `None` when the
/// session has a person to ask instead.
pub async fn park_user(question: Question) -> Option<Result<String, String>> {
    let approver = APPROVER.try_with(Arc::clone).ok()?;
    Some(approver.park(question)?.await)
}

pub async fn ask_user(question: Question) -> Option<Answer> {
    let approver = APPROVER.try_with(Arc::clone).ok()?;
    Some(approver.ask(question).await)
}

/// The approver of the running call, for a session it starts: a subagent asks through it.
pub fn current_approver() -> Option<Arc<dyn Approver>> {
    APPROVER.try_with(Arc::clone).ok()
}

/// Passes the questions of a subagent to the approver of the session that launched it, with the
/// name of the agent. The outermost agent keeps its name.
pub struct OnBehalfOf {
    parent: Arc<dyn Approver>,
    agent: String,
}

impl OnBehalfOf {
    pub fn new(parent: Arc<dyn Approver>, agent: impl Into<String>) -> Self {
        Self {
            parent,
            agent: agent.into(),
        }
    }
}

impl Approver for OnBehalfOf {
    fn ask(&self, mut question: Question) -> BoxFuture<'static, Answer> {
        question.agent.get_or_insert_with(|| self.agent.clone());
        self.parent.ask(question)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn question(topic: Topic) -> Question {
        Question {
            tool: "t".into(),
            agent: None,
            topic,
        }
    }

    #[test]
    fn only_a_plan_takes_a_mode_to_work_in() {
        let mode = Answer::AllowIn {
            mode: ApprovedMode::AcceptEdits,
        };
        let call = question(Topic::Call {
            summary: "ls".into(),
            reason: "r".into(),
            rule: None,
            caution: None,
        });
        let plan = question(Topic::ExitPlan {
            plan: None,
            file: None,
        });
        for asked in [&call, &question(Topic::EnterPlan), &plan] {
            assert!(asked.accepts(&Answer::Allow));
            assert!(asked.accepts(&Answer::Deny { instruction: None }));
        }
        assert!(!call.accepts(&mode));
        assert!(!question(Topic::EnterPlan).accepts(&mode));
        assert!(plan.accepts(&mode));
        let edited = Answer::Edited {
            updated_input: serde_json::json!({"command": "ls -a"}),
        };
        assert!(call.accepts(&edited));
        assert!(!plan.accepts(&edited));
        assert!(!question(inquiry()).accepts(&edited));
    }

    fn inquiry() -> Topic {
        let option = |label: &str| InquiryOption {
            label: label.into(),
            description: "-".into(),
            preview: None,
        };
        Topic::Inquiry(
            Inquiry::new(vec![InquiryQuestion {
                question: "Which?".into(),
                header: "H".into(),
                options: vec![option("a"), option("b")],
                multi_select: false,
            }])
            .unwrap(),
        )
    }

    #[test]
    fn an_inquiry_takes_only_replies_and_only_an_inquiry_takes_them() {
        let replied = Answer::Replied {
            replies: BTreeMap::from([("Which?".to_owned(), Reply::Picked(vec!["a".into()]))]),
            notes: BTreeMap::new(),
        };
        let asked = question(inquiry());
        assert!(asked.accepts(&replied));
        assert!(asked.accepts(&Answer::Deny { instruction: None }));
        assert!(!asked.accepts(&Answer::Allow));
        assert!(!asked.accepts(&Answer::AllowIn {
            mode: ApprovedMode::Default
        }));
        let others = [
            question(Topic::Call {
                summary: "ls".into(),
                reason: "r".into(),
                rule: None,
                caution: None,
            }),
            question(Topic::EnterPlan),
            question(Topic::ExitPlan {
                plan: None,
                file: None,
            }),
        ];
        for other in &others {
            assert!(!other.accepts(&replied), "{:?}", other.topic);
        }
    }

    #[test]
    fn a_mode_is_one_of_claude_codes_two_names_and_nothing_else() {
        let wire = |mode| serde_json::to_value(Answer::AllowIn { mode }).unwrap();
        assert_eq!(wire(ApprovedMode::AcceptEdits)["mode"], "acceptEdits");
        assert_eq!(wire(ApprovedMode::Default)["mode"], "default");
        for other in ["plan", "bypassPermissions", "dontAsk", "auto", "manual"] {
            let answer = serde_json::json!({ "type": "allow_in", "mode": other });
            assert!(serde_json::from_value::<Answer>(answer).is_err(), "{other}");
        }
    }
}
