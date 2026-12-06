//! Skills and custom commands, as Claude Code reads them: the `SKILL.md` of each folder of
//! `skills`, and the Markdown files of `commands` (a subfolder is a namespace: `frontend/build.md`
//! is `/frontend:build`), in the `.tmrw`, `.agents` and `.claude` roots of the project and of the
//! user. The model loads them with the [`Skill`] tool, the user with `/name args`
//! ([`Skills::expand`]).

mod arrivals;
mod body;
pub mod bundled;
mod overrides;
mod plugin;
mod preload;
mod slash;
mod tool;
mod turn;

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};

use serde_json::Value;
use tmrw_provider::Effort;

use crate::plugin::{PluginParts, PluginVars};
use crate::task::{Field, parse_header, split_top_level};

pub use arrivals::{Arrived, Reloaded};
pub use body::{InjectionFailure, Injector, Invoker, Origin};
pub use overrides::{SkillOverrides, Visibility};
pub use preload::{Preloaded, Preloads};
pub use slash::{Expansion, ForkedSkill};
pub use tool::{LoadedSkill, Skill};
pub use turn::{SkillTurns, Steering, TurnGrants};

/// Claude Code cuts the listing of a skill (`description` and `when_to_use`) at this length.
const MAX_LISTING_CHARS: usize = 1_536;

/// How Claude Code bounds the listing of the skills: each description is cut at `max_desc`
/// characters, and the whole listing takes at most `budget` characters (a fraction of the
/// context window), its descriptions shortened evenly when it goes past, which the listing says.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ListingLimits {
    max_desc: usize,
    budget: usize,
}

impl Default for ListingLimits {
    fn default() -> Self {
        Self::new(None, None, 200_000)
    }
}

impl ListingLimits {
    /// The Claude Code defaults: 1536 characters, 1 % of the window at 4 characters a token.
    pub fn new(max_desc: Option<usize>, fraction: Option<f64>, window_tokens: u64) -> Self {
        let fraction = fraction.filter(|f| *f > 0.0).unwrap_or(0.01);
        Self {
            max_desc: max_desc.unwrap_or(MAX_LISTING_CHARS),
            budget: (window_tokens as f64 * 4.0 * fraction) as usize,
        }
    }

    fn fit(&self, lines: Vec<String>) -> String {
        let cut = |line: &str, max: usize| match line.split_once(": ") {
            Some((name, desc)) if desc.chars().count() > max => {
                let kept = desc.chars().take(max.saturating_sub(1)).collect::<String>();
                format!("{name}: {}…", kept.trim_end())
            }
            _ => line.to_owned(),
        };
        let lines = lines
            .iter()
            .map(|line| cut(line, self.max_desc))
            .collect::<Vec<_>>();
        let total = lines.iter().map(|l| l.chars().count() + 1).sum::<usize>();
        if total <= self.budget || lines.is_empty() {
            return lines.join("\n");
        }
        let overhead = lines
            .iter()
            .map(|l| {
                l.split_once(": ")
                    .map_or(l.len(), |(n, _)| n.chars().count() + 3)
            })
            .sum::<usize>();
        let each = self.budget.saturating_sub(overhead) / lines.len();
        let mut shortened = lines
            .iter()
            .map(|line| cut(line, each.max(20)))
            .collect::<Vec<_>>();
        shortened.push("(Descriptions were shortened to fit the skill listing budget.)".into());
        shortened.join("\n")
    }
}

/// What a definition is: a skill folder, whose instructions refer to the files beside its
/// `SKILL.md`, or a command file, which has no folder of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Form {
    Skill,
    Command,
}

