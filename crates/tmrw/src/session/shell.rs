//! The commands the user types after `!` in the terminal client. They run through the same Bash
//! tool as the model's calls, behind the same permission guard and in the same sandbox: a `deny`
//! rule or a command the sandbox refuses holds for the user too. What the policy would put to a
//! person is allowed, since the person is the one who typed the command.
//!
//! [`SkillShell`] runs the `!` commands of a skill's body, with the skill's `allowed-tools`
//! granted.

use std::sync::Arc;

use futures::future::BoxFuture;
use serde_json::json;
use tmrw_tools::{APPROVER, Answer, Approver, Bash, InjectionFailure, Injector, Question, Tool};
use tmrw_tui::{Shell, ShellOutput};

use super::permissions::Permissions;

/// Answers yes to what the guard asks: the user typed the command.
struct Typed;

impl Approver for Typed {
    fn ask(&self, _question: Question) -> BoxFuture<'static, Answer> {
        Box::pin(async { Answer::Allow })
    }
}

/// Runs a command with a Bash tool, as the user's own.
#[derive(Clone)]
pub struct UserShell {
    bash: Arc<dyn Tool>,
}

impl std::fmt::Debug for UserShell {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("UserShell")
    }
}

impl UserShell {
    /// `bash` is the guarded Bash tool of the session.
    pub fn new(bash: impl Tool + 'static) -> Self {
        Self {
            bash: Arc::new(bash),
        }
    }
}

impl Shell for UserShell {
    fn run(&self, command: &str) -> BoxFuture<'static, ShellOutput> {
        let bash = self.bash.clone();
        let input = json!({ "command": command });
        Box::pin(async move {
            let approver: Arc<dyn Approver> = Arc::new(Typed);
            let result = APPROVER
                .scope(approver, async { bash.call_content(input).await })
                .await;
            match result {
                Ok(content) => ShellOutput {
                    ok: true,
                    text: content.text(),
                },
                Err(failure) => ShellOutput {
                    ok: false,
                    text: failure.content().text(),
                },
            }
        })
    }
}

/// Runs the `!` commands of a skill's body, in the sandbox of Bash. The permissions decide, with
/// the skill's `allowed-tools` granted; what they would put to a person is refused, as nobody
/// typed the command.
pub struct SkillShell {
    bash: Bash,
    permissions: Permissions,
}

impl SkillShell {
    pub fn new(bash: Bash, permissions: Permissions) -> Self {
        Self { bash, permissions }
    }
}

impl Injector for SkillShell {
    fn run<'a>(
        &'a self,
        command: &'a str,
        granted: &'a [String],
    ) -> BoxFuture<'a, Result<String, InjectionFailure>> {
        Box::pin(async move {
            let input = json!({ "command": command });
            self.permissions
                .check_granting("Bash", &input, granted)
                .map_err(InjectionFailure::Denied)?;
            match self.bash.call_content(input).await {
                Ok(content) => Ok(content.text()),
                Err(failure) => Err(InjectionFailure::Failed(failure.content().text())),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Value;
    use tmrw_provider::ToolSpec;
    use tmrw_tools::ask_user;

    use super::*;

    /// A tool that asks for approval, as the guard does, then reports what it was answered and
    /// the command it was given.
    struct Asking;

    impl Tool for Asking {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: "Bash".into(),
                description: String::new(),
                input_schema: json!({}),
                defer_loading: false,
            }
        }

        fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
            Box::pin(async move {
                let question = Question {
                    tool: "Bash".into(),
                    agent: None,
                    topic: tmrw_tools::Topic::Call {
                        summary: String::new(),
                        reason: "needs approval".into(),
                        rule: None,
                        caution: None,
                    },
                };
                let command = input["command"].as_str().unwrap_or_default().to_owned();
                match ask_user(question).await {
                    Some(Answer::Allow) if command.starts_with("fail") => {
                        Err(format!("failed: {command}"))
                    }
                    Some(Answer::Allow) => Ok(format!("ran: {command}")),
                    _ => Err("nobody to ask".to_owned()),
                }
            })
        }
    }

    #[tokio::test]
    async fn what_the_guard_asks_is_allowed_and_the_command_goes_to_the_tool_as_typed() {
        let shell = UserShell::new(Asking);

        let output = shell.run("ls -la").await;

        assert_eq!(
            output,
            ShellOutput {
                ok: true,
                text: "ran: ls -la".into()
            }
        );
    }

    #[tokio::test]
    async fn a_failure_of_the_tool_is_a_failed_output() {
        let shell = UserShell::new(Asking);

        let output = shell.run("fail now").await;

        assert_eq!(
            output,
            ShellOutput {
                ok: false,
                text: "failed: fail now".into()
            }
        );
    }
}
