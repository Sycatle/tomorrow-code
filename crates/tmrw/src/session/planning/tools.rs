//! `EnterPlanMode` and `ExitPlanMode`, with Claude Code's descriptions, schemas, questions and
//! results. Only the terminal client has them, deferred behind `ToolSearch` as in Claude Code:
//! `claude -p` disables both, since nobody is there to approve.

use std::sync::Arc;

use futures::future::BoxFuture;
use serde_json::{Value, json};
use tmrw_provider::{ToolContent, ToolSpec};
use tmrw_tools::{Answer, CALLER, Failure, Question, Refusal, Tool, Topic, ask_user};

use super::{Plans, read_plan};
use crate::cli::PermissionMode;

pub const ENTER: &str = "EnterPlanMode";
pub const EXIT: &str = "ExitPlanMode";

const ENTERED: &str = "Entered plan mode. You should now focus on exploring the codebase and \
designing an implementation approach.

In plan mode, you should:
1. Thoroughly explore the codebase to understand existing patterns
2. Identify similar features and architectural approaches
3. Consider multiple approaches and their trade-offs
4. Use AskUserQuestion if you need to clarify the approach
5. Design a concrete implementation strategy
6. When ready, use ExitPlanMode to present your plan for approval

Remember: DO NOT write or edit any files yet. This is a read-only exploration and planning phase.";

/// What the model reads when the person says no and nothing more.
const REJECTED: &str = "The user doesn't want to proceed with this tool use. The tool use was \
rejected (eg. if it was a file edit, the new_string was NOT written to the file). STOP what you \
are doing and wait for the user to tell you how to proceed.";

/// What the model reads before what the person said instead.
const REJECTED_SAYING: &str = "The user doesn't want to proceed with this tool use. The tool use \
was rejected (eg. if it was a file edit, the new_string was NOT written to the file). To tell you \
how to proceed, the user said:\n";

/// The refusal for a person who said no, with what they said, if anything.
fn rejected(answer: Option<Answer>) -> Failure {
    let instruction = match answer {
        Some(Answer::Deny { instruction }) => instruction,
        _ => None,
    };
    let text = match instruction.filter(|text| !text.trim().is_empty()) {
        Some(text) => format!("{REJECTED_SAYING}{text}"),
        None => REJECTED.to_owned(),
    };
    Failure::denied(text, Refusal::Person)
}

/// Whether the call comes from a subagent rather than the main conversation.
fn from_subagent() -> bool {
    CALLER.try_with(|caller| caller.depth > 0).unwrap_or(false)
}

/// The session the call belongs to.
fn session() -> String {
    CALLER
        .try_with(|caller| caller.session.to_string())
        .unwrap_or_default()
}

/// Asks the person to approve entering plan mode, unless the session is in it already.
pub struct EnterPlanMode {
    plans: Arc<Plans>,
}

impl EnterPlanMode {
    pub fn new(plans: Arc<Plans>) -> Self {
        Self { plans }
    }
}

impl Tool for EnterPlanMode {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            defer_loading: false,
            name: ENTER.into(),
            description: include_str!("enter.md").into(),
            input_schema: json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "properties": {},
                "additionalProperties": false,
            }),
        }
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            self.call_content(input)
                .await
                .map(|content| content.text())
                .map_err(|failure| failure.into_content().text())
        })
    }

    fn call_content(&self, _input: Value) -> BoxFuture<'_, Result<ToolContent, Failure>> {
        Box::pin(async move {
            if from_subagent() {
                return Err(Failure::error(
                    "EnterPlanMode tool cannot be used in agent contexts",
                ));
            }
            let permissions = self.plans.permissions();
            if permissions.mode() != PermissionMode::Plan {
                let question = Question {
                    tool: ENTER.into(),
                    agent: None,
                    topic: Topic::EnterPlan,
                };
                match ask_user(question).await {
                    Some(Answer::Allow) => permissions.enter_plan(),
                    answer => return Err(rejected(answer)),
                }
            }
            Ok(ENTERED.into())
        })
    }
}

/// Puts the plan the model wrote to its plan file to the person, and ends plan mode once they
/// approve it.
pub struct ExitPlanMode {
    plans: Arc<Plans>,
}

impl ExitPlanMode {
    pub fn new(plans: Arc<Plans>) -> Self {
        Self { plans }
    }
}

