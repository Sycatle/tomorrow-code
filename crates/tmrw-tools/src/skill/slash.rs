//! A prompt that starts with `/name`: the user invokes a skill or a command, as in Claude Code.

use serde::{Deserialize, Serialize};

use super::{Injector, SkillDef, Skills, Steering};

/// How many commands the reminder of an unknown command names.
const NAMED_COMMANDS: usize = 20;

/// What becomes of a prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Expansion {
    /// What the model gets: the prompt, or the skill it invokes.
    Prompt(String),
    /// The answer, given without the model: the skill is the model's alone, or a command of
    /// its body failed.
    Local(String),
    /// A skill of `context: fork`: its agent runs it, and the model is not asked.
    Fork(ForkedSkill),
}

/// A skill of `context: fork` the person typed, loaded: the agent it runs in and what it is
/// given, as Claude Code 2.1.330 runs it. Nothing of it is granted to the conversation.
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForkedSkill {
    /// What the person typed, `/name args`: the conversation keeps it, and it describes the
    /// agent.
    pub typed: String,
    /// The agent the instructions run in, `general-purpose` unless the skill names one.
    pub agent: String,
    /// The instructions, arguments in place and `!` commands run.
    pub prompt: String,
    /// The effort and the model of the skill, before those of the agent's definition.
    #[serde(default)]
    pub steering: Steering,
}

impl Expansion {
    /// The prompt of the command `/name args` whose content is `content`, under the frame Claude
    /// Code gives it.
    pub fn framed(name: &str, args: &str, content: &str) -> Self {
        let mut frame = format!(
            "<command-message>{name}</command-message>\n<command-name>/{name}</command-name>\n"
        );
        if !args.is_empty() {
            frame.push_str(&format!("<command-args>{args}</command-args>\n"));
        }
        Self::Prompt(format!("{frame}{content}"))
    }
}

impl Skills {
    /// `text` as the model gets it. `/name args` loads the skill or command `name` with `args`,
    /// under the frame Claude Code gives it, or for its agent when it says `context: fork`; an unknown `/name` reaches the model as it is,
    /// after a reminder that no such command ran. `session` is the id `${CLAUDE_SESSION_ID}`
    /// stands for, `shell` runs the `!` commands of the body.
    pub async fn expand(&self, text: &str, session: &str, shell: &dyn Injector) -> Expansion {
        let Some((name, args)) = parse(text) else {
            return Expansion::Prompt(text.to_owned());
        };
        let def = self.find(name).filter(|def| def.is_user_invocable());
        if def
            .as_ref()
            .is_some_and(|def| !self.visibility(def).for_user())
        {
            return Expansion::Local(format!(
                "Skill \"{name}\" is disabled via skillOverrides. Remove the override from your \
                 settings to run it."
            ));
        }
        let Some(def) = def else {
            return match self.find(name) {
                Some(_) => Expansion::Local(format!(
                    "This skill can only be invoked by Claude, not directly by users. Ask Claude \
                     to use the \"{name}\" skill for you."
                )),
                None => Expansion::Prompt(format!("{}\n{text}", self.unknown(name))),
            };
        };
        let content = match def.load(args, session, shell, super::Invoker::User).await {
            Ok(content) => content,
            Err(message) => return Expansion::Local(message),
        };
        match def.fork_agent() {
            Some(agent) => Expansion::Fork(ForkedSkill {
                typed: format!("/{name} {args}").trim_end().to_owned(),
                agent: agent.to_owned(),
                prompt: content,
                steering: def.steering(),
            }),
            None => Expansion::framed(name, args, &content),
        }
    }

    /// The skill or command that `text` invokes, when the user may invoke it, and its
    /// arguments.
    pub fn invoked<'a>(&self, text: &'a str) -> Option<(SkillDef, &'a str)> {
        let (name, args) = parse(text)?;
        let def = self
            .find(name)
            .filter(|def| def.is_user_invocable() && self.visibility(def).for_user())?;
        Some((def, args))
    }

    /// Claude Code's reminder for a `/name` that names no command.
    fn unknown(&self, name: &str) -> String {
        let commands = self.command_names();
        let mut named = commands
            .iter()
            .take(NAMED_COMMANDS)
            .map(|command| format!("/{command}"))
            .collect::<Vec<_>>();
        if commands.len() > NAMED_COMMANDS {
            named.push(format!("and {} more", commands.len() - NAMED_COMMANDS));
        }
        let available = match named.is_empty() {
            true => "none".to_owned(),
            false => named.join(", "),
        };
        format!(
            "<system-reminder>\nThe user's message starts with the slash command /{name}, but no \
             command with that name is available in this session, so it did not run. Slash \
             commands available in this session: {available}. Treat the message as a plain \
             request and do the task with the tools you have. If the task needs that command, \
             tell the user it is not installed in this session. The user can add it as an \
             organization plugin or a project skill. Do not give installation steps you are not \
             sure of. Do not say the command ran.\n</system-reminder>"
        )
    }
}

/// The name and the arguments of `/name args`; `None` when the text is no command (`/tmp/x` is
/// a path).
fn parse(text: &str) -> Option<(&str, &str)> {
    let rest = text.trim_start().strip_prefix('/')?;
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    let (name, args) = rest.split_at(end);
    let valid = !name.is_empty()
        && name
            .chars()
            .all(|ch| ch.is_alphanumeric() || matches!(ch, '-' | '_' | ':' | '.'));
    valid.then(|| (name, args.trim()))
}