/// A skill or a command, as its frontmatter declares it. The body is read again at each
/// invocation, so that an edit during the session applies at once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillDef {
    name: String,
    description: String,
    /// The `SKILL.md`, or the command's file.
    file: PathBuf,
    form: Form,
    /// `disable-model-invocation: true` makes it the user's alone.
    model_invocable: bool,
    /// `user-invocable: false` keeps it out of the user's `/` commands.
    user_invocable: bool,
    /// `arguments`: the names `$name` stands for, in the order of the arguments.
    arguments: Vec<String>,
    /// `argument-hint`: what the `/` menu shows after the name.
    argument_hint: Option<String>,
    /// `menu-description`: what the `/` menu says of it in place of its description.
    menu_description: Option<String>,
    /// It ships in the binary ([`bundled`]).
    bundled: bool,
    /// An MCP server serves it.
    mcp: bool,
    /// `allowed-tools`: the permission rules a call of the skill grants, its `!` commands and
    /// the rest of the turn.
    allowed_tools: Vec<String>,
    /// `disallowed-tools`: the rules that deny tools for the rest of the turn.
    disallowed_tools: Vec<String>,
    /// `effort`: the reasoning effort of the rest of the turn.
    effort: Option<Effort>,
    /// `model`: the model of the rest of the turn; `inherit`, or none, keeps the session's.
    model: Option<String>,
    /// `paths`: the files, in the syntax of `.gitignore` from the working directory, one of which
    /// the session must touch before the skill is available.
    paths: Vec<String>,
    /// The `hooks` of the frontmatter, as JSON: they run once the skill is invoked.
    hooks: Option<Value>,
    /// Another name it answers to: a plugin skill's own `name`, beside the one its folder gives.
    alias: Option<String>,
    /// The variables of the plugin it comes from, which its body uses.
    plugin: Option<Arc<PluginVars>>,
    /// `context: fork`: the agent its instructions run in, `agent` of the frontmatter, else
    /// general-purpose.
    fork: Option<String>,
    /// The body when it is not in `file`: a `command` of `opencode.json`.
    template: Option<String>,
}

