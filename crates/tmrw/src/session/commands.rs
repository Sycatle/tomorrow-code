//! The skills and commands the terminal client invokes with `/name`, loaded as `-p` loads them,
//! and the prompts of the MCP servers, `/mcp__<server>__<prompt>`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use futures::future::BoxFuture;
use tmrw_hooks::{HookEvent, Hooks};
use tmrw_mcp::Roster;
use tmrw_tools::{Expansion, ExtensionRoots, SkillTurns, Skills, Visibility};
use tmrw_tui::{
    AgentDraft, AgentRow, AutoDreamRow, AutoMemoryToggle, Expanded, MemoryDialog, MemoryRow,
    MenuCommand, Origin, Shown, SkillRow, SlashCommands,
};

use super::add_dir::DirectoryAdder;
use super::agent_files::AgentFiles;
use super::cd::SessionDir;
use super::hooks::PromptExpansion;
use super::output_style::StyleChoice;
use super::permission_rules::PermissionRules;
use super::permissions::Permissions;
use super::shell::SkillShell;
use super::skill_doctor::{Loaded, SkillDoctor};

/// The commands of tmrw itself that answer `/name`, as in Claude Code: they win over a skill of
/// their name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Own {
    /// `/skills` lists the skills.
    List,
    /// `/reload-skills` reads them again.
    Reload,
    /// `/reload-plugins [--force]` reads the enabled plugins again.
    ReloadPlugins,
    /// `/init` asks the model for a `CLAUDE.md`, in the words of Claude Code 2.1.330.
    Init,
    /// `/skill-doctor` reports the use and cost of the skills.
    Doctor,
    /// `/debug [issue]` turns the debug log on and asks the model to read it.
    Debug,
    /// `/statusline [what]` asks the model to set up the `statusLine` of the settings.
    Statusline,
}

impl Own {
    const ALL: [Self; 7] = [
        Self::List,
        Self::Reload,
        Self::ReloadPlugins,
        Self::Init,
        Self::Doctor,
        Self::Debug,
        Self::Statusline,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::List => "skills",
            Self::Reload => "reload-skills",
            Self::ReloadPlugins => "reload-plugins",
            Self::Init => "init",
            Self::Doctor => "skill-doctor",
            Self::Debug => "debug",
            Self::Statusline => "statusline",
        }
    }

    /// What the `/` menu says of it, in Claude Code's words.
    fn summary(self) -> &'static str {
        match self {
            Self::List => "List available skills",
            Self::Reload => "Reload skills from disk",
            Self::ReloadPlugins => "Reload plugins from disk",
            Self::Init => "Initialize a new CLAUDE.md file with codebase documentation",
            Self::Doctor => "Report on skill usage and token cost",
            Self::Debug => "Enable debug logging for this session and help diagnose issues",
            Self::Statusline => "Set up Claude Code's status line UI",
        }
    }

    fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|own| own.name() == name)
    }

    /// The command `prompt` names, and its arguments.
    fn invoked(prompt: &str) -> Option<(Self, &str)> {
        let (name, args) = command(prompt)?;
        Some((Self::named(name)?, args))
    }
}

/// The name `/name args` invokes, and its arguments.
fn command(prompt: &str) -> Option<(&str, &str)> {
    let rest = prompt.trim_start().strip_prefix('/')?;
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    let (name, args) = rest.split_at(end);
    Some((name, args.trim()))
}

/// The name of `/memory`, which the terminal alone has, as in Claude Code.
const MEMORY: &str = "memory";

/// The name of `/hooks`, which the terminal alone has.
const HOOKS: &str = "hooks";

/// The name of `/output-style`, in the terminal and in `-p` as in Claude Code.
const OUTPUT_STYLE: &str = "output-style";

/// The name of `/add-dir`, in the terminal and in `-p`.
const ADD_DIR: &str = "add-dir";

/// The name of `/cd`, and of `/pwd`.
const CD: &str = "cd";
const WORKTREE: &str = "worktree";
const PWD: &str = "pwd";

/// The name of `/permissions`.
const PERMISSIONS: &str = "permissions";
/// `/plugin`: the commands of `tmrw plugin`, answered in the conversation.
const PLUGIN: &str = "plugin";

/// The name of `/fewer-permission-prompts`.
const FEWER_PROMPTS: &str = "fewer-permission-prompts";

/// The name of `/sandbox`.
const SANDBOX: &str = "sandbox";

/// The name of `/doctor`, and of its alias `/checkup`.
const DOCTOR: &str = "doctor";
const CHECKUP: &str = "checkup";

/// The name of `/chrome`, which a prompt of the web or of `-p` reaches.
const CHROME: &str = "chrome";

/// The name of `/import`.
const IMPORT: &str = "import";

/// The prompt of `/debug`, `{log}` the debug log and `{issue}` what the person describes.
const DEBUG_PROMPT: &str = include_str!("debug.md");

/// `/debug [issue]`: the debug log goes on, with the filter it has if it is on already, and the
/// model reads it with `Read`, `Grep` and `Glob`, as Claude Code's command does.
fn debug(args: &str) -> Expansion {
    let Some(log) = crate::debug_log::DebugLog::get() else {
        return Expansion::Local("The debug log is not available in this run.".to_owned());
    };
    let path = match log.path() {
        Some(path) => path,
        None => match log.enable(crate::debug_log::DebugFilter::default(), None) {
            Ok(path) => path,
            Err(error) => {
                return Expansion::Local(format!("Cannot turn the debug log on: {error}"));
            }
        },
    };
    let issue = match args.trim() {
        "" => "The user did not describe an issue: look for errors, warnings and anything unusual.",
        issue => issue,
    };
    let prompt = DEBUG_PROMPT
        .replace("{log}", &path.display().to_string())
        .replace("{issue}", issue);
    Expansion::framed(Own::Debug.name(), args, &prompt)
}

