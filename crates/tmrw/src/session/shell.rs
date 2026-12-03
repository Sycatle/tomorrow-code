//! The commands the user types after `!` in the terminal client. They run through the same Bash
//! tool as the model's calls, behind the same permission guard and in the same sandbox: a `deny`
//! rule or a command the sandbox refuses holds for the user too. What the policy would put to a
//! person is allowed, since the person is the one who typed the command.
//!
//! [`SkillShell`] runs the `!` commands of a skill's body, with the skill's `allowed-tools`
//! granted.

use std::path::PathBuf;
use std::sync::Arc;

use futures::future::BoxFuture;
use serde_json::json;
use tmrw_hooks::{Fire, HookEvent, Hooks, ToolVerdict};
use tmrw_tools::{
    APPROVER, Answer, Approver, Bash, InjectionFailure, Injector, Origin, Question, Tool,
};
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
/// typed the command. `PreSkillShellCommand` hooks see each command first and may keep it from
/// running.
pub struct SkillShell {
    bash: Bash,
    permissions: Permissions,
    hooks: Hooks,
    /// The project root: a skill under it is the project's, any other the user's.
    root: PathBuf,
}

impl SkillShell {
    pub fn new(bash: Bash, permissions: Permissions) -> Self {
        Self {
            bash,
            permissions,
            hooks: Hooks::default(),
            root: PathBuf::new(),
        }
    }

    /// The same shell, with the `PreSkillShellCommand` hooks of `hooks`.
    pub fn with_hooks(self, hooks: Hooks, root: PathBuf) -> Self {
        Self {
            hooks,
            root,
            ..self
        }
    }

    /// What `PreSkillShellCommand` hooks say of `command`: `Err` with why it does not run.
    /// "allow adds nothing"; `deny`, `ask`, `defer` and a changed input keep it from running.
    async fn check_hooks(&self, command: &str, origin: &Origin<'_>) -> Result<(), String> {
        if !self.hooks.listens(HookEvent::PreSkillShellCommand) {
            return Ok(());
        }
        let skill = origin.skill;
        let source = if skill.is_bundled() {
            "bundled"
        } else if skill.is_plugin() {
            "plugin"
        } else if skill.file().starts_with(&self.root) {
            "projectSettings"
        } else {
            "userSettings"
        };
        let fire = Fire::new(HookEvent::PreSkillShellCommand, origin.session)
            .scope(origin.session)
            .tool_call("Bash", &json!({ "command": command }))
            .field("tool_use_id", format!("skill_shell_{}", super::uuid()))
            .field("command_name", skill.name())
            .field("command_source", source)
            .field("invoked_by", origin.invoker.name());
        let outcome = self.hooks.fire(fire).await;
        if outcome.blocked() {
            let reasons = outcome.block_reasons().join("\n");
            return Err(match reasons.is_empty() {
                true => "blocked by hook".to_owned(),
                false => format!("blocked by hook: {reasons}"),
            });
        }
        if outcome.updated_input().is_some() {
            return Err("the hook changed the command, which isn't supported here".into());
        }
        match outcome.tool_verdict() {
            ToolVerdict::Ask(_) => {
                Err("the hook asked for approval, which a skill can't wait for".into())
            }
            ToolVerdict::Defer => Err("blocked by hook: the hook deferred the command".into()),
            _ => Ok(()),
        }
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

    fn run_from<'a>(
        &'a self,
        command: &'a str,
        granted: &'a [String],
        origin: &'a Origin<'a>,
    ) -> BoxFuture<'a, Result<String, InjectionFailure>> {
        Box::pin(async move {
            self.check_hooks(command, origin)
                .await
                .map_err(InjectionFailure::Denied)?;
            self.run(command, granted).await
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