impl SkillDef {
    /// Reads the definition in `text`, the content of `file`; `name` is the one its path gives,
    /// which the frontmatter's `name` replaces for a skill.
    pub fn parse(text: &str, name: &str, file: PathBuf, form: Form) -> Self {
        let (header, body) = split(text);
        let fields = parse_header(&header);
        let text_of = |key: &str| match fields.get(key) {
            Some(Field::Text(text)) if !text.trim().is_empty() => Some(text.trim().to_string()),
            _ => None,
        };
        let list_of = |key: &str| match fields.get(key) {
            Some(Field::Text(text)) => words(text),
            Some(Field::List(items)) => items.clone(),
            None => Vec::new(),
        };
        let flag = |key: &str| {
            text_of(key).map(|value| matches!(value.as_str(), "true" | "yes" | "on" | "1"))
        };
        let description = [text_of("description"), text_of("when_to_use")]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" ");
        let description = match description.is_empty() {
            // Without a description, Claude Code uses the first line of the content.
            true => body
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty())
                .unwrap_or_default()
                .to_string(),
            false => description,
        };
        let name = match form {
            Form::Skill => text_of("name").unwrap_or_else(|| name.to_string()),
            Form::Command => name.to_string(),
        };
        Self {
            name,
            description: description.chars().take(MAX_LISTING_CHARS).collect(),
            file,
            form,
            model_invocable: !flag("disable-model-invocation").unwrap_or(false),
            user_invocable: flag("user-invocable").unwrap_or(true),
            arguments: list_of("arguments"),
            argument_hint: text_of("argument-hint"),
            menu_description: text_of("menu-description"),
            bundled: false,
            mcp: false,
            allowed_tools: list_of("allowed-tools"),
            disallowed_tools: match fields.contains_key("disallowed-tools") {
                true => list_of("disallowed-tools"),
                false => list_of("disallowedTools"),
            },
            // An effort Claude Code does not know is dropped; tmrw takes no number of tokens.
            effort: text_of("effort").and_then(|effort| effort.parse().ok()),
            model: text_of("model").filter(|model| !model.eq_ignore_ascii_case("inherit")),
            paths: conditional_paths(list_of("paths")),
            hooks: crate::yaml::nested(&header, "hooks"),
            alias: None,
            plugin: None,
            fork: (text_of("context").as_deref() == Some("fork"))
                .then(|| text_of("agent").unwrap_or_else(|| "general-purpose".to_owned())),
            template: None,
        }
    }

    /// The definition as a plugin's: named `name`, also answering to `alias`, with the plugin's
    /// variables in its body and its `allowed-tools`.
    fn of_plugin(self, name: String, alias: Option<String>, vars: &Arc<PluginVars>) -> Self {
        Self {
            alias: alias.filter(|alias| *alias != name),
            name,
            allowed_tools: self
                .allowed_tools
                .iter()
                .map(|rule| vars.expand(rule))
                .collect(),
            plugin: Some(vars.clone()),
            ..self
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// The skill of a subfolder `prefix` of the working directory: named `prefix:name`, as
    /// Claude Code lists it. Its hooks wait, as those of the project's files do.
    fn scoped(self, prefix: &str) -> Self {
        Self {
            name: format!("{prefix}:{}", self.name),
            alias: None,
            hooks: None,
            mcp: true,
            ..self
        }
    }

    /// Whether an MCP server serves it.
    pub fn is_mcp(&self) -> bool {
        self.mcp
    }

    /// Its line in a listing of the `Skill` tool.
    fn listing_line(&self) -> String {
        match &self.alias {
            Some(alias) => format!("- {} ({alias}): {}", self.name, self.description),
            None => format!("- {}: {}", self.name, self.description),
        }
    }

    /// Whether it waits for a file its `paths` match.
    pub(crate) fn is_conditional(&self) -> bool {
        !self.paths.is_empty()
    }

    /// The other name it answers to, if any.
    pub fn alias(&self) -> Option<&str> {
        self.alias.as_deref()
    }

    /// Whether `name` is its name or its alias.
    fn answers_to(&self, name: &str) -> bool {
        self.name == name || self.alias.as_deref() == Some(name)
    }

    pub fn description(&self) -> &str {
        &self.description
    }

    /// What the `/` menu says of it: its `menu-description`, else its description.
    pub fn menu_description(&self) -> &str {
        self.menu_description
            .as_deref()
            .unwrap_or(&self.description)
    }

    /// Whether it ships in the binary.
    pub fn is_bundled(&self) -> bool {
        self.bundled
    }

    /// Its `argument-hint`, which the `/` menu shows after the name.
    pub fn argument_hint(&self) -> Option<&str> {
        self.argument_hint.as_deref()
    }

    /// Whether a plugin brings it.
    pub fn is_plugin(&self) -> bool {
        self.plugin.is_some()
    }

    /// The file the definition is read from.
    pub fn file(&self) -> &Path {
        &self.file
    }

    pub fn hooks(&self) -> Option<&Value> {
        self.hooks.as_ref()
    }

    /// What invoking it changes for the rest of the turn: the tools it allows and denies, its
    /// effort and its model.
    pub fn for_the_turn(&self) -> TurnGrants {
        TurnGrants::new(
            self.allowed_tools.clone(),
            self.disallowed_tools.clone(),
            self.steering(),
        )
    }

    /// The effort and the model it asks for: those of the rest of the turn, or of the agent a
    /// `context: fork` skill runs in.
    pub(crate) fn steering(&self) -> Steering {
        Steering {
            effort: self.effort,
            model: self.model.clone(),
        }
    }

    /// Claude Code asks before the model loads a skill that grants tools or adds hooks: what it
    /// changes reaches beyond its instructions.
    pub fn needs_approval(&self) -> bool {
        !self.allowed_tools.is_empty() || self.hooks.is_some()
    }

    /// The agent a `context: fork` skill runs in; `None` loads it into the conversation.
    pub fn fork_agent(&self) -> Option<&str> {
        self.fork.as_deref()
    }

    pub fn is_model_invocable(&self) -> bool {
        self.model_invocable
    }

    pub fn is_user_invocable(&self) -> bool {
        self.user_invocable
    }

    /// Takes out of the hooks of a definition whose file lies under `dir` those `sift` takes
    /// (it says whether it took any), and gives that file when it took some.
    fn hold_back_hooks(
        &mut self,
        dir: &Path,
        sift: &dyn Fn(&mut Value) -> bool,
    ) -> Option<PathBuf> {
        if !self.file.starts_with(dir) {
            return None;
        }
        let hooks = self.hooks.as_mut()?;
        if !sift(hooks) {
            return None;
        }
        if hooks.as_object().is_none_or(serde_json::Map::is_empty) {
            self.hooks = None;
        }
        Some(self.file.clone())
    }

    /// The folder of a skill, which its instructions name; a command has none.
    fn dir(&self) -> Option<&Path> {
        match self.form {
            Form::Skill => self.file.parent(),
            Form::Command => None,
        }
    }

    /// What the model reads of the definition invoked with `args`: the body, its arguments and
    /// its `${…}` variables in place, the output of its `!` commands in place of them, and for a
    /// skill the folder it lives in at the head.
    ///
    /// # Errors
    /// The message of the file that cannot be read, or of a `!` command refused or failed.
    pub async fn load(
        &self,
        args: &str,
        session: &str,
        shell: &dyn Injector,
        invoker: Invoker,
    ) -> Result<String, String> {
        let origin = Origin {
            skill: self,
            invoker,
            session,
        };
        let text = match &self.template {
            Some(template) => template.clone(),
            None => tokio::fs::read_to_string(&self.file)
                .await
                .map_err(|err| format!("Cannot read the skill {}: {err}", self.name))?,
        };
        let dir = self.dir().map(|dir| dir.display().to_string());
        let body = body::Body::new(split(&text).1)
            .with_arguments(args, &self.arguments)
            .with_variables(dir.as_deref(), session, self.plugin.as_deref())
            .with_injections(shell, &self.allowed_tools, Some(&origin))
            .await?;
        Ok(match dir {
            Some(dir) => format!("Base directory for this skill: {dir}\n\n{body}"),
            None => body,
        })
    }
}

/// The directories that hold skills, agents, commands and hooks (ADR 0019): `.tmrw`, `.agents` and
/// `.claude` in the project, and the same three for the user (`~/.config/tmrw`, `~/.agents`,
/// `~/.claude`). On a name that two of them hold, the project wins over the user, and in each of
/// the two `.tmrw` wins over `.agents`, which wins over `.claude`.
#[derive(Debug, Clone, Default)]
pub struct ExtensionRoots {
    /// The least specific first: the order in which a later one replaces an earlier one.
    roots: Vec<PathBuf>,
    /// The enabled plugins, whose definitions are named `plugin:name`.
    plugins: Vec<PluginParts>,
    /// The `.claude/skills` of the directories of `--add-dir`, the one that wins first.
    added: Vec<PathBuf>,
    /// The folder of the bundled skills, below every other root; `None` without them.
    bundled: Option<PathBuf>,
    /// `disableBundledSkills` or `CLAUDE_CODE_DISABLE_BUNDLED_SKILLS` turned them off.
    bundled_off: bool,
    /// The `opencode.json` files, the least specific first: their `command` entries are commands.
    opencode: Vec<PathBuf>,
}

impl ExtensionRoots {
    /// `user` holds the user's directories, the one that wins first.
    pub fn new(cwd: &Path, user: &[PathBuf]) -> Self {
        let project = [".tmrw", ".agents", ".claude"].map(|name| cwd.join(name));
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")));
        Self {
            opencode: config
                .map(|dir| dir.join("opencode").join("opencode.json"))
                .into_iter()
                .chain([cwd.join("opencode.json")])
                .collect(),
            roots: user
                .iter()
                .rev()
                .chain(project.iter().rev())
                .cloned()
                .collect(),
            plugins: Vec::new(),
            added: Vec::new(),
            bundled: None,
            bundled_off: false,
        }
    }

    /// The same roots, with `.tmrw`, `.agents` and `.claude` of `folder`, the folder of the group
    /// of the project, between the user's and the project's: the project wins over the group.
    pub fn with_group(mut self, folder: &Path) -> Self {
        let group = [".claude", ".agents", ".tmrw"].map(|name| folder.join(name));
        if self.roots.len() >= 3 && !self.roots.iter().any(|root| group.contains(root)) {
            let at = self.roots.len() - 3;
            self.roots.splice(at..at, group);
        }
        self
    }

    /// The same roots, with the bundled skills of `dir` ([`bundled::materialize`]).
    pub fn with_bundled(self, dir: PathBuf) -> Self {
        Self {
            bundled: Some(dir),
            ..self
        }
    }

    /// The same roots, the bundled skills turned off by the settings or the variable.
    pub fn without_bundled(self) -> Self {
        Self {
            bundled: None,
            bundled_off: true,
            ..self
        }
    }

    /// No directory at all: the built-in agents, and what [`Self::with_added`] and
    /// [`Self::with_plugins`] name (`--bare`).
    pub fn none() -> Self {
        Self {
            roots: Vec::new(),
            plugins: Vec::new(),
            added: Vec::new(),
            bundled: None,
            bundled_off: false,
            opencode: Vec::new(),
        }
    }

    /// The same roots, with the skills of `dirs`, the directories of `--add-dir`: Claude Code
    /// reads their `.claude/skills` only, and keeps the first skill of a name, so that one of them
    /// never replaces a skill or a command of the user, the project or another earlier directory.
    pub fn with_added(self, dirs: &[PathBuf]) -> Self {
        Self {
            added: dirs
                .iter()
                .rev()
                .map(|dir| dir.join(".claude").join("skills"))
                .collect(),
            ..self
        }
    }

    /// Adds the skills of `dir`, a directory added after the start: stored first, as the last
    /// directory of [`Self::with_added`] is, so that a skill of an earlier directory keeps its
    /// name.
    pub fn add(&mut self, dir: &Path) {
        self.added.insert(0, dir.join(".claude").join("skills"));
    }

    /// The same roots, with the skills, commands and agents of `plugins`.
    pub fn with_plugins(self, plugins: Vec<PluginParts>) -> Self {
        Self { plugins, ..self }
    }

    /// Replaces the plugins, as a reload of them found them.
    pub fn set_plugins(&mut self, plugins: Vec<PluginParts>) {
        self.plugins = plugins;
    }

    /// The names of the plugins, in order.
    pub fn plugin_names(&self) -> Vec<String> {
        self.plugins
            .iter()
            .map(|part| part.name().to_owned())
            .collect()
    }

    pub(crate) fn plugins(&self) -> &[PluginParts] {
        &self.plugins
    }

    /// The `kind` folder (`skills`, `agents`) of each root, the least specific first.
    pub(crate) fn dirs(&self, kind: &str) -> impl Iterator<Item = PathBuf> + '_ {
        let kind = kind.to_owned();
        self.roots.iter().map(move |root| root.join(&kind))
    }
}