/// The prompt of `/init`.
const INIT_PROMPT: &str = include_str!("init.md");

/// The prompt of `/init` with `CLAUDE_CODE_NEW_INIT`: questions, `CLAUDE.local.md`, skills and
/// hooks, as Claude Code 2.1.330 asks it when `/import` is not offered to the model.
const NEW_INIT_PROMPT: &str = include_str!("init-new.md");

/// What the `/` menu says of `/init` with `CLAUDE_CODE_NEW_INIT`.
const NEW_INIT_SUMMARY: &str =
    "Initialize new CLAUDE.md file(s) and optional skills/hooks with codebase documentation";

/// The prompt of `/statusline`, `{request}` what the person asks.
const STATUSLINE_PROMPT: &str = include_str!("statusline.md");

/// `/statusline [what]`: the model writes the `statusLine` of `~/.claude/settings.json`, from the
/// shell's prompt when nothing more is asked, as Claude Code's command has its agent do.
fn statusline(args: &str) -> Expansion {
    let request = match args.trim() {
        "" => "Configure my statusLine from my shell PS1 configuration",
        request => request,
    };
    let prompt = STATUSLINE_PROMPT.replace("{request}", request);
    Expansion::framed(Own::Statusline.name(), args, &prompt)
}

/// Where `/reload-skills` reads the skills again: the folders of the start, and the permissions
/// that gate those that grant tools or add hooks.
#[derive(Clone)]
pub struct SkillSource {
    /// Shared: a directory `/add-dir` adds stays for the next `/reload-skills`.
    roots: Arc<Mutex<ExtensionRoots>>,
    permissions: Permissions,
    /// Reads the enabled plugins again: `None` where the session has none to read.
    plugins: Option<PluginReader>,
}

/// Reads the enabled plugins from the settings and the folders again.
pub type PluginReader = Arc<dyn Fn() -> Vec<tmrw_tools::PluginParts> + Send + Sync>;

impl SkillSource {
    pub fn new(roots: ExtensionRoots, permissions: Permissions) -> Self {
        Self {
            roots: Arc::new(Mutex::new(roots)),
            permissions,
            plugins: None,
        }
    }

    /// The same source, with the way `/reload-plugins` reads the plugins.
    pub fn with_plugins(self, plugins: PluginReader) -> Self {
        Self {
            plugins: Some(plugins),
            ..self
        }
    }

    /// `/reload-plugins`: the plugins read again, their skills and commands with them. A plugin
    /// added or removed changes what comes before the conversation (the agents and the tools it
    /// lists), so that the prompt cache would be lost: without `force` nothing is reloaded.
    fn reload_plugins(&self, skills: &Skills, force: bool) -> String {
        let Some(read) = &self.plugins else {
            return "No plugins to reload.".to_owned();
        };
        let fresh = read();
        let mut roots = self.roots.lock().unwrap_or_else(PoisonError::into_inner);
        let names = fresh
            .iter()
            .map(|part| part.name().to_owned())
            .collect::<Vec<_>>();
        if !force && names != roots.plugin_names() {
            return "Warning: the enabled plugins changed, and reloading them would invalidate the prompt cache (the agents and tools listed before the conversation). Run /reload-plugins --force to reload anyway.".to_owned();
        }
        roots.set_plugins(fresh);
        drop(roots);
        let count = names.len();
        let noun = if count == 1 { "plugin" } else { "plugins" };
        format!("Reloaded {count} {noun}. {}", self.reload(skills))
    }

    /// Reads the skills again into `skills` with those of `dir`, a directory added to the
    /// session, as Claude Code reads its `.claude/skills`.
    pub fn add_directory(&self, dir: &std::path::Path, skills: &Skills) {
        self.roots
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .add(dir);
        self.reload(skills);
    }

    /// Reads the skills again into `skills` each time a `SessionStart` hook of `hooks` answers
    /// `reloadSkills: true`.
    pub fn reload_on_hook(&self, hooks: &tmrw_hooks::Hooks, skills: &Skills) {
        let (source, skills) = (self.clone(), skills.clone());
        hooks.on_reload_skills(move || {
            source.reload(&skills);
        });
    }