impl Tool for ExitPlanMode {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            defer_loading: false,
            name: EXIT.into(),
            description: include_str!("exit.md").into(),
            input_schema: json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "properties": {
                    "allowedPrompts": {
                        "description": "Deprecated: no longer used.",
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "tool": {
                                    "description": "The tool this prompt applies to",
                                    "type": "string",
                                    "enum": ["Bash"],
                                },
                                "prompt": {
                                    "description": "Semantic description of the action, e.g. \
                                                    \"run tests\", \"install dependencies\"",
                                    "type": "string",
                                },
                            },
                            "required": ["tool", "prompt"],
                            "additionalProperties": false,
                        },
                    },
                },
                "additionalProperties": {},
            }),
        }
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            self.call_content(input)
                .await
                .map(|content| content.text())
                .map_err(|failure| failure.into_content().text())
        })
    }

    fn call_content(&self, _input: Value) -> BoxFuture<'_, Result<ToolContent, Failure>> {
        Box::pin(async move {
            if from_subagent() {
                return Err(Failure::error(
                    "Only the main conversation can ask for plan approval in this session. Give \
                     your plan in your final message.",
                ));
            }
            let permissions = self.plans.permissions();
            if permissions.mode() != PermissionMode::Plan {
                return Err(Failure::error(format!(
                    "You are not in plan mode. To enter plan mode, call the {ENTER} tool first. \
                     If your plan was already approved, continue with implementation."
                )));
            }
            let file = self.plans.named(&session());
            let plan = match &file {
                Some(file) => read_plan(file).await,
                None => None,
            };
            let question = Question {
                tool: EXIT.into(),
                agent: None,
                topic: Topic::ExitPlan {
                    plan: plan.clone(),
                    file: file.as_ref().map(|file| file.display().to_string()),
                },
            };
            // The person picks the mode the work goes on in; without one, the mode plan mode
            // was entered from.
            let approved_in = match ask_user(question).await {
                Some(Answer::Allow) => None,
                Some(Answer::AllowIn { mode }) => Some(mode),
                answer => return Err(rejected(answer)),
            };
            // Shift+Tab may have left plan mode while the plan was shown: nothing is approved.
            if permissions.leave_plan(approved_in).is_none() {
                return Err(Failure::error(format!(
                    "You are not in plan mode. To enter plan mode, call the {ENTER} tool first. \
                     If your plan was already approved, continue with implementation."
                )));
            }
            Ok(approved(file.as_deref(), plan.as_deref()).into())
        })
    }
}