/// The skills and commands of a session, by name. Cheap to clone: the tools of each conversation
/// share one list, and what joins it later.
#[derive(Debug, Clone, Default)]
pub struct Skills {
    /// Sorted by name: the listing is part of the tool description, the same from run to run.
    defs: Arc<Vec<SkillDef>>,
    /// What the listing keeps of each description, and the characters it may take in all.
    limits: ListingLimits,
    /// The skills that join the session as it touches files: none join the empty list of
    /// `--disable-slash-commands`.
    later: Option<Arc<RwLock<arrivals::Later>>>,
    /// How the settings show each skill (`skillOverrides`).
    overrides: Arc<SkillOverrides>,
    /// The bundled skills were turned off.
    bundled_off: bool,
}

impl Skills {
    /// The skills and commands of each root. One that a more specific root holds replaces the
    /// other of the same name, and a skill replaces a command of its name, as in Claude Code.
    pub fn load(roots: &ExtensionRoots) -> Self {
        let added = roots.added.iter().flat_map(|dir| read_skills(dir));
        let opencode = roots.opencode.iter().flat_map(|file| read_opencode(file));
        let commands = roots.dirs("commands").flat_map(|dir| read_commands(&dir));
        let skills = roots.dirs("skills").flat_map(|dir| read_skills(&dir));
        let plugins = roots.plugins().iter().flat_map(plugin::read);
        let bundled = roots.bundled.iter().flat_map(|dir| {
            read_skills(dir).into_iter().map(|def| SkillDef {
                bundled: true,
                ..def
            })
        });
        Self {
            bundled_off: roots.bundled_off,
            ..Self::from_defs(
                bundled
                    .chain(added)
                    .chain(opencode)
                    .chain(commands)
                    .chain(skills)
                    .chain(plugins)
                    .collect(),
            )
        }
    }