    /// Reads the skills again into `skills`, and says what changed.
    fn reload(&self, skills: &Skills) -> String {
        let roots = self
            .roots
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let fresh = Skills::load(&roots);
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
    let mut rows = costs(skills, root);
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

/// Each skill and command of the session, with how the settings show it, what its line costs in
/// the listing of the `Skill` tool and where it comes from.
fn costs(
    skills: &Skills,
    root: &std::path::Path,
) -> Vec<(tmrw_tools::SkillDef, Visibility, usize, &'static str)> {
    skills
        .now()
        .into_iter()
        .map(|(def, visibility)| {
            // About four characters a token, as Claude Code counts the listing.
            let tokens = skills
                .listing_line_of(&def)
                .map_or(0, |line| line.chars().count().div_ceil(4));
            let source = match (def.is_plugin(), def.file().starts_with(root)) {
                _ if def.is_bundled() => "bundled",
                (true, _) => "plugin",
                (false, true) => "project",
                (false, false) => "user",
            };
            (def, visibility, tokens, source)
        })
        .collect()
}

/// Writes the visibilities of `changes` into `skillOverrides` of the project's local settings,
/// the rest of the file as it was.
fn save_overrides(root: &std::path::Path, changes: &[(String, Shown)]) -> Result<(), String> {
    let local = root.join(".claude").join("settings.local.json");
    let text = match std::fs::read_to_string(&local) {
        Ok(text) if !text.trim().is_empty() => text,
        Ok(_) => "{}".to_owned(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => "{}".to_owned(),
        Err(error) => return Err(error.to_string()),
    };
    let mut document = tmrw_config::Document::new(text);
    for (name, shown) in changes {
        document
            .set(
                &["skillOverrides", name.as_str()],
                &serde_json::Value::from(shown.name()),
            )
            .map_err(|error| error.to_string())?;
    }
    if let Some(dir) = local.parent() {
        std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    }
    std::fs::write(&local, document.text()).map_err(|error| error.to_string())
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
    /// What `/chrome` in a prompt (the web, `-p`) reaches the browser server through.
    chrome: Option<tmrw_mcp::Control>,
    /// Where a skill the person invokes grants its tools, its effort and its model for the turn
    /// its prompt opens.
    turns: SkillTurns,
    /// Where `/reload-skills` reads them again.
    source: SkillSource,
    /// What `/memory` lists: `None` in `-p`, where Claude Code does not have the command.
    memory: Option<MemoryFiles>,
    /// What `/output-style` lists and changes.
    style: Option<StyleChoice>,
    /// What `/add-dir` adds to.
    adder: Option<DirectoryAdder>,
    /// What `/cd` moves and `/pwd` shows.
    dir: Option<SessionDir>,
    /// What `/worktree` enters and leaves.
    worktrees: Option<super::worktree::SessionWorktrees>,
    /// What `/permissions` lists and changes.
    rules: Option<PermissionRules>,
    fewer: Option<super::fewer_prompts::FewerPrompts>,
    /// What `/plugin` manages: the plugins of the user and of the project.
    plugin_home: Option<super::PluginHome>,
    /// What asks the small model for the next prompt.
    suggester: Option<Arc<dyn tmrw_hooks::Judge>>,
    /// Where `/skill-doctor` reads the uses.
    doctor: Option<SkillDoctor>,
    /// What `/doctor` checks: `None` in `-p` and under `DISABLE_DOCTOR_COMMAND`.
    checkup: Option<crate::doctor::Checkup>,
    /// What `/import` brings in: `None` in `-p`.
    importer: Option<crate::import::Importer>,
    agents: Option<AgentFiles>,
    /// `CLAUDE_CODE_NEW_INIT`: `/init` asks, then sets up `CLAUDE.md`, skills and hooks.
    new_init: bool,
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
            chrome: None,
            turns,
            source,
            memory: None,
            style: None,
            adder: None,
            dir: None,
            worktrees: None,
            rules: None,
            fewer: None,
            plugin_home: None,
            suggester: None,
            doctor: None,
            checkup: None,
            importer: None,
            agents: None,
            new_init: false,
        }
    }

    /// The same commands, with the interactive `/init` of `CLAUDE_CODE_NEW_INIT` when `on`.
    pub fn with_new_init(self, on: bool) -> Self {
        Self {
            new_init: on,
            ..self
        }
    }

    /// The same commands, with `/add-dir` adding through `adder`.
    pub fn with_adder(self, adder: DirectoryAdder) -> Self {
        Self {
            adder: Some(adder),
            ..self
        }
    }

    /// The same commands, with `/permissions` acting on `rules`.
    /// The same commands, with the next prompt guessed by `judge`'s small model.
    pub fn with_suggester(self, judge: Arc<dyn tmrw_hooks::Judge>) -> Self {
        Self {
            suggester: Some(judge),
            ..self
        }
    }

    /// The same commands, with `/fewer-permission-prompts` proposing from `fewer`.
    pub fn with_fewer(self, fewer: super::fewer_prompts::FewerPrompts) -> Self {
        Self {
            fewer: Some(fewer),
            ..self
        }
    }

    /// `/plugin` over the plugins of `cwd`'s user and project, when the variables name a home.
    pub fn with_plugin_home_of(self, cwd: &Path, vars: &HashMap<String, String>) -> Self {
        match super::PluginHome::from_env(cwd, vars) {
            Some(home) => self.with_plugin_home(home),
            None => self,
        }
    }

    pub fn with_plugin_home(self, home: super::PluginHome) -> Self {
        Self {
            plugin_home: Some(home.in_session()),
            ..self
        }
    }

    pub fn with_rules(self, rules: PermissionRules) -> Self {
        Self {
            rules: Some(rules),
            ..self
        }
    }

    /// The same commands, with `/cd` and `/pwd` acting on `dir`.
    pub fn with_dir(self, dir: SessionDir) -> Self {
        Self {
            dir: Some(dir),
            ..self
        }
    }

    /// The same commands, with `/worktree` acting on `worktrees`.
    pub(crate) fn with_worktrees(self, worktrees: super::worktree::SessionWorktrees) -> Self {
        Self {
            worktrees: Some(worktrees),
            ..self
        }
    }

    /// The same commands, with the `/agents` dialog on `agents`.
    pub(crate) fn with_agents(self, agents: AgentFiles) -> Self {
        Self {
            agents: Some(agents),
            ..self
        }
    }

    /// The same commands, with `/skill-doctor` reporting through `doctor`.
    pub fn with_doctor(self, doctor: SkillDoctor) -> Self {
        Self {
            doctor: Some(doctor),
            ..self
        }
    }

    /// The same commands, with `/doctor` and `/checkup` telling `checkup`.
    pub fn with_checkup(self, checkup: crate::doctor::Checkup) -> Self {
        Self {
            checkup: Some(checkup),
            ..self
        }
    }

    /// The same commands, with `/import` bringing in through `importer` when there is one.
    pub fn with_importer_if(self, importer: Option<crate::import::Importer>) -> Self {
        Self { importer, ..self }
    }

    /// The same commands, with `/chrome` in a prompt reaching the browser server through
    /// `control`.
    pub fn with_chrome(self, control: tmrw_mcp::Control) -> Self {
        Self {
            chrome: Some(control),
            ..self
        }
    }

    /// The report of `/skill-doctor` for the session `session`.
    fn doctor(&self, session: &str) -> String {
        let Some(doctor) = &self.doctor else {
            return "/skill-doctor needs the session journal.".to_owned();
        };
        let mut rows = costs(&self.skills, &self.root);
        rows.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.name().cmp(b.0.name())));
        let loaded = rows
            .iter()
            .map(|(def, visibility, tokens, source)| Loaded {
                def,
                visibility: *visibility,
                tokens: *tokens,
                source,
            })
            .collect::<Vec<_>>();
        doctor.report(session, &loaded, &self.skills, &self.mcp)
    }

    /// What `initialize` tells of the output styles, when the session has them.
    pub fn style_told(&self) -> Option<serde_json::Value> {
        self.style.as_ref().map(StyleChoice::told)
    }

    pub fn with_style(self, style: StyleChoice) -> Self {
        Self {
            style: Some(style),
            ..self
        }
    }

    /// The same commands, with `/memory` listing `files`.
    pub fn with_memory(self, files: MemoryFiles) -> Self {
        Self {
            memory: Some(files),
            ..self
        }
    }

    /// `prompt` as the model gets it: `/name args` loads the skill or command `name`, unless a
    /// `UserPromptExpansion` hook refuses it; the context of those hooks follows it.
    pub async fn expand(&self, prompt: &str, session: &str) -> Expansion {
        if let Some(files) = &self.memory
            && command(prompt).is_some_and(|(name, _)| name == MEMORY)
        {
            return Expansion::Local(files.render());
        }
        if self.memory.is_some() && command(prompt).is_some_and(|(name, _)| name == HOOKS) {
            return Expansion::Local(self.hooks.describe());
        }
        if let Some(style) = &self.style
            && let Some((OUTPUT_STYLE, args)) = command(prompt)
        {
            return Expansion::Local(style.command(args));
        }
        if let Some(adder) = &self.adder
            && let Some((ADD_DIR, args)) = command(prompt)
        {
            return Expansion::Local(adder.add(args, session).await);
        }
        if let Some(dir) = &self.dir {
            match command(prompt) {
                Some((CD, args)) => return Expansion::Local(dir.cd(args, session)),
                Some((PWD, _)) => return Expansion::Local(dir.pwd(session)),
                _ => {}
            }
        }
        if let Some(worktrees) = &self.worktrees
            && let Some((WORKTREE, args)) = command(prompt)
        {
            return Expansion::Local(worktrees.command(args, session).await);
        }
        if let Some(rules) = &self.rules
            && let Some((PERMISSIONS, args)) = command(prompt)
        {
            return Expansion::Local(rules.command(args));
        }
        if let Some(home) = &self.plugin_home
            && let Some((PLUGIN, args)) = command(prompt)
        {
            let home = home.clone();
            let args = args.to_owned();
            return Expansion::Local(
                tokio::task::spawn_blocking(move || home.slash(&args))
                    .await
                    .unwrap_or_else(|error| format!("The command failed: {error}")),
            );
        }
        if let Some(fewer) = &self.fewer
            && let Some((FEWER_PROMPTS, args)) = command(prompt)
        {
            let fewer = fewer.clone();
            let args = args.to_owned();
            return Expansion::Local(
                tokio::task::spawn_blocking(move || fewer.command(&args))
                    .await
                    .unwrap_or_else(|error| format!("The command failed: {error}")),
            );
        }
        if let Some(rules) = &self.rules
            && let Some((SANDBOX, args)) = command(prompt)
        {
            return Expansion::Local(rules.sandbox(args));
        }
        if let Some(checkup) = &self.checkup
            && let Some((DOCTOR | CHECKUP, args)) = command(prompt)
            && let Some(target) = args.strip_prefix("prompt-audit")
            && (target.is_empty() || target.starts_with(char::is_whitespace))
        {
            return Expansion::framed(DOCTOR, args, &checkup.prompt_audit(target).prompt());
        }
        if let Some(checkup) = &self.checkup
            && let Some((DOCTOR | CHECKUP, _)) = command(prompt)
        {
            let checkup = checkup.clone();
            return Expansion::Local(
                tokio::task::spawn_blocking(move || checkup.report().0)
                    .await
                    .unwrap_or_else(|error| format!("The checkup failed: {error}")),
            );
        }
        if let Some(importer) = &self.importer
            && let Some((IMPORT, args)) = command(prompt)
        {
            return Expansion::Local(importer.command(args).0);
        }
        if let Some(control) = &self.chrome
            && let Some((CHROME, args)) = command(prompt)
        {
            let args = match args {
                "" | "status" => String::new(),
                action @ ("enable" | "disable" | "reconnect") => {
                    format!("{action} chrome-devtools")
                }
                _ => {
                    return Expansion::Local(
                        "Usage: /chrome [enable|disable|reconnect]".to_owned(),
                    );
                }
            };
            return Expansion::Local(control.command(&args, &mut |_| {}).await);
        }
        if let Some((own, args)) = Own::invoked(prompt) {
            return match own {
                Own::List => Expansion::Local(listing(&self.skills, &self.root)),
                Own::Reload => Expansion::Local(self.source.reload(&self.skills)),
                Own::ReloadPlugins => Expansion::Local(self.source.reload_plugins(
                    &self.skills,
                    args.split_whitespace().any(|a| a == "--force"),
                )),
                Own::Init => Expansion::framed(
                    own.name(),
                    args,
                    if self.new_init {
                        NEW_INIT_PROMPT
                    } else {
                        INIT_PROMPT
                    },
                ),
                Own::Doctor => Expansion::Local(self.doctor(session)),
                Own::Debug => debug(args),
                Own::Statusline => statusline(args),
            };
        }
        if self.skills.invoked(prompt).is_none()
            && let Some((name, args)) = command(prompt)
            && self.mcp.knows_prompt(name)
        {
            let mut context = Vec::new();
            if self.hooks.listens(HookEvent::UserPromptExpansion) {
                let expansion = PromptExpansion {
                    session,
                    name,
                    args,
                    source: "mcp",
                    kind: "mcp_prompt",
                };
                match expansion.fire(&self.hooks).await {
                    Ok(given) => context = given,
                    Err(message) => return Expansion::Local(message),
                }
            }
            return match self.mcp.run_prompt(prompt).await {
                Some(Ok(text)) => Expansion::Prompt(
                    std::iter::once(text)
                        .chain(context)
                        .collect::<Vec<_>>()
                        .join("\n"),
                ),
                Some(Err(why)) => Expansion::Local(why),
                None => Expansion::Prompt(prompt.to_owned()),
            };
        }
        let mut context = Vec::new();
        if self.hooks.listens(HookEvent::UserPromptExpansion)
            && let Some((def, args)) = self.skills.invoked(prompt)
        {
            let source = if def.is_bundled() {
                "bundled"
            } else if def.is_plugin() {
                "plugin"
            } else if def.file().starts_with(&self.root) {
                "projectSettings"
            } else {
                "userSettings"
            };
            let expansion = PromptExpansion {
                session,
                name: def.name(),
                args,
                source,
                kind: "slash_command",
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
            // A forked skill grants nothing to the turn: what the hooks add goes to its agent.
            Expansion::Fork(mut skill) if !context.is_empty() => {
                skill.prompt = std::iter::once(skill.prompt)
                    .chain(context)
                    .collect::<Vec<_>>()
                    .join("\n");
                Expansion::Fork(skill)
            }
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
        Own::named(name).is_some()
            || (name == MEMORY && self.memory.is_some())
            || (name == HOOKS && self.memory.is_some())
            || (name == OUTPUT_STYLE && self.style.is_some())
            || (name == ADD_DIR && self.adder.is_some())
            || ((name == CD || name == PWD) && self.dir.is_some())
            || (name == WORKTREE && self.worktrees.is_some())
            || ((name == PERMISSIONS || name == SANDBOX) && self.rules.is_some())
            || ((name == DOCTOR || name == CHECKUP) && self.checkup.is_some())
            || (name == FEWER_PROMPTS && self.fewer.is_some())
            || (name == PLUGIN && self.plugin_home.is_some())
            || (name == IMPORT && self.importer.is_some())
            || self
                .skills
                .find(name)
                .is_some_and(|def| def.is_user_invocable())
            || self.mcp.knows_prompt(name)
    }

    fn memory_dialog(&self) -> Option<MemoryDialog> {
        self.memory.as_ref().map(MemoryFiles::dialog)
    }

    fn permissions_dialog(&self) -> Option<tmrw_tui::PermissionsDialog> {
        self.rules.as_ref().map(PermissionRules::dialog)
    }

    fn add_permission_rule(
        &self,
        kind: tmrw_tui::RuleKind,
        rule: &str,
        place: tmrw_tui::RuleWhere,
    ) -> String {
        match &self.rules {
            Some(rules) => rules.add(kind, rule, place),
            None => "the session keeps no rules".to_owned(),
        }
    }

    fn remove_permission_rule(&self, rule: &str) -> String {
        match &self.rules {
            Some(rules) => rules.remove(rule),
            None => "the session keeps no rules".to_owned(),
        }
    }

    fn approve_blocked(&self, rows: &[usize], now: bool) -> Option<(Vec<String>, String)> {
        self.rules.as_ref()?.approve(rows, now)
    }

    fn set_auto_memory(&self, on: bool) -> Result<(), String> {
        match &self.memory {
            Some(files) => files.set_auto_memory(on),
            None => Err("the session has no memory dialog".to_owned()),
        }
    }

    fn set_auto_dream(&self, on: bool) -> Result<(), String> {
        match &self.memory {
            Some(files) => files.write_flag("autoDreamEnabled", on),
            None => Err("the session has no memory dialog".to_owned()),
        }
    }

    fn suggest_prompt(&self, transcript: String) -> BoxFuture<'static, Option<String>> {
        let Some(judge) = self.suggester.clone() else {
            return Box::pin(async { None });
        };
        let asking = judge.judge(tmrw_hooks::Judgement {
            system: "You predict what the user will type next in a coding assistant.".into(),
            prompt: "Predict the user's next message to the assistant: at most 12 words, in \
                     their own voice and language, a natural follow-up. Answer with the message \
                     alone, or with nothing when no follow-up is obvious."
                .into(),
            model: Some("haiku".into()),
            investigate: false,
            jev: false,
            session: String::new(),
            transcript: Some(transcript),
            transcript_path: String::new(),
        });
        Box::pin(async move {
            let text = asking.await.ok()?;
            let text = text.trim().trim_matches('"').trim();
            (!text.is_empty() && !text.contains('\n') && text.chars().count() <= 120)
                .then(|| text.to_owned())
        })
    }

    fn background_memory_task(&self, turn: usize) -> Option<String> {
        self.memory.as_ref()?.background_task(turn)
    }

    fn skill_rows(&self) -> Option<Vec<SkillRow>> {
        Some(
            costs(&self.skills, &self.root)
                .into_iter()
                .map(|(def, visibility, tokens, source)| SkillRow {
                    name: def.name().to_owned(),
                    source: source.to_owned(),
                    tokens,
                    shown: match visibility {
                        Visibility::On => Shown::On,
                        Visibility::NameOnly => Shown::NameOnly,
                        Visibility::UserInvocableOnly => Shown::UserInvocableOnly,
                        Visibility::Off => Shown::Off,
                    },
                    plugin: def.is_plugin(),
                })
                .collect(),
        )
    }

    fn agent_rows(&self) -> Option<Vec<AgentRow>> {
        self.agents.as_ref().map(AgentFiles::rows)
    }

    fn create_agent(&self, draft: &AgentDraft) -> Result<PathBuf, String> {
        self.agents
            .as_ref()
            .ok_or("no agents in this session")?
            .create(draft)
    }

    fn delete_agent(&self, name: &str) -> Result<(), String> {
        self.agents
            .as_ref()
            .ok_or("no agents in this session")?
            .delete(name)
    }

    fn agents_dir(&self, personal: bool) -> Option<PathBuf> {
        self.agents.as_ref()?.dir(personal)
    }

    fn save_visibility(&self, changes: &[(String, Shown)]) -> Result<(), String> {
        save_overrides(&self.root, changes)?;
        for (name, shown) in changes {
            if let Some(visibility) = Visibility::named(shown.name()) {
                self.skills.set_visibility(name, visibility);
            }
        }
        Ok(())
    }

    fn menu(&self) -> Vec<MenuCommand> {
        let own = Own::ALL
            .into_iter()
            .map(|own| match own {
                Own::Init if self.new_init => (own.name(), NEW_INIT_SUMMARY),
                own => (own.name(), own.summary()),
            })
            .chain(
                self.memory
                    .as_ref()
                    .map(|_| (MEMORY, "Edit Claude memory files")),
            )
            .chain(
                self.memory
                    .as_ref()
                    .map(|_| (HOOKS, "View hook configurations for tool events")),
            )
            .chain(self.style.as_ref().map(|_| {
                (
                    OUTPUT_STYLE,
                    "Set the output style directly or from a selection menu",
                )
            }))
            .chain(
                self.adder
                    .as_ref()
                    .map(|_| (ADD_DIR, "Add a new working directory")),
            )
            .chain(self.dir.iter().flat_map(|_| {
                [
                    (CD, "Move this session to a new working directory"),
                    (PWD, "Show the current working directory"),
                ]
            }))
            .chain(
                self.worktrees
                    .as_ref()
                    .map(|_| (WORKTREE, "Work in an isolated git worktree, or leave it")),
            )
            .chain(self.checkup.iter().flat_map(|_| {
                [
                    (
                        DOCTOR,
                        "Diagnose and verify your Claude Code installation and settings",
                    ),
                    (CHECKUP, "Alias of /doctor"),
                ]
            }))
            .chain(self.importer.as_ref().map(|_| {
                (
                    IMPORT,
                    "Import config, instructions, MCP servers, commands, agents and skills from Codex, Gemini CLI, Cursor or opencode",
                )
            }))
            .chain(self.plugin_home.as_ref().map(|_| {
                (
                    PLUGIN,
                    "Manage plugins and marketplaces (/plugin install|enable|disable|uninstall|update|marketplace …)",
                )
            }))
            .chain(self.fewer.as_ref().map(|_| {
                (
                    FEWER_PROMPTS,
                    "Pre-approve safe read-only commands based on your usage",
                )
            }))
            .chain(self.rules.as_ref().into_iter().flat_map(|_| {
                [
                    (PERMISSIONS, "Manage allow & deny tool permission rules"),
                    (SANDBOX, "Configure sandbox settings"),
                ]
            }))
            .map(|(name, summary)| MenuCommand {
                name: name.to_owned(),
                summary: summary.to_owned(),
                origin: Origin::BuiltIn,
            });
        let skills = self
            .skills
            .now()
            .into_iter()
            .filter(|(def, visibility)| def.is_user_invocable() && visibility.for_user())
            .map(|(def, _)| MenuCommand {
                summary: match def.argument_hint() {
                    Some(hint) => format!("{hint} · {}", def.menu_description()),
                    None => def.menu_description().to_owned(),
                },
                name: def.name().to_owned(),
                origin: match (def.is_mcp(), def.is_plugin()) {
                    (true, _) => Origin::Mcp,
                    (_, true) => Origin::Plugin,
                    _ => Origin::Skill,
                },
            });
        let prompts = self
            .mcp
            .prompt_commands()
            .into_iter()
            .map(|prompt| MenuCommand {
                summary: match prompt.arguments.is_empty() {
                    true => prompt.description,
                    false => format!("{} · {}", prompt.arguments.join(" "), prompt.description),
                },
                name: prompt.name,
                origin: Origin::Mcp,
            });
        own.chain(skills).chain(prompts).collect()
    }

    fn expand(&self, text: &str, session: &str) -> BoxFuture<'static, Expanded> {
        let (this, text, session) = (self.clone(), text.to_owned(), session.to_owned());
        Box::pin(async move {
            match this.expand(&text, &session).await {
                Expansion::Prompt(text) => Expanded::Prompt(text),
                Expansion::Local(text) => Expanded::Local(text),
                Expansion::Fork(skill) => Expanded::Fork(skill),
            }
        })
    }
}

