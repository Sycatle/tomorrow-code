//! The `Skill` tool of Claude Code 2.1.330: the model loads a skill or a command by name.

use std::sync::{Arc, Weak};

use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};
use tmrw_provider::{ResultBlock, ToolContent, ToolSpec};

use super::{Injector, SkillTurns, Skills, Steering};
use crate::task::{CALLER, Forker};
use crate::{Failure, Tool, parse_input};

/// Claude Code 2.1.330's description, word for word; the listing follows it here, where Claude
/// Code sends it in a reminder.
const DESCRIPTION: &str = "Invoke a skill.\n\nA skill is a packaged set of instructions the user \
or project has set up for a particular kind of task (deploy steps, a review checklist, a \
repo-specific workflow). Available skills appear in a system-reminder listing with one-line \
descriptions. When the task at hand is one a listed skill covers, call this tool first \u{2014} \
the skill's instructions load into the turn for you to follow in place of your default \
approach; some skills instead run in a subagent and return the finished result. A skill that \
runs in the background returns only the agent's name \u{2014} its result arrives later as a task \
notification, so don't wait on it or invoke it again in the meantime. Users may also ask for \
one by name (`/<name>`, or \"slash command\"); that's a request to invoke it.\n\n- `skill`: \
exact name from the listing, no leading slash. Plugin skills use `plugin:skill`. \
Directory-scoped skills are listed with a path prefix (`apps/web:deploy`); when both scoped and \
unscoped variants of a name exist, pick the one whose directory contains the files you're \
working on (most specific wins; unscoped otherwise).\n- `args`: optional arguments to pass \
through.\n\nOnly names from the listing (or that the user typed explicitly) are valid. Built-in \
CLI commands (`/help`, `/clear`, \u{2026}) aren't skills. If a `<command-name>` block is already \
present this turn, the skill is loaded \u{2014} follow it directly rather than calling again.\n";

pub struct Skill {
    skills: Skills,
    shell: Arc<dyn Injector>,
    /// Runs the `context: fork` skills; held weakly, as the subagents it starts get this tool
    /// too. Without it they load into the conversation.
    forker: Option<Weak<dyn Forker>>,
    /// Where a skill loaded grants its tools, its effort and its model for the rest of the turn.
    turns: SkillTurns,
}

/// The first block of what `Skill` returns, before the skill's name; its instructions follow.
const LAUNCHING: &str = "Launching skill: ";

/// A skill `Skill` loaded into the conversation, as its result says it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedSkill {
    pub name: String,
    /// The instructions the model was given, `!` commands run and arguments in place.
    pub instructions: String,
}

impl LoadedSkill {
    /// The skill a result of `Skill` loaded: `None` for a failed call, and for a skill that ran
    /// in a subagent, which answered in text.
    pub fn of(result: &ToolContent) -> Option<Self> {
        let ToolContent::Blocks(blocks) = result else {
            return None;
        };
        let mut texts = blocks.iter().filter_map(|block| match block {
            ResultBlock::Text { text } => Some(text.as_str()),
            _ => None,
        });
        let name = texts.next()?.strip_prefix(LAUNCHING)?.to_owned();
        let instructions = texts.collect::<Vec<_>>().join("\n");
        (!instructions.trim().is_empty()).then_some(Self { name, instructions })
    }

    /// What `Skill` returns for it.
    fn content(&self) -> ToolContent {
        ToolContent::Blocks(vec![
            ResultBlock::Text {
                text: format!("{LAUNCHING}{}", self.name),
            },
            ResultBlock::Text {
                text: self.instructions.clone(),
            },
        ])
    }
}

impl Skill {
    /// `shell` runs the `!` commands of the bodies; `turns` hears of each skill loaded.
    pub fn new(skills: Skills, shell: Arc<dyn Injector>, turns: SkillTurns) -> Self {
        Self {
            skills,
            shell,
            turns,
            forker: None,
        }
    }

