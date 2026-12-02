//! The skills and commands the terminal client invokes with `/name`, loaded as `-p` loads them,
//! and the prompts of the MCP servers, `/mcp__<server>__<prompt>`.

use std::path::PathBuf;
use std::sync::Arc;

use futures::future::BoxFuture;
use tmrw_hooks::{HookEvent, Hooks};
use tmrw_mcp::Roster;
use tmrw_tools::{Expansion, ExtensionRoots, SkillTurns, Skills, Visibility};
use tmrw_tui::{Expanded, SlashCommands};

use super::hooks::PromptExpansion;
use super::permissions::Permissions;
use super::shell::SkillShell;

/// The commands of tmrw itself that list and read again the skills, as in Claude Code: they win
/// over a skill of their name.
const LIST: &str = "skills";
const RELOAD: &str = "reload-skills";

/// Where `/reload-skills` reads the skills again: the folders of the start, and the permissions
/// that gate those that grant tools or add hooks.
#[derive(Clone)]
pub struct SkillSource {
    roots: ExtensionRoots,
    permissions: Permissions,
}

impl SkillSource {
    pub fn new(roots: ExtensionRoots, permissions: Permissions) -> Self {
        Self { roots, permissions }
    }

    /// Reads the skills again into `skills`, and says what changed.
    fn reload(&self, skills: &Skills) -> String {
        let fresh = Skills::load(&self.roots);
        self.permissions.gate_skills(fresh.gated());
        match skills.reload(fresh) {
            Some(reloaded) => reloaded.message(),
            // `--disable-slash-commands`: there is nothing to read.
            None => "Reloaded skills: 0 skills available (none added or removed).".to_owned(),
        }
    }
}

/// What `/skills` shows: each skill and command, the most costly in the listing of the `Skill`
/// tool first, with where it comes from and how the settings show it.
fn listing(skills: &Skills, root: &std::path::Path) -> String {
    let mut rows = skills
        .now()
        .into_iter()
        .map(|(def, visibility)| {
            // About four characters a token, as Claude Code counts the listing.
            let tokens = skills
                .listing_line_of(&def)
                .map_or(0, |line| line.chars().count().div_ceil(4));
            let source = match (def.is_plugin(), def.file().starts_with(root)) {
                (true, _) => "plugin",
                (false, true) => "project",
                (false, false) => "user",
            };
            (def, visibility, tokens, source)
        })
        .collect::<Vec<_>>();
    if rows.is_empty() {
        return "No skills found.".to_owned();
    }
    rows.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.name().cmp(b.0.name())));
    let total = rows.iter().map(|row| row.2).sum::<usize>();
    let mut out = vec![format!(
        "{} skills · ~{total} tokens in the Skill tool's listing",
        rows.len()
    )];
    out.extend(rows.into_iter().map(|(def, visibility, tokens, source)| {
        let shown = match visibility {
            Visibility::On => String::new(),
            visibility => format!(" · {}", visibility.name()),
        };
        format!("  {} · ~{tokens} tokens · {source}{shown}", def.name())
    }));
    out.join("\n")
}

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
    /// Where `/reload-skills` reads them again.
    source: SkillSource,
}

impl SessionCommands {
    pub fn new(
        skills: Skills,
        shell: Arc<SkillShell>,
        hooks: Hooks,
        root: PathBuf,
        mcp: Roster,
        turns: SkillTurns,
        source: SkillSource,
    ) -> Self {
        Self {
            skills,
            shell,
            hooks,
            root,
            mcp,
            turns,
            source,
        }
    }

    /// The command of tmrw that `prompt` names, if any.
    fn own(prompt: &str) -> Option<&str> {
        let name = prompt
            .trim_start()
            .strip_prefix('/')?
            .split_whitespace()
            .next()?;
        [LIST, RELOAD].into_iter().find(|own| *own == name)
    }

    /// `prompt` as the model gets it: `/name args` loads the skill or command `name`, unless a
    /// `UserPromptExpansion` hook refuses it; the context of those hooks follows it.
    pub async fn expand(&self, prompt: &str, session: &str) -> Expansion {
        match Self::own(prompt) {
            Some(LIST) => return Expansion::Local(listing(&self.skills, &self.root)),
            Some(_) => return Expansion::Local(self.source.reload(&self.skills)),
            None => {}
        }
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
        [LIST, RELOAD].contains(&name)
            || self
                .skills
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
