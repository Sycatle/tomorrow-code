//! The skills and commands the terminal client invokes with `/name`, loaded as `-p` loads them,
//! and the prompts of the MCP servers, `/mcp__<server>__<prompt>`.

use std::path::PathBuf;
use std::sync::Arc;

use futures::future::BoxFuture;
use tmrw_hooks::{HookEvent, Hooks};
use tmrw_mcp::Roster;
use tmrw_tools::{Expansion, SkillTurns, Skills};
use tmrw_tui::{Expanded, SlashCommands};

use super::hooks::PromptExpansion;
use super::shell::SkillShell;

#[derive(Clone)]
pub struct SessionCommands {
    skills: Skills,
    shell: Arc<SkillShell>,
    hooks: Hooks,
    /// The project root: a skill under it is the project's, any other the user's.
    root: PathBuf,
    /// The servers whose prompts are commands too.
    mcp: Roster,
    /// Where a skill the person invokes grants its tools, its effort and its model for the turn
    /// its prompt opens.
    turns: SkillTurns,
}

impl SessionCommands {
    pub fn new(
        skills: Skills,
        shell: Arc<SkillShell>,
        hooks: Hooks,
        root: PathBuf,
        mcp: Roster,
        turns: SkillTurns,
    ) -> Self {
        Self {
            skills,
            shell,
            hooks,
            root,
            mcp,
            turns,
        }
    }

    /// `prompt` as the model gets it: `/name args` loads the skill or command `name`, unless a
    /// `UserPromptExpansion` hook refuses it; the context of those hooks follows it.
    pub async fn expand(&self, prompt: &str, session: &str) -> Expansion {
        if self.skills.invoked(prompt).is_none()
            && let Some(run) = self.mcp.run_prompt(prompt).await
        {
            return match run {
                Ok(text) => Expansion::Prompt(text),
                Err(why) => Expansion::Local(why),
            };
        }
        let mut context = Vec::new();
        if self.hooks.listens(HookEvent::UserPromptExpansion)
            && let Some((def, args)) = self.skills.invoked(prompt)
        {
            let source = match def.file().starts_with(&self.root) {
                true => "projectSettings",
                false => "userSettings",
            };
            let expansion = PromptExpansion {
                session,
                name: def.name(),
                args,
                source,
            };
            match expansion.fire(&self.hooks).await {
                Ok(given) => context = given,
                Err(message) => return Expansion::Local(message),
            }
        }
        let expansion = self
            .skills
            .expand(prompt, session, self.shell.as_ref())
            .await;
        if let (Expansion::Prompt(_), Some((def, _))) = (&expansion, self.skills.invoked(prompt)) {
            self.turns.typed(session, def.for_the_turn());
        }
        match expansion {
            Expansion::Prompt(text) if !context.is_empty() => Expansion::Prompt(
                std::iter::once(text)
                    .chain(context)
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            expansion => expansion,
        }
    }
}

impl std::fmt::Debug for SessionCommands {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SessionCommands")
    }
}

impl SlashCommands for SessionCommands {
    fn knows(&self, name: &str) -> bool {
        self.skills
            .find(name)
            .is_some_and(|def| def.is_user_invocable())
            || self.mcp.knows_prompt(name)
    }

    fn expand(&self, text: &str, session: &str) -> BoxFuture<'static, Expanded> {
        let (this, text, session) = (self.clone(), text.to_owned(), session.to_owned());
        Box::pin(async move {
            match this.expand(&text, &session).await {
                Expansion::Prompt(text) => Expanded::Prompt(text),
                Expansion::Local(text) => Expanded::Local(text),
            }
        })
    }
}