    /// Why the model may not load `name`, a bundled skill the settings or the variable turned
    /// off, in Claude Code's words; `None` for any other name.
    pub fn bundled_refusal(&self, name: &str) -> Option<String> {
        (self.bundled_off && bundled::is_bundled(name)).then(|| {
            format!(
                "Skill {name} is disabled for model invocation {}",
                bundled::KILL_SWITCH
            )
        })
    }

    /// `defs` in the order in which a later one replaces an earlier one of the same name.
    pub fn from_defs(defs: Vec<SkillDef>) -> Self {
        let mut kept = Vec::<SkillDef>::new();
        for def in defs {
            match kept.iter_mut().find(|known| known.name == def.name) {
                Some(known) => *known = def,
                None => kept.push(def),
            }
        }
        kept.sort_by(|a, b| a.name.cmp(&b.name));
        Self {
            defs: Arc::new(kept),
            later: Some(Arc::default()),
            overrides: Arc::default(),
            limits: ListingLimits::default(),
            bundled_off: false,
        }
    }

    fn later(&self) -> Option<RwLockReadGuard<'_, arrivals::Later>> {
        let later = self.later.as_ref()?;
        Some(
            later
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    }

    fn later_mut(&self) -> Option<RwLockWriteGuard<'_, arrivals::Later>> {
        let later = self.later.as_ref()?;
        Some(
            later
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    }

