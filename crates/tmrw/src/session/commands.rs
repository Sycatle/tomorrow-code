//! The skills and commands the terminal client invokes with `/name`, loaded as `-p` loads them.

use std::sync::Arc;

use futures::future::BoxFuture;
use tmrw_tools::{Expansion, Skills};
use tmrw_tui::{Expanded, SlashCommands};

use super::shell::SkillShell;

#[derive(Clone)]
pub struct SessionCommands {
    skills: Skills,
    shell: Arc<SkillShell>,
}

impl SessionCommands {
    pub fn new(skills: Skills, shell: Arc<SkillShell>) -> Self {
        Self { skills, shell }
    }

    /// `prompt` as the model gets it: `/name args` loads the skill or command `name`.
    pub async fn expand(&self, prompt: &str, session: &str) -> Expansion {
        self.skills
            .expand(prompt, session, self.shell.as_ref())
            .await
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