    /// The skills that say `context: fork` run in a subagent of `forker`.
    pub fn with_forker(self, forker: Weak<dyn Forker>) -> Self {
        Self {
            forker: Some(forker),
            ..self
        }
    }

    /// The instructions of `name` with `args`, and for a `context: fork` skill the agent they
    /// run in with the effort and the model it asks for, or why they cannot be had.
    async fn load(
        &self,
        name: &str,
        args: &str,
    ) -> Result<(String, Option<(String, Steering)>), String> {
        if let Some(refusal) = self.skills.bundled_refusal(name) {
            return Err(refusal);
        }
        let def = self.skills.find(name).ok_or_else(|| {
            let known = self
                .skills
                .at_start()
                .filter(|def| def.is_model_invocable() && self.skills.visibility(def).for_model())
                .map(|def| def.name())
                .collect::<Vec<_>>();
            format!(
                "Unknown skill: {name}. Available skills: {}.",
                known.join(", ")
            )
        })?;
        if !self.skills.visibility(&def).for_model() {
            return Err(format!(
                "Skill {name} is disabled for model invocation in skillOverrides settings"
            ));
        }
        if !def.is_model_invocable() {
            return Err(format!(
                "Skill {name} cannot be used with Skill tool due to disable-model-invocation. Ask \
                 the user to run /{name} themselves \u{2014} it cannot be invoked via the Skill \
                 tool. Do not replicate this skill's workflow by other means \u{2014} it is \
                 reserved for explicit user invocation."
            ));
        }
        let session = CALLER
            .try_with(|caller| caller.session.to_string())
            .unwrap_or_default();
        let instructions = def
            .load(args, &session, self.shell.as_ref(), super::Invoker::Claude)
            .await?;
        // A forked skill steers its agent, not the turn of the conversation.
        let fork = def
            .fork_agent()
            .map(|agent| (agent.to_owned(), def.steering()));
        if fork.is_none() {
            self.turns.invoked(&session, def.for_the_turn());
        }
        Ok((instructions, fork))
    }
}

#[derive(Deserialize)]
struct Input {
    skill: String,
    args: Option<String>,
}

impl Tool for Skill {
    fn spec(&self) -> ToolSpec {
        let listing = self.skills.listing();
        // Without a skill at the start there is nothing to list; those that join later come in
        // reminders, so the description stays the same all session.
        let description = match listing.is_empty() {
            true => DESCRIPTION.to_owned(),
            false => format!(
                "{DESCRIPTION}\nThe following skills are available for use with the Skill \
                 tool:\n\n{listing}"
            ),
        };
        ToolSpec {
            defer_loading: false,
            name: "Skill".into(),
            description,
            input_schema: json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "properties": {
                    "skill": {
                        "description": "The name of a skill from the available-skills list. Do not guess names.",
                        "type": "string"
                    },
                    "args": {
                        "description": "Optional arguments for the skill",
                        "type": "string"
                    }
                },
                "required": ["skill"],
                "additionalProperties": false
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

    /// `Launching skill: name`, then the instructions in a block of their own, as Claude Code
    /// sends them after the result.
    fn call_content(&self, input: Value) -> BoxFuture<'_, Result<ToolContent, Failure>> {
        Box::pin(async move {
            let input = parse_input::<Input>("Skill", input)?;
            let name = input.skill.trim().trim_start_matches('/');
            let args = input.args.as_deref().unwrap_or_default();
            let (instructions, fork) = self.load(name, args).await?;
            let forker = self.forker.as_ref().and_then(Weak::upgrade);
            if let (Some((agent, steering)), Some(forker)) = (fork, forker) {
                let report = forker.fork(&agent, name, instructions, steering).await?;
                return Ok(ToolContent::Text(format!(
                    "Skill \"{name}\" completed (forked execution).\nResult:\n{report}"
                )));
            }
            Ok(LoadedSkill {
                name: name.to_owned(),
                instructions,
            }
            .content())
        })
    }
}