    /// Shows the skill `name` as `visibility` for the rest of the session, as the `/skills`
    /// dialog saves it.
    pub fn set_visibility(&self, name: &str, visibility: Visibility) {
        self.overrides.set(name, visibility);
    }

    /// The same skills, listed within `limits` (`skillListingMaxDescChars`,
    /// `skillListingBudgetFraction`).
    pub fn with_listing_limits(self, limits: ListingLimits) -> Self {
        Self { limits, ..self }
    }

    /// The same skills, shown as the `skillOverrides` of the settings say.
    pub fn with_overrides(self, overrides: SkillOverrides) -> Self {
        Self {
            overrides: Arc::new(overrides),
            ..self
        }
    }

    /// How the settings show `def`.
    pub fn visibility(&self, def: &SkillDef) -> Visibility {
        self.overrides.of(def)
    }

    /// The skills and commands the session started with, those that wait for a file included.
    pub fn iter(&self) -> impl Iterator<Item = &SkillDef> {
        self.defs.iter()
    }

    /// Those the session started with that are available from the start: the listing of the
    /// `Skill` tool and of the `system/init` line.
    pub(crate) fn at_start(&self) -> impl Iterator<Item = &SkillDef> {
        self.defs.iter().filter(|def| !def.is_conditional())
    }

    /// The listing of the `Skill` tool: those available from the start the model may load.
    pub(crate) fn listing(&self) -> String {
        let lines = self
            .at_start()
            .filter_map(|def| self.overrides.line(def))
            .collect::<Vec<_>>();
        self.limits.fit(lines)
    }

    /// The definition named `name`, or that answers to it, when it is available.
    pub fn find(&self, name: &str) -> Option<SkillDef> {
        let later = self.later();
        let available = |def: &&SkillDef| {
            !def.is_conditional() || later.as_ref().is_some_and(|l| l.is_activated(&def.name))
        };
        let defs = later
            .as_ref()
            .map_or(self.defs.as_slice(), |later| later.current(&self.defs));
        let found = || later.iter().flat_map(|later| later.found());
        let all = || defs.iter().filter(available).chain(found());
        all()
            .find(|def| def.name == name)
            .or_else(|| all().find(|def| def.answers_to(name)))
            .cloned()
    }

    /// What touching `file` brings, `cwd` being the working directory: the skills whose `paths`
    /// match it, and those of the folders between it and `cwd`. Each arrives once.
    pub fn touched(&self, file: &Path, cwd: &Path) -> Arrived {
        self.later_mut()
            .map(|mut later| later.touch(&self.defs, file, cwd))
            .unwrap_or_default()
            .shown_with(self.overrides.clone())
    }

    /// Takes `fresh`, the skills and commands read again from disk, in place of the current
    /// ones (`/reload-skills`). The listing of the `Skill` tool stays: the skills added are told
    /// to the model in a reminder ([`Skills::untold`]).
    pub fn reload(&self, fresh: Skills) -> Option<Reloaded> {
        let mut later = self.later_mut()?;
        Some(later.reload(&self.defs, fresh.defs.to_vec()))
    }