/// What the model reads once the person approved the plan, the plan with it.
fn approved(file: Option<&std::path::Path>, plan: Option<&str>) -> String {
    match (file, plan) {
        (Some(file), Some(plan)) => format!(
            "User has approved your plan. You can now start coding. Start with updating your \
             todo list if applicable\n\nYour plan has been saved to: {}\nYou can refer back to \
             it if needed during implementation.\n\n## Approved Plan:\n{plan}",
            file.display()
        ),
        _ => "User has approved exiting plan mode. You can now proceed.".into(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use tmrw_tools::{APPROVER, ApprovedMode, Approver, Caller};

    use super::*;
    use crate::session::Audience;
    use crate::session::permissions::Permissions;

    /// Answers every question the same way and keeps them.
    struct Person {
        answer: Answer,
        asked: Mutex<Vec<Question>>,
    }

    impl Approver for Person {
        fn ask(&self, question: Question) -> BoxFuture<'static, Answer> {
            self.asked.lock().unwrap().push(question);
            let answer = self.answer.clone();
            Box::pin(async move { answer })
        }
    }

    fn person(answer: Answer) -> Arc<Person> {
        Arc::new(Person {
            answer,
            asked: Mutex::default(),
        })
    }

    fn plans(mode: PermissionMode) -> (tempfile::TempDir, Arc<Plans>) {
        let dir = tempfile::tempdir().unwrap();
        let permissions = Permissions::bare(dir.path(), mode, Audience::Terminal);
        let plans = Arc::new(Plans::new(Some(dir.path().join("plans")), permissions));
        (dir, plans)
    }

    /// Calls `tool` as the call of session `s` at `depth`, with `person` to answer.
    async fn call(
        tool: &dyn Tool,
        person: &Arc<Person>,
        depth: u32,
    ) -> Result<ToolContent, Failure> {
        let caller = Caller {
            session: "s".into(),
            model: "m".into(),
            depth,
            call: "c".into(),
            ..Caller::default()
        };
        let call = CALLER.scope(caller, tool.call_content(json!({})));
        APPROVER
            .scope(person.clone() as Arc<dyn Approver>, call)
            .await
    }

    fn deny(instruction: Option<&str>) -> Answer {
        Answer::Deny {
            instruction: instruction.map(str::to_owned),
        }
    }

    #[tokio::test]
    async fn entering_plan_mode_asks_the_person_unless_the_session_plans_already() {
        let (_dir, plans) = plans(PermissionMode::AcceptEdits);
        let tool = EnterPlanMode::new(plans.clone());

        let no = person(deny(Some("just fix it")));
        let refused = call(&tool, &no, 0).await.unwrap_err();
        assert!(refused.is_denied());
        assert_eq!(
            refused.content().text(),
            format!("{REJECTED_SAYING}just fix it")
        );
        assert_eq!(plans.permissions().mode(), PermissionMode::AcceptEdits);
        let asked = no.asked.lock().unwrap().remove(0);
        assert_eq!(
            (asked.tool.as_str(), asked.topic),
            (ENTER, Topic::EnterPlan)
        );

        let silent = person(deny(None));
        let refused = call(&tool, &silent, 0).await.unwrap_err();
        assert_eq!(refused.content().text(), REJECTED);

        let yes = person(Answer::Allow);
        let entered = call(&tool, &yes, 0).await.unwrap().text();
        assert!(entered.starts_with("Entered plan mode. You should now focus"));
        assert!(entered.ends_with("This is a read-only exploration and planning phase."));
        assert_eq!(plans.permissions().mode(), PermissionMode::Plan);

        call(&tool, &yes, 0).await.unwrap();
        assert_eq!(
            yes.asked.lock().unwrap().len(),
            1,
            "in plan mode already: no question"
        );

        let sub = call(&tool, &yes, 1).await.unwrap_err();
        assert_eq!(
            sub.content().text(),
            "EnterPlanMode tool cannot be used in agent contexts"
        );
    }

    #[tokio::test]
    async fn an_approved_plan_goes_back_to_the_mode_plan_mode_was_entered_from() {
        let (_dir, plans) = plans(PermissionMode::AcceptEdits);
        let tool = ExitPlanMode::new(plans.clone());
        let yes = person(Answer::Allow);

        let outside = call(&tool, &yes, 0).await.unwrap_err();
        assert!(
            outside
                .content()
                .text()
                .starts_with("You are not in plan mode.")
        );

        plans.permissions().enter_plan();
        let file = plans.file("s", "fix the login").unwrap();
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "# Plan\n\n1. Fix it\n").unwrap();

        let keep = person(deny(Some("add tests")));
        let refused = call(&tool, &keep, 0).await.unwrap_err();
        assert_eq!(
            refused.content().text(),
            format!("{REJECTED_SAYING}add tests")
        );
        assert_eq!(
            plans.permissions().mode(),
            PermissionMode::Plan,
            "keeps planning"
        );
        let asked = keep.asked.lock().unwrap().remove(0);
        assert_eq!(asked.tool, EXIT);
        let shown = Topic::ExitPlan {
            plan: Some("# Plan\n\n1. Fix it\n".to_owned()),
            file: Some(file.display().to_string()),
        };
        assert_eq!(asked.topic, shown);

        let approved = call(&tool, &yes, 0).await.unwrap().text();
        assert_eq!(
            approved,
            format!(
                "User has approved your plan. You can now start coding. Start with updating \
                 your todo list if applicable\n\nYour plan has been saved to: {}\nYou can refer \
                 back to it if needed during implementation.\n\n## Approved Plan:\n# Plan\n\n1. \
                 Fix it\n",
                file.display()
            )
        );
        assert_eq!(plans.permissions().mode(), PermissionMode::AcceptEdits);

        let sub = call(&tool, &yes, 1).await.unwrap_err();
        assert!(
            sub.content()
                .text()
                .starts_with("Only the main conversation")
        );
    }

    #[tokio::test]
    async fn the_person_picks_the_mode_an_approved_plan_goes_on_in() {
        for (picked, mode) in [
            (ApprovedMode::AcceptEdits, PermissionMode::AcceptEdits),
            (ApprovedMode::Default, PermissionMode::Default),
        ] {
            let (_dir, plans) = plans(PermissionMode::DontAsk);
            plans.permissions().enter_plan();
            let tool = ExitPlanMode::new(plans.clone());

            call(&tool, &person(Answer::AllowIn { mode: picked }), 0)
                .await
                .unwrap();

            assert_eq!(plans.permissions().mode(), mode, "{picked:?}");
        }
    }

    /// Leaves plan mode with Shift+Tab while the plan is shown, then approves it.
    struct ShiftTab(Permissions);

    impl Approver for ShiftTab {
        fn ask(&self, _question: Question) -> BoxFuture<'static, Answer> {
            self.0.cycle_mode();
            Box::pin(async {
                Answer::AllowIn {
                    mode: ApprovedMode::AcceptEdits,
                }
            })
        }
    }

    #[tokio::test]
    async fn a_plan_approved_after_plan_mode_ended_is_not_approved() {
        let (_dir, plans) = plans(PermissionMode::Plan);
        let tool = ExitPlanMode::new(plans.clone());
        let caller = Caller {
            session: "s".into(),
            ..Caller::default()
        };
        let approver = Arc::new(ShiftTab(plans.permissions().clone())) as Arc<dyn Approver>;

        let call = CALLER.scope(caller, tool.call_content(json!({})));
        let refused = APPROVER.scope(approver, call).await.unwrap_err();

        assert!(
            refused
                .content()
                .text()
                .starts_with("You are not in plan mode."),
            "{}",
            refused.content().text()
        );
        assert_eq!(
            plans.permissions().mode(),
            PermissionMode::Default,
            "Shift+Tab's mode"
        );
    }

    #[tokio::test]
    async fn a_plan_never_written_is_approved_as_leaving_plan_mode() {
        let (_dir, plans) = plans(PermissionMode::Plan);
        let tool = ExitPlanMode::new(plans.clone());

        let approved = call(&tool, &person(Answer::Allow), 0).await.unwrap().text();

        assert_eq!(
            approved,
            "User has approved exiting plan mode. You can now proceed."
        );
        assert_eq!(plans.permissions().mode(), PermissionMode::Default);
    }
}