impl tmrw_core::CommandCatalog for SessionCommands {
    fn entries(&self) -> Vec<tmrw_core::CommandEntry> {
        use tmrw_core::{CommandEntry, CommandKind, SkillShown};
        let rows = costs(&self.skills, &self.root);
        SlashCommands::menu(self)
            .into_iter()
            .map(|command| {
                let row = rows.iter().find(|(def, ..)| def.name() == command.name);
                CommandEntry {
                    kind: match command.origin {
                        Origin::BuiltIn => CommandKind::BuiltIn,
                        Origin::Skill => CommandKind::Skill,
                        Origin::Plugin => CommandKind::Plugin,
                        Origin::Mcp => CommandKind::Mcp,
                    },
                    shown: row.map(|(_, visibility, ..)| match visibility {
                        Visibility::On => SkillShown::On,
                        Visibility::NameOnly => SkillShown::NameOnly,
                        Visibility::UserInvocableOnly => SkillShown::UserInvocableOnly,
                        Visibility::Off => SkillShown::Off,
                    }),
                    tokens: row.map(|(_, _, tokens, _)| u32::try_from(*tokens).unwrap_or(u32::MAX)),
                    // The agent of a `context: fork` skill reads the file as its instructions,
                    // about four characters a token.
                    fork_tokens: row.and_then(|(def, ..)| {
                        def.fork_agent()?;
                        let bytes = std::fs::metadata(def.file()).ok()?.len();
                        Some(u32::try_from(bytes.div_ceil(4)).unwrap_or(u32::MAX))
                    }),
                    name: command.name,
                    summary: command.summary,
                }
            })
            .collect()
    }