    /// The skills the MCP server `server` serves, named `server:skill` and without hooks, in
    /// place of those it served before. The model hears of the new ones in a reminder
    /// ([`Skills::untold`]).
    pub fn serve(&self, server: &str, defs: Vec<SkillDef>) {
        if let Some(mut later) = self.later_mut() {
            later.serve(
                server,
                defs.into_iter().map(|def| def.scoped(server)).collect(),
            );
        }
    }

    /// The listing of the skills a reload added that the model was not told of yet.
    pub fn untold(&self) -> Option<String> {
        let untold = self.later_mut()?.untold();
        let lines = untold
            .iter()
            .filter_map(|def| self.overrides.line(def))
            .collect::<Vec<_>>();
        (!lines.is_empty()).then(|| format!("{}\n{}", arrivals::ALSO_AVAILABLE, lines.join("\n")))
    }

    /// Every skill and command the session has now, with how the settings show it: `/skills`.
    pub fn now(&self) -> Vec<(SkillDef, Visibility)> {
        let later = self.later();
        let defs = later
            .as_ref()
            .map_or(self.defs.as_slice(), |later| later.current(&self.defs));
        let available = |def: &&SkillDef| {
            !def.is_conditional() || later.as_ref().is_some_and(|l| l.is_activated(&def.name))
        };
        defs.iter()
            .filter(available)
            .chain(later.iter().flat_map(|later| later.found()))
            .map(|def| (def.clone(), self.overrides.of(def)))
            .collect()
    }

    /// Its line in the listing of the `Skill` tool, if the model sees it.
    pub fn listing_line_of(&self, def: &SkillDef) -> Option<String> {
        self.overrides.line(def)
    }

    /// Takes again the skills that a past `notice` of the conversation made available
    /// (`--continue`, `--resume`).
    pub fn recall(&self, notice: &str, cwd: &Path) {
        if let Some(mut later) = self.later_mut() {
            later.recall(notice, cwd);
        }
    }

    /// Whether the session offers the [`Skill`] tool: always, as Claude Code 2.1.330 does, even
    /// without a skill at the start, since those of a subfolder may join later; never once
    /// `--disable-slash-commands` turned them off.
    pub fn offers_tool(&self) -> bool {
        self.later.is_some()
    }

    /// The `skills` of the `system/init` line: the skills the user may invoke.
    pub fn skill_names(&self) -> Vec<String> {
        self.user_names(|def| def.form == Form::Skill)
    }

    /// The `slash_commands` of the `system/init` line: the skills and commands the user may
    /// invoke.
    pub fn command_names(&self) -> Vec<String> {
        self.user_names(|_| true)
    }

    fn user_names(&self, keep: impl Fn(&SkillDef) -> bool) -> Vec<String> {
        self.at_start()
            .filter(|def| def.user_invocable && self.visibility(def).for_user() && keep(def))
            .map(|def| def.name.clone())
            .collect()
    }

    /// The names of those the model loads only once a person, or a rule, approves.
    pub fn gated(&self) -> Vec<String> {
        self.defs
            .iter()
            .filter(|def| def.needs_approval())
            .map(|def| def.name.clone())
            .collect()
    }

    /// Takes out of the frontmatter hooks of the definitions whose file lies under `dir` those
    /// `sift` takes, and gives the files it took some from.
    pub fn hold_back_hooks(
        &mut self,
        dir: &Path,
        sift: &dyn Fn(&mut Value) -> bool,
    ) -> Vec<PathBuf> {
        Arc::make_mut(&mut self.defs)
            .iter_mut()
            .filter_map(|def| def.hold_back_hooks(dir, sift))
            .collect()
    }
}

/// `paths` as Claude Code keeps them: a trailing `/**` dropped, and none at all when they all
/// match everything.
fn conditional_paths(paths: Vec<String>) -> Vec<String> {
    let paths = paths
        .into_iter()
        .map(|path| path.strip_suffix("/**").map(str::to_owned).unwrap_or(path))
        .filter(|path| !path.is_empty())
        .collect::<Vec<_>>();
    match paths.iter().all(|path| path == "**") {
        true => Vec::new(),
        false => paths,
    }
}