    fn show(&self, name: &str, shown: tmrw_core::SkillShown) -> Result<(), String> {
        let shown = match shown {
            tmrw_core::SkillShown::On => Shown::On,
            tmrw_core::SkillShown::NameOnly => Shown::NameOnly,
            tmrw_core::SkillShown::UserInvocableOnly => Shown::UserInvocableOnly,
            tmrw_core::SkillShown::Off => Shown::Off,
        };
        SlashCommands::save_visibility(self, &[(name.to_owned(), shown)])
    }
}

/// What `/memory` lists, as Claude Code's dialog does: the user and project `CLAUDE.md`, even
/// before they exist, every other instruction file the session read, and the auto memory.
#[derive(Debug, Clone)]
pub struct MemoryFiles {
    /// Each file, the scope Claude Code names it by and the file that imports it, in the order
    /// of the context message.
    files: Vec<(&'static str, PathBuf, Option<PathBuf>)>,
    /// The auto memory folder, unless the auto memory is off.
    auto: Option<PathBuf>,
    /// The working directory, that the dialog shows the paths from, and the home.
    cwd: PathBuf,
    home: Option<PathBuf>,
    /// The memory folders of the agents: name, scope and folder.
    agents: Vec<(String, &'static str, PathBuf)>,
    /// The user's `settings.json`, where the dialog turns the auto memory on or off.
    settings: Option<PathBuf>,
    /// Why the auto memory cannot change here (safe mode).
    held: Option<String>,
    /// The state the dialog last gave the auto memory.
    toggled: Arc<Mutex<Option<bool>>>,
    /// The journal, where the post-mortems tell the lessons they wrote to the memory.
    written: Option<PathBuf>,
}

impl MemoryFiles {
    /// `user` and `project` are where the user and project `CLAUDE.md` are or would be;
    /// `loaded`, the files the session read, with their scope and their importer.
    pub fn new(
        user: Option<PathBuf>,
        project: PathBuf,
        loaded: impl IntoIterator<Item = (&'static str, PathBuf, Option<PathBuf>)>,
        auto: Option<PathBuf>,
    ) -> Self {
        let cwd = project.parent().map(PathBuf::from).unwrap_or_default();
        let mut files = user
            .map(|path| ("User", path, None))
            .into_iter()
            .chain([("Project", project, None)])
            .collect::<Vec<_>>();
        for (scope, path, parent) in loaded {
            if !files.iter().any(|(_, known, _)| *known == path) {
                files.push((scope, path, parent));
            }
        }
        Self {
            files,
            auto,
            cwd,
            home: None,
            agents: Vec::new(),
            settings: None,
            held: None,
            toggled: Arc::default(),
            written: None,
        }
    }

    /// The dialog lists the lessons the post-mortems wrote, from the journal at `journal`.
    pub fn with_written(self, journal: PathBuf) -> Self {
        Self {
            written: Some(journal),
            ..self
        }
    }

    /// The same files, for the dialog: `home` shortens the paths, `agents` gives the memory
    /// folders of the agents, `settings` is the user's `settings.json` and `held` why the auto
    /// memory cannot change.
    pub fn for_dialog(
        self,
        home: Option<PathBuf>,
        agents: Vec<(String, &'static str, PathBuf)>,
        settings: Option<PathBuf>,
        held: Option<String>,
    ) -> Self {
        Self {
            home,
            agents,
            settings,
            held,
            ..self
        }
    }

    fn render(&self) -> String {
        let mut out = vec!["Memory files".to_owned()];
        out.extend(self.files.iter().map(|(scope, path, _)| {
            let missing = match path.exists() {
                true => "",
                false => " (not created yet)",
            };
            format!("  {scope} memory · {}{missing}", path.display())
        }));
        out.push(match &self.auto {
            Some(dir) => format!("Auto memory: on · {}", dir.display()),
            None => "Auto memory: off".to_owned(),
        });
        out.join("\n")
    }

    /// `path` as the dialog shows it: from the working directory, from the home, or whole.
    fn shown(&self, path: &Path) -> String {
        if let Ok(rest) = path.strip_prefix(&self.cwd) {
            return format!("./{}", rest.display());
        }
        if let Some(home) = &self.home
            && let Ok(rest) = path.strip_prefix(home)
        {
            return format!("~/{}", rest.display());
        }
        path.display().to_string()
    }

    /// The dialog of Claude Code 2.1.330.
    fn dialog(&self) -> MemoryDialog {
        let in_git = self.cwd.ancestors().any(|dir| dir.join(".git").exists());
        let mut depths = std::collections::HashMap::<&Path, usize>::new();
        let files = self
            .files
            .iter()
            .enumerate()
            .map(|(at, (scope, path, parent))| {
                let depth = parent
                    .as_deref()
                    .map_or(0, |parent| depths.get(parent).copied().unwrap_or(0) + 1);
                depths.insert(path, depth);
                let project = *scope == "Project" && *path == self.cwd.join("CLAUDE.md");
                let label = match (at, *scope) {
                    (0, "User") => "User instructions".to_owned(),
                    _ if project => "Project instructions".to_owned(),
                    _ if depth > 0 => {
                        format!("{}L {}", "· ".repeat(depth - 1), self.shown(path))
                    }
                    _ => self.shown(path),
                };
                let description = if *scope == "User" {
                    "Saved in ~/.claude/CLAUDE.md".to_owned()
                } else if project {
                    match in_git {
                        true => "Checked in at ./CLAUDE.md".to_owned(),
                        false => "Saved in ./CLAUDE.md".to_owned(),
                    }
                } else if parent.is_some() {
                    "@-imported".to_owned()
                } else {
                    String::new()
                };
                MemoryRow {
                    label,
                    description,
                    path: path.clone(),
                }
            })
            .collect();
        let folders = self
            .auto
            .iter()
            .map(|dir| MemoryRow {
                label: "Open auto-memory folder".to_owned(),
                description: String::new(),
                path: dir.clone(),
            })
            .chain(self.agents.iter().map(|(name, scope, dir)| MemoryRow {
                label: format!("Open {name} agent memory"),
                description: format!("{scope} scope"),
                path: dir.clone(),
            }))
            .chain(self.lessons())
            .collect();
        let toggled = *self.toggled.lock().unwrap_or_else(PoisonError::into_inner);
        MemoryDialog {
            auto_memory: AutoMemoryToggle {
                on: toggled.unwrap_or(self.auto.is_some()),
                held: self.held.clone(),
            },
            auto_dream: self.dream().map(|dream| AutoDreamRow {
                on: self.dream_enabled(),
                status: dream.status(std::time::SystemTime::now()),
            }),
            files,
            folders,
        }
    }

    /// The lessons the post-mortems wrote in the auto memory, newest first.
    fn lessons(&self) -> Vec<MemoryRow> {
        let (Some(dir), Some(journal)) = (&self.auto, &self.written) else {
            return Vec::new();
        };
        let writes = tmrw_store::Journal::open(journal)
            .and_then(|journal| journal.memory_writes(5))
            .unwrap_or_default();
        writes
            .into_iter()
            .map(|(file, motif)| MemoryRow {
                label: format!("Lesson {file}"),
                description: motif,
                path: dir.join(file),
            })
            .collect()
    }

    /// The consolidation of the auto memory, when the session has one.
    fn dream(&self) -> Option<tmrw_context::Dream> {
        self.auto.clone().map(tmrw_context::Dream::new)
    }

    /// `autoDreamEnabled` of the user's `settings.json`, off unless it is true.
    fn dream_enabled(&self) -> bool {
        self.settings
            .as_ref()
            .and_then(|file| std::fs::read_to_string(file).ok())
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
            .and_then(|json| json.get("autoDreamEnabled")?.as_bool())
            .unwrap_or(false)
    }

    /// The prompt of the background pass after the turn number `turn`: the consolidation when it
    /// is due, else the extraction every [`tmrw_context::EXTRACT_EVERY`] turns. `None` while the
    /// Auto-dream is off.
    fn background_task(&self, turn: usize) -> Option<String> {
        let dream = self.dream().filter(|_| self.dream_enabled())?;
        let now = std::time::SystemTime::now();
        if dream.due(now) && dream.begin().is_ok() {
            let transcripts = self.auto.as_deref()?.parent()?.to_owned();
            return Some(dream.prompt(&transcripts));
        }
        turn.is_multiple_of(tmrw_context::EXTRACT_EVERY)
            .then(|| dream.extraction_prompt())
    }

    /// Writes `autoMemoryEnabled` in the user's `settings.json`.
    fn set_auto_memory(&self, on: bool) -> Result<(), String> {
        self.write_flag("autoMemoryEnabled", on)?;
        *self.toggled.lock().unwrap_or_else(PoisonError::into_inner) = Some(on);
        Ok(())
    }

    /// Writes the boolean `key` in the user's `settings.json`.
    fn write_flag(&self, key: &str, on: bool) -> Result<(), String> {
        if let Some(held) = &self.held {
            return Err(held.clone());
        }
        let Some(file) = &self.settings else {
            return Err("no user settings file".to_owned());
        };
        let text = match std::fs::read_to_string(file) {
            Ok(text) if !text.trim().is_empty() => text,
            Ok(_) => "{}".to_owned(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => "{}".to_owned(),
            Err(error) => return Err(error.to_string()),
        };
        let mut document = tmrw_config::Document::new(text);
        document
            .set(&[key], &serde_json::Value::Bool(on))
            .map_err(|error| error.to_string())?;
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
        }
        std::fs::write(file, document.text()).map_err(|error| error.to_string())?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_lists_the_user_and_project_files_even_missing_then_the_others_and_the_auto_memory() {
        let dir = tempfile::tempdir().unwrap();
        let (user, project, rule) = (
            dir.path().join("home/CLAUDE.md"),
            dir.path().join("CLAUDE.md"),
            dir.path().join(".claude/rules/style.md"),
        );
        std::fs::write(&project, "be brief").unwrap();
        let files = MemoryFiles::new(
            Some(user.clone()),
            project.clone(),
            [
                ("Project", project.clone(), None),
                ("Project", rule.clone(), None),
            ],
            Some(dir.path().join("memory")),
        );
        assert_eq!(
            files.render(),
            format!(
                "Memory files\n  User memory · {} (not created yet)\n  Project memory · {}\n  \
                 Project memory · {} (not created yet)\nAuto memory: on · {}",
                user.display(),
                project.display(),
                rule.display(),
                dir.path().join("memory").display()
            )
        );
        let off = MemoryFiles::new(None, project, [], None);
        assert!(off.render().ends_with("\nAuto memory: off"));
    }

    #[test]
    fn memory_is_a_command_of_the_terminal_only() {
        assert_eq!(command("/memory now"), Some((MEMORY, "now")));
        assert!(Own::named(MEMORY).is_none());
    }
}