fn read_skills(root: &Path) -> Vec<SkillDef> {
    sorted_entries(root)
        .into_iter()
        .filter_map(|dir| {
            let file = dir.join("SKILL.md");
            let text = std::fs::read_to_string(&file).ok()?;
            let folder = dir.file_name()?.to_string_lossy().into_owned();
            Some(SkillDef::parse(&text, &folder, file, Form::Skill))
        })
        .collect()
}

/// The `.md` files of `root` and of its subfolders, named by their path: `a/b.md` is `a:b`.
/// The `command` entries of an `opencode.json` (`template`, `description`, `model`) as commands.
fn read_opencode(file: &Path) -> Vec<SkillDef> {
    let Some(config) = std::fs::read_to_string(file)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
    else {
        return Vec::new();
    };
    let Some(entries) = config.get("command").and_then(Value::as_object) else {
        return Vec::new();
    };
    entries
        .iter()
        .filter_map(|(name, entry)| {
            let template = entry.get("template")?.as_str()?;
            let mut header = String::new();
            for (key, field) in [("description", "description"), ("model", "model")] {
                if let Some(value) = entry.get(field).and_then(Value::as_str) {
                    header.push_str(&format!("{key}: {}\n", Value::from(value)));
                }
            }
            let text = format!("---\n{header}---\n{template}");
            let mut def = SkillDef::parse(&text, name, file.to_path_buf(), Form::Command);
            def.template = Some(template.to_owned());
            Some(def)
        })
        .collect()
}

fn read_commands(root: &Path) -> Vec<SkillDef> {
    let mut found = Vec::new();
    collect_commands(root, "", &mut found);
    found
}

fn collect_commands(dir: &Path, namespace: &str, found: &mut Vec<SkillDef>) {
    for path in sorted_entries(dir) {
        let Some(stem) = path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
        else {
            continue;
        };
        if stem.starts_with('.') {
            continue;
        }
        let name = format!("{namespace}{stem}");
        if path.is_dir() {
            collect_commands(&path, &format!("{name}:"), found);
        } else if path.extension().is_some_and(|ext| ext == "md")
            && let Ok(text) = std::fs::read_to_string(&path)
        {
            found.push(SkillDef::parse(&text, &name, path, Form::Command));
        }
    }
}

fn sorted_entries(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect::<Vec<_>>();
    paths.sort();
    paths
}

/// A list written as a string: separated by commas or spaces, outside parentheses
/// (`Bash(git add:*) Read`).
fn words(text: &str) -> Vec<String> {
    split_top_level(text)
        .iter()
        .flat_map(|part| {
            let mut words = vec![String::new()];
            let mut depth = 0usize;
            for ch in part.chars() {
                match ch {
                    '(' => depth += 1,
                    ')' => depth = depth.saturating_sub(1),
                    ch if ch.is_whitespace() && depth == 0 => {
                        words.push(String::new());
                        continue;
                    }
                    _ => {}
                }
                words.last_mut().expect("never empty").push(ch);
            }
            words
        })
        .filter(|word| !word.is_empty())
        .collect()
}

/// The frontmatter lines and the body, as it is in the file. A file whose first line is not
/// `---` is all body.
fn split(text: &str) -> (Vec<&str>, &str) {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut rest = text;
    if next_line(&mut rest).map(str::trim_end) != Some("---") {
        return (Vec::new(), text);
    }
    let mut header = Vec::new();
    while let Some(line) = next_line(&mut rest) {
        if line.trim_end() == "---" {
            return (header, rest);
        }
        header.push(line);
    }
    // Never closed: Claude Code treats the file as content.
    (Vec::new(), text)
}

/// The next line of `rest`, without its end, and `rest` moved past it.
fn next_line<'a>(rest: &mut &'a str) -> Option<&'a str> {
    if rest.is_empty() {
        return None;
    }
    let (line, after) = rest.split_once('\n').unwrap_or((rest, ""));
    *rest = after;
    Some(line.strip_suffix('\r').unwrap_or(line))
}

#[cfg(test)]
mod tests;
