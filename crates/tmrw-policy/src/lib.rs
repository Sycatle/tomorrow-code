//! Claude Code permissions, evaluated the way `claude -p` does (ADR 0005, 0010): `allow`, `ask`
//! and `deny` rules from the user, project and local settings and from the command line, a
//! permission mode, and Bash commands split into the commands they run.
//!
//! A call is refused if any deny rule hits it, then asked about if any ask rule does, then
//! allowed if a rule or the mode allows every part of it. A Bash command has one part per command
//! it runs (`&&`, `||`, `;`, `|`, `&`, newlines, `$()`, backticks, subshells, loop bodies) and one
//! per file it redirects to.
//!
//! A rule that cannot be evaluated is never lenient: a deny or ask rule covers the whole tool,
//! an allow rule covers nothing.

mod bash;
mod boundary;
mod confinement;
mod decision;
mod execrules;
mod inbound;
mod irreversible;
mod matching;
mod mode;
mod network;
mod path;
mod readonly;
mod rule;
mod sandbox;
mod secret_path;
mod secret_text;
mod settings;
mod tool;
mod tracker;
mod units;
mod web;
mod wildcard;
mod workspace;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde_json::Value;

pub use confinement::{Confinement, SandboxPolicy};
pub use decision::{Ask, AskKind, Decision, Deny, DenyCause};
pub use execrules::{ExecRules, PrefixRule, RuleDecision};
pub use inbound::{InboundPolicy, Verdict};
pub use irreversible::{Category, Caution};
pub use matching::RulePaths;
pub use mode::Mode;
pub use network::NetworkPolicy;
pub use rule::{Behavior, Source, split_entries};
pub use sandbox::{FilesystemRules, TlsTermination};
pub use secret_text::{MASK, SecretScanner};
pub use settings::{SettingLayers, SettingsFile, SettingsFiles};
pub use tracker::{TrackerWrite, tracker_write};

use boundary::{Boundary, Held, Outside};
use matching::RuleSet;
use readonly::Reach;
use rule::Rule;
use settings::Settings;
use units::{Access, Cutter, Subject};
use workspace::{Workspace, Writable};

/// Past this many entries, a directory a pattern lists is not looked through: the command asks.
const MAX_PATTERN_ENTRIES: usize = 4096;

/// Start of the `tool_result` of a call the policy refused: the hosts recognize a refusal by it.
pub const DENIED_PREFIX: &str = "Permission denied:";

/// A rule in force, as `/permissions` shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedRule {
    pub behavior: Behavior,
    pub text: String,
    /// Its settings file, or the label of its source.
    pub origin: String,
}

#[derive(Debug, Clone)]
pub struct Policy {
    mode: Mode,
    workspace: Workspace,
    rules: RuleSet,
    sandbox: SandboxPolicy,
    /// A settings file that cannot be read or parsed: nothing runs rather than run unguarded.
    broken: Option<String>,
    /// Files no call may change, whatever the mode or the rules: the environment file the
    /// shell sources before each command (`CLAUDE_ENV_FILE`).
    sealed: Vec<PathBuf>,
    /// The plan file of each session, by session id: that session reads and writes it with no
    /// question, in every mode.
    plan_files: HashMap<String, PathBuf>,
    /// The workspace of each session that entered a git worktree, by session id.
    worktrees: HashMap<String, Workspace>,
    /// The auto memory folder of the project.
    memory: Option<MemoryFolder>,
    /// The skills whose frontmatter grants tools or adds hooks: the model loads one only once a
    /// rule allows it, or a person does, as in Claude Code.
    gated_skills: HashSet<String>,
    /// `permissions.defaultMode` of the most specific settings that set one, and their source.
    default_mode: Option<(Source, &'static str)>,
    /// `blockWritesOutsideWorkingDirectories` and `blockReadsOutsideWorkingDirectories`.
    boundary: Boundary,
    /// The rules of the settings left out, each as `` permission rule `rule` is ignored: why ``.
    ignored_rules: Vec<String>,
    /// The `boundary` rules: the defaults, then those of every settings file, which only add.
    frontier: RuleSet,
    /// The `.rules` files of Codex's execpolicy.
    exec_rules: ExecRules,
}

/// What a person always decides, whatever the level of autonomy (web spec, « Toujours à
/// l'humain »): a merge into `main` and a new dependency. `push --force` is a category of the
/// irreversible itself.
const BOUNDARY_DEFAULTS: [&str; 12] = [
    "Bash(gh pr merge *)",
    "Bash(cargo add *)",
    "Bash(npm install *)",
    "Bash(npm i *)",
    "Bash(npm add *)",
    "Bash(pnpm add *)",
    "Bash(yarn add *)",
    "Bash(bun add *)",
    "Bash(pip install *)",
    "Bash(uv add *)",
    "Bash(poetry add *)",
    "Bash(go get *)",
];

/// The rules the skills invoked in a turn add to the policy until the next prompt: their
/// `allowed-tools` allow what the mode alone would ask, their `disallowed-tools` deny. A deny or
/// ask rule of the settings still wins over the first, as in Claude Code.
#[derive(Debug, Clone, Default)]
pub struct TurnRules(RuleSet);

/// Where a refusal says the rules of [`TurnRules`] come from.
const TURN_RULES: &str = "the skill invoked in this turn";

impl TurnRules {
    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// The auto memory folder, as named and with its symbolic links resolved: a call reaches a note
/// only when both agree.
#[derive(Debug, Clone)]
struct MemoryFolder {
    named: PathBuf,
    resolved: PathBuf,
}

impl MemoryFolder {
    fn new(dir: &Path) -> Self {
        Self {
            named: dir.to_path_buf(),
            resolved: path::resolve(dir),
        }
    }

    /// Whether `requested`, which leads to `resolved`, is a note of the folder.
    fn holds(&self, requested: &Path, resolved: &Path) -> bool {
        requested.starts_with(&self.named)
            && requested != self.named
            && resolved.starts_with(&self.resolved)
    }
}

impl Policy {
    pub fn new(mode: Mode, cwd: &Path, home: Option<&Path>) -> Self {
        Self {
            mode,
            workspace: Workspace::new(cwd, home),
            rules: RuleSet::default(),
            sandbox: SandboxPolicy::default(),
            broken: None,
            sealed: Vec::new(),
            plan_files: HashMap::new(),
            worktrees: HashMap::new(),
            memory: None,
            gated_skills: HashSet::new(),
            default_mode: None,
            boundary: Boundary::default(),
            ignored_rules: Vec::new(),
            frontier: Self::default_frontier(cwd),
            exec_rules: ExecRules::default(),
        }
    }

    fn default_frontier(cwd: &Path) -> RuleSet {
        let mut rules = RuleSet::default();
        rules.extend(
            BOUNDARY_DEFAULTS.into_iter().filter_map(|text| {
                Rule::parse(Behavior::Ask, Source::User, cwd.to_path_buf(), text)
            }),
        );
        rules
    }

    /// Adds the rules of the `.rules` files `files`. A file that cannot be used blocks every
    /// call, since its forbidden rules cannot be known.
    pub fn load_exec_rules(&mut self, files: &[PathBuf]) {
        for file in files {
            if let Err(error) = self.exec_rules.read(file) {
                self.broken = Some(error);
            }
        }
    }

    /// The rules of the `.rules` files read, as `tmrw policy check` evaluates them.
    pub fn exec_rules(&self) -> &ExecRules {
        &self.exec_rules
    }

    /// The `boundary` rules in force, the defaults first.
    pub fn boundary_rules(&self) -> Vec<String> {
        self.frontier.iter().map(|rule| rule.text.clone()).collect()
    }

    /// The skills `names` need approval before the model loads them.
    pub fn gate_skills(&mut self, names: impl IntoIterator<Item = String>) {
        self.gated_skills.extend(names);
    }

    /// The reason a call of `Skill` needs approval, when it loads a gated skill.
    fn gated_skill(&self, tool: &str, input: &Value) -> Option<String> {
        if tool::ToolKind::of(tool) != tool::ToolKind::Skill {
            return None;
        }
        let name = input.get("skill").and_then(Value::as_str)?;
        let name = name.trim().trim_start_matches('/');
        self.gated_skills.contains(name).then(|| {
            format!(
                "Execute skill: {name}. The user can add the allow rule Skill({name}) to \
                 .claude/settings.local.json to let it run without asking"
            )
        })
    }

    /// No call may change `file` from now on, not even in `bypassPermissions`: a refusal, not a
    /// question. `file` is made absolute against the working directory.
    pub fn seal(&mut self, file: &Path) {
        let file = self.workspace.absolute(&file.to_string_lossy());
        let resolved = path::resolve(&file);
        for sealed in [file, resolved] {
            if !self.sealed.contains(&sealed) {
                self.sealed.push(sealed);
            }
        }
    }

    /// The calls of `session` work in the git worktree `worktree` (absolute, free of symbolic
    /// links) from now on: it is their working directory, in place of the one the session was
    /// launched in, and its own protected paths hold in it. The rules stay those of the launch.
    pub fn enter_worktree(&mut self, session: &str, worktree: &Path) {
        let workspace = self.workspace.in_worktree(worktree);
        self.worktrees.insert(session.to_owned(), workspace);
    }

    /// The calls of `session` are back in the directory the session was launched in.
    pub fn leave_worktree(&mut self, session: &str) {
        self.worktrees.remove(session);
    }

    /// Lets the calls of `session` read and write `file`, its plan file, with no question in any
    /// mode, as Claude Code lets the model keep its plan there in plan mode. A deny or ask rule
    /// still applies. `file` must be absolute and free of symbolic links: a call reaches it only
    /// by that exact path (see [`Self::check_for`]).
    pub fn open_plan_file(&mut self, session: &str, file: &Path) {
        self.plan_files
            .insert(session.to_owned(), file.to_path_buf());
    }

    /// Whether `unit` of a call whose input is `input` is the plan file `plan`: the tool names it
    /// by its exact path, with no `.`, `..` or relative part, and no symbolic link leads
    /// elsewhere.
    fn is_plan_file(unit: &units::Unit, input: &Value, plan: Option<&Path>) -> bool {
        let Some(plan) = plan else {
            return false;
        };
        let raw = ["file_path", "notebook_path"]
            .into_iter()
            .find_map(|field| input.get(field).and_then(Value::as_str));
        // A link in its place, dangling or not, leads elsewhere.
        matches!(&unit.subject, Subject::Path { requested, resolved, .. }
            if requested == plan
                && resolved == requested
                && raw == plan.to_str()
                && !requested.is_symlink())
    }

    /// Lets the file tools read and write the notes of `dir`, the auto memory folder of the
    /// project, with no question in any mode, as Claude Code lets the model keep its memory there.
    /// A deny or ask rule still applies, and a call reaches a note only by its exact path, with no
    /// `.`, `..` or symbolic link on the way.
    pub fn open_memory_directory(&mut self, dir: &Path) {
        self.memory = Some(MemoryFolder::new(dir));
    }

    /// Whether `unit` of a call whose input is `input` is a note of the memory folder.
    fn is_memory_file(&self, unit: &units::Unit, input: &Value) -> bool {
        let Some(folder) = &self.memory else {
            return false;
        };
        let raw = ["file_path", "notebook_path"]
            .into_iter()
            .find_map(|field| input.get(field).and_then(Value::as_str));
        matches!(&unit.subject, Subject::Path { requested, resolved, .. }
            if folder.holds(requested, resolved)
                && raw == requested.to_str()
                && !requested.is_symlink())
    }

    /// The mode the settings start a session in (`permissions.defaultMode`), by Claude Code's
    /// name for it: the most specific file that names one wins. A project's files never start
    /// it in `auto` nor in `bypassPermissions`.
    pub fn default_mode(&self) -> Option<&'static str> {
        self.default_mode.map(|(_, mode)| mode)
    }

    /// Changes what a call may do when no rule decides, from the next check on.
    pub fn set_mode(&mut self, mode: Mode) {
        self.mode = mode;
    }

    /// The root of the project, where its settings files are read from and written to: the git
    /// repository that holds the working directory, else the working directory.
    pub fn project_root(&self) -> &Path {
        self.workspace.root()
    }

    /// Whether `path` is one of the protected paths (settings, hooks, `.env` files...) or lies
    /// under one, as named or through its symbolic links.
    pub fn protects(&self, path: &Path) -> bool {
        let requested = self.workspace.absolute(&path.to_string_lossy());
        let resolved = path::resolve(&requested);
        self.workspace.is_protected(&requested, &resolved)
    }

    pub fn add_directory(&mut self, directory: &Path) {
        self.workspace.add_directory(directory, Writable::Yes);
    }

    /// Adds a directory of `--add-dir`. One that does not exist, or that the working directories
    /// hold already, is left out; a file is refused with the warning of Claude Code.
    pub fn add_cli_directory(&mut self, directory: &Path) -> Result<(), String> {
        self.workspace.add_cli_directory(directory)
    }

    /// The working directories beside the working directory, in the order they came: those of
    /// `permissions.additionalDirectories`, then those of `--add-dir`.
    pub fn additional_directories(&self) -> &[PathBuf] {
        self.workspace.added()
    }

    /// Lets `Read`, `Grep` and `Glob` open files under `directory` with no approval. A deny rule
    /// still applies.
    pub fn add_read_directory(&mut self, directory: &Path) {
        self.workspace.add_read_directory(directory);
    }

    /// Whether `text` is one permission rule, `Tool` or `Tool(content)`, as a settings file
    /// takes it.
    pub fn is_rule(text: &str) -> bool {
        let entries = split_entries(text);
        entries.len() == 1
            && Rule::parse(
                Behavior::Allow,
                Source::Cli,
                PathBuf::from("/"),
                &entries[0],
            )
            .is_some_and(|rule| rule.well_formed())
    }

    /// The rules in force, in the order they were read, each with where it comes from: its
    /// settings file, else the label of its source (`the command line` for the session's own).
    pub fn listed_rules(&self) -> Vec<ListedRule> {
        self.rules
            .iter()
            .map(|rule| ListedRule {
                behavior: rule.behavior,
                text: rule.text.clone(),
                origin: rule.file.as_ref().map_or_else(
                    || rule.source.label().to_owned(),
                    |file| file.display().to_string(),
                ),
            })
            .collect()
    }

    /// Drops the rules of `behavior` written `text` for the rest of the session; how many.
    pub fn remove_rule(&mut self, behavior: Behavior, text: &str) -> usize {
        self.rules.remove(behavior, text.trim())
    }

    /// Whether `text` is a rule only the user's settings may hold: an allow rule that opens a
    /// host. A repository's settings, the local ones included, leave it out.
    pub fn opens_hosts(text: &str) -> bool {
        Rule::parse(Behavior::Allow, Source::Cli, PathBuf::from("/"), text)
            .is_some_and(|rule| rule.opens_hosts())
    }

    /// The rules of the settings files that were left out, each as `` permission rule `rule` is
    /// ignored: why ``, for whoever starts the session to tell.
    pub fn ignored_rules(&self) -> &[String] {
        &self.ignored_rules
    }

    /// What the rules in force may do that their author did not mean, one warning each with the
    /// settings file that holds the rule, for whoever starts the session to tell, as Claude Code
    /// does: an allow rule of `Bash` with a wildcard before the subcommand.
    pub fn rule_warnings(&self) -> Vec<String> {
        self.rules.warnings()
    }

    /// Adds command line rules, e.g. the values of `--allowedTools`: each value may hold several
    /// rules separated by commas or spaces outside parentheses.
    pub fn add_rules(&mut self, behavior: Behavior, values: &[String]) {
        let cwd = self.workspace.cwd();
        let rules = values
            .iter()
            .flat_map(|value| split_entries(value))
            .filter_map(|text| Rule::parse(behavior, Source::Cli, cwd.to_path_buf(), &text))
            .collect::<Vec<_>>();
        self.rules.extend(rules);
    }

    /// Reads `permissions` and `sandbox` from the content of a settings file. `anchor` is what a
    /// leading `/` in a path rule is relative to: the project directory, or `~/.claude` for the
    /// user settings. A file that cannot be used changes nothing.
    pub fn add_settings(
        &mut self,
        source: Source,
        anchor: &Path,
        json: &str,
    ) -> Result<(), String> {
        self.add_settings_of(source, anchor, None, json)
    }

    /// [`Self::add_settings`] for the content of `file`, which its deny rules name in a refusal.
    fn add_settings_of(
        &mut self,
        source: Source,
        anchor: &Path,
        file: Option<&Path>,
        json: &str,
    ) -> Result<(), String> {
        let settings = Settings::parse(
            source,
            anchor,
            file,
            self.workspace.home(),
            self.sandbox.settings(),
            json,
        )?;
        if let Some(sandbox) = settings.sandbox {
            self.sandbox.replace_settings(sandbox);
        }
        self.rules.extend(settings.rules);
        self.ignored_rules.extend(settings.ignored);
        self.boundary.join(settings.boundary);
        self.frontier.extend(settings.frontier);
        // The files are not read from the least specific to the most (`~/.config/tmrw` comes
        // last): the source decides.
        if let Some(mode) = settings.default_mode
            && self
                .default_mode
                .is_none_or(|(set_by, _)| source.specificity() >= set_by.specificity())
        {
            self.default_mode = Some((source, mode));
        }
        // A repository's directory is one for the file tools: only the user opens the sandbox.
        let writable = match source.loosens_sandbox() {
            true => Writable::Yes,
            false => Writable::No,
        };
        for directory in settings.directories {
            self.workspace.add_directory(&directory, writable);
        }
        Ok(())
    }

    /// Reads the three settings files of Claude Code: `settings.json` in `config_dir`
    /// (`~/.claude`), then `.claude/settings.json` and `.claude/settings.local.json` of the
    /// project root (the git repository, else the working directory), and `.tmrw/tmrw.jsonc` and `.tmrw/tmrw.local.jsonc` of tmrw. A missing
    /// file is skipped; an unreadable or invalid one blocks every call, since its deny rules
    /// cannot be known.
    pub fn load_settings(&mut self, config_dir: &Path) {
        let found = SettingsFiles::read(self.workspace.root(), config_dir);
        self.load_settings_files(config_dir, found);
    }

    /// [`Self::load_settings`] with the files already read from `config_dir` and the project
    /// root, which the caller may have sifted.
    pub fn load_settings_files(&mut self, config_dir: &Path, found: SettingsFiles) {
        self.workspace.protect(config_dir);
        self.apply(found);
    }

    /// Reads the `permissions` and `sandbox` of `tmrw.jsonc` in `tmrw_dir` (`~/.config/tmrw`) as
    /// user settings, like the `settings.json` of `~/.claude`. A missing file is skipped; an
    /// unreadable or invalid one blocks every call, as the other settings files do.
    pub fn load_user_settings(&mut self, tmrw_dir: &Path) {
        self.workspace.protect(tmrw_dir);
        self.apply(SettingsFiles::read_user_tmrw(tmrw_dir));
    }

    fn apply(&mut self, found: SettingsFiles) {
        if let Some(unreadable) = found.unreadable {
            self.broken = Some(unreadable);
        }
        for file in found.files {
            if let Err(error) =
                self.add_settings_of(file.source, &file.anchor, Some(&file.path), &file.json)
            {
                self.broken = Some(format!("cannot use {}: {error}", file.path.display()));
            }
        }
    }

    /// The sandbox settings, and whether it can run.
    pub fn sandbox(&self) -> &SandboxPolicy {
        &self.sandbox
    }

    /// Tells the policy whether the sandbox can run here. Until then, Bash is not sandboxed.
    pub fn set_sandbox_available(&mut self, available: bool) {
        self.sandbox.set_available(available);
    }

    /// The sandbox is on and works: Bash commands run in it unless they are excluded or escape.
    pub fn sandbox_active(&self) -> bool {
        self.sandbox.active()
    }

    /// The working directory and the added directories.
    pub fn working_directories(&self) -> &[PathBuf] {
        self.workspace.working_directories()
    }

    /// The directories commands in the sandbox may write to besides the temporary ones: the
    /// working directories, but those a repository's settings add.
    pub fn sandbox_write_roots(&self) -> &[PathBuf] {
        self.workspace.write_roots()
    }

    /// Whether a Bash call runs in the sandbox. A call that sets `dangerouslyDisableSandbox`
    /// leaves it only if the settings let it; `check` then asks for `sandbox_escape`.
    pub fn bash_run(&self, input: &Value) -> Confinement {
        let parsed = input
            .get("command")
            .and_then(Value::as_str)
            .and_then(bash::parse);
        self.sandbox.bash_run(input, parsed.as_ref())
    }

    /// What a sandboxed command may do on the network, as the policy stands now: rules added
    /// later are not part of it.
    pub fn network_policy(&self) -> NetworkPolicy {
        NetworkPolicy::new(self.mode, self.sandbox.settings(), &self.rules)
    }

    /// The domains `WebSearch` must leave out of its results.
    pub fn blocked_search_domains(&self) -> Vec<String> {
        self.network_policy().blocked_search_domains()
    }

    /// Whether the allow rules `rules` allow every part of the call by themselves: a command
    /// with one part they do not name is not allowed.
    pub fn allowed_by(&self, rules: &[String], tool: &str, input: &Value) -> bool {
        let anchor = self.workspace.cwd().to_path_buf();
        let mut set = RuleSet::default();
        set.extend(
            rules
                .iter()
                .filter_map(|rule| Rule::parse(Behavior::Allow, Source::Cli, anchor.clone(), rule)),
        );
        let call = Cutter::new(&self.workspace).cut(tool, input);
        !call.units.is_empty()
            && call
                .units
                .iter()
                .all(|unit| set.allowed_by_rule(unit, input, &self.workspace))
    }

    /// Whether the permission rule `rule` covers a part of the call: the `if` field of a hook. It
    /// matches as a deny rule does, so a part it cannot evaluate counts, and a Bash command is
    /// covered when any of its commands is. A rule that does not parse covers nothing.
    pub fn covers(&self, rule: &str, tool: &str, input: &Value) -> bool {
        let anchor = self.workspace.cwd().to_path_buf();
        let Some(rule) = Rule::parse(Behavior::Deny, Source::Cli, anchor, rule) else {
            return false;
        };
        let mut rules = RuleSet::default();
        rules.extend([rule]);
        let call = Cutter::new(&self.workspace).cut(tool, input);
        call.units.iter().any(|unit| {
            rules
                .hit(Behavior::Deny, unit, input, &self.workspace)
                .is_some()
        })
    }

    /// The rules of `allowed` and `disallowed`, the `allowed-tools` and `disallowed-tools` of the
    /// skills invoked in a turn, for [`Self::check_turn`].
    pub fn turn_rules(&self, allowed: &[String], disallowed: &[String]) -> TurnRules {
        let anchor = self.workspace.cwd();
        let mut rules = RuleSet::default();
        for (behavior, values) in [(Behavior::Allow, allowed), (Behavior::Deny, disallowed)] {
            rules.extend(
                values
                    .iter()
                    .flat_map(|value| split_entries(value))
                    // Read as rules of the command line are: relative to the working directory.
                    .filter_map(|text| {
                        Rule::parse(behavior, Source::Cli, anchor.to_path_buf(), &text)
                    }),
            );
        }
        TurnRules(rules)
    }

    /// `--restricted`: reads and writes stay in the working directories, whatever the settings.
    pub fn confine(&mut self) {
        self.boundary.join(Boundary::confined());
    }

    /// `permissions.blockReadsOutsideWorkingDirectories` is on.
    pub fn blocks_reads_outside(&self) -> bool {
        self.boundary.blocks_reads()
    }

    /// The paths the `Read` and `Edit` rules give the sandbox (ADR 0010): a deny `Read` rule is a
    /// `denyRead`, a deny `Edit` rule a `denyWrite`, an allow `Edit` rule of the user's own
    /// settings an `allowWrite` (a repository tightens, never loosens).
    pub fn sandbox_rule_paths(&self) -> RulePaths {
        self.rules.sandbox_paths(&self.workspace)
    }

    /// Whether a `Read` rule denies something: the files a search lists are then judged one by
    /// one with [`Self::read_denied`].
    pub fn denies_reads(&self) -> bool {
        self.rules.denies_reads()
    }

    /// Whether a `Read` deny rule covers the file `path`, as named or through its links.
    pub fn read_denied(&self, path: &Path) -> bool {
        let read = units::Unit {
            tool: "Read".to_owned(),
            subject: Subject::Path {
                access: Access::Read,
                requested: path.to_path_buf(),
                resolved: path::resolve(path),
            },
        };
        let input = serde_json::json!({ "file_path": path });
        self.rules
            .hit(Behavior::Deny, &read, &input, &self.workspace)
            .is_some()
    }

    /// Whether the call only reads: a Bash command that runs one program of the read-only table,
    /// or an MCP tool whose name starts with a reading verb.
    pub fn is_read_only_call(tool: &str, input: &Value) -> bool {
        const VERBS: [&str; 9] = [
            "get", "list", "read", "search", "describe", "find", "query", "view", "show",
        ];
        match tool {
            "Bash" => input
                .get("command")
                .and_then(Value::as_str)
                .and_then(bash::parse)
                .is_some_and(|parsed| match parsed.commands() {
                    [command] => command.read_only().is_some(),
                    _ => false,
                }),
            tool => tool
                .strip_prefix("mcp__")
                .and_then(|rest| rest.rsplit("__").next())
                .is_some_and(|name| VERBS.iter().any(|verb| name.starts_with(verb))),
        }
    }

    pub fn check(&self, tool: &str, input: &Value) -> Decision {
        self.check_in(self.mode, tool, input, &self.workspace, None, None)
    }

    /// [`Self::check`] for a session whose shell a `cd` moved to `current`: the relative paths
    /// of the call, a redirect target among them, are resolved there.
    pub fn check_at(&self, tool: &str, input: &Value, current: &Path) -> Decision {
        self.check_planned(self.mode, tool, input, current, None, None)
    }

    /// [`Self::check_at`] for a call of the conversation `session`, which may read and write its
    /// own plan file, in `mode`, its own: a subagent's may not be the session's. In the worktree
    /// the session entered, if it did (see [`Self::enter_worktree`]).
    pub fn check_for(
        &self,
        session: &str,
        mode: Mode,
        tool: &str,
        input: &Value,
        current: &Path,
    ) -> Decision {
        self.check_planned(mode, tool, input, current, Some(session), None)
    }

    /// [`Self::check_for`] with the rules of the skills invoked in the turn of `session`.
    pub fn check_turn(
        &self,
        session: &str,
        mode: Mode,
        tool: &str,
        input: &Value,
        current: &Path,
        turn: &TurnRules,
    ) -> Decision {
        let turn = (!turn.is_empty()).then_some(&turn.0);
        self.check_planned(mode, tool, input, current, Some(session), turn)
    }

    fn check_planned(
        &self,
        mode: Mode,
        tool: &str,
        input: &Value,
        current: &Path,
        session: Option<&str>,
        turn: Option<&RuleSet>,
    ) -> Decision {
        let plan = session
            .and_then(|session| self.plan_files.get(session))
            .map(PathBuf::as_path);
        let workspace = session
            .and_then(|session| self.worktrees.get(session))
            .unwrap_or(&self.workspace);
        match current == workspace.cwd() {
            true => self.check_in(mode, tool, input, workspace, plan, turn),
            false => self.check_in(mode, tool, input, &workspace.at(current), plan, turn),
        }
    }

    /// Whether `unit` is a command Claude Code runs with no question because it only reads,
    /// and what it reads lies in the working directories with no deny or ask rule on it. Once a
    /// `cd` has run, a relative operand may lead anywhere: only absolute ones are trusted.
    fn reads_only(
        &self,
        unit: &units::Unit,
        call: &units::Call,
        input: &Value,
        workspace: &Workspace,
    ) -> bool {
        let Subject::Command(command) = &unit.subject else {
            return false;
        };
        let Some(read_only) = command.read_only() else {
            return false;
        };
        let moved = call.parsed.as_ref().is_some_and(bash::Parsed::changes_dir);
        read_only.reaches().all(|reach| {
            let (Reach::Path(raw) | Reach::Entries(raw, _)) = reach;
            if moved && !raw.starts_with('/') {
                return false;
            }
            let requested = workspace.absolute(raw);
            if !self.readable(requested.clone(), input, workspace) {
                return false;
            }
            match reach {
                Reach::Path(_) => true,
                // What the shell expands the pattern to is some entry of the directory: each it
                // may name must be readable, links followed.
                Reach::Entries(_, pattern) => path::entries(&requested, MAX_PATTERN_ENTRIES)
                    .is_some_and(|entries| {
                        let pattern = pattern.compile();
                        entries
                            .into_iter()
                            .filter(|entry| {
                                entry.file_name().is_none_or(|name| pattern.may_name(name))
                            })
                            .all(|entry| self.readable(entry, input, workspace))
                    }),
            }
        })
    }

    /// Whether a command may read `requested` with no question: it lies in the working
    /// directories, as named and through its links, does not look like it holds secrets, and no
    /// deny or ask rule of `Read` covers it.
    fn readable(&self, requested: PathBuf, input: &Value, workspace: &Workspace) -> bool {
        let resolved = path::resolve(&requested);
        if secret_path::looks_secret(&requested) || secret_path::looks_secret(&resolved) {
            return false;
        }
        let inside = |path: &Path| {
            workspace.in_working_directories(path) || workspace.in_read_directories(path)
        };
        if !(inside(&requested) && inside(&resolved)) {
            return false;
        }
        let read = units::Unit {
            tool: "Read".to_owned(),
            subject: Subject::Path {
                access: Access::Read,
                requested,
                resolved,
            },
        };
        [Behavior::Deny, Behavior::Ask]
            .into_iter()
            .all(|behavior| self.rules.hit(behavior, &read, input, workspace).is_none())
    }

    /// Whether `raw`, an operand of a command, lies in the directories a command may read or a
    /// `Read` allow rule names it, with no deny or ask rule on it.
    fn read_allowed(&self, raw: &str, input: &Value, workspace: &Workspace) -> bool {
        let requested = workspace.absolute(raw);
        if self.readable(requested.clone(), input, workspace) {
            return true;
        }
        let resolved = path::resolve(&requested);
        let read = units::Unit {
            tool: "Read".to_owned(),
            subject: Subject::Path {
                access: Access::Read,
                requested,
                resolved,
            },
        };
        self.rules.allowed_by_rule(&read, input, workspace)
            && [Behavior::Deny, Behavior::Ask]
                .into_iter()
                .all(|behavior| self.rules.hit(behavior, &read, input, workspace).is_none())
    }

    /// What the working directories as a wall say about the call: a file tool outside them is
    /// refused, a shell command that reads outside is asked about in every mode, unless a
    /// `Read` allow rule covers what it reads. The session's plan file and the memory folder
    /// stay open.
    fn boundary_holds(
        &self,
        mode: Mode,
        tool: &str,
        input: &Value,
        call: &units::Call,
        workspace: &Workspace,
        plan: Option<&Path>,
    ) -> Option<Decision> {
        let shell = tool::ToolKind::of(tool) == tool::ToolKind::Bash;
        if let Some(Held::Refused(reason)) = self.boundary.holds_raw(tool, input) {
            return Some(Decision::Deny(Deny::new(
                reason.to_owned(),
                DenyCause::Policy,
            )));
        }
        if shell
            && let Some(outside) = Outside::find(workspace, call)
            && let Some((held, text)) = self.boundary.holds_outside(&outside)
        {
            return Some(match held {
                Held::Refused(_) => Decision::Deny(Deny::new(text, DenyCause::Policy)),
                Held::Asked => mode.resolve_ask(text, AskKind::Mode),
            });
        }
        for unit in &call.units {
            if Self::is_plan_file(unit, input, plan) || self.is_memory_file(unit, input) {
                continue;
            }
            let asked = match self.boundary.holds(workspace, tool, unit) {
                Some(Held::Refused(reason)) => {
                    return Some(Decision::Deny(Deny::new(
                        reason.to_owned(),
                        DenyCause::Policy,
                    )));
                }
                Some(Held::Asked) => !self.rules.allowed_by_rule(unit, input, workspace),
                // A read-only command reads its operands: outside, it no longer passes freely.
                None => {
                    shell
                        && self.boundary.blocks_reads()
                        && match &unit.subject {
                            Subject::Command(command) if command.read_only().is_some() => {
                                !self.reads_only(unit, call, input, workspace)
                            }
                            // Any other command may read what it is given: an absolute operand
                            // outside the directories asks, unless a `Read` allow rule covers it.
                            Subject::Command(command) => command
                                .absolute_operands()
                                .into_iter()
                                .any(|raw| !self.read_allowed(&raw, input, workspace)),
                            _ => false,
                        }
                }
            };
            if asked {
                return Some(mode.resolve_ask(Boundary::reads_message().to_owned(), AskKind::Mode));
            }
        }
        None
    }

    fn check_in(
        &self,
        mode: Mode,
        tool: &str,
        input: &Value,
        workspace: &Workspace,
        plan: Option<&Path>,
        turn: Option<&RuleSet>,
    ) -> Decision {
        if let Some(broken) = &self.broken {
            return Decision::Deny(Deny::new(
                format!("{tool} is blocked: {broken}"),
                DenyCause::Policy,
            ));
        }
        let call = Cutter::new(workspace).cut(tool, input);
        let decision = self.check_call(mode, tool, input, &call, workspace, plan, turn);
        self.cautioned(mode, tool, input, decision, &call, workspace)
    }

    /// What may lose something in `call`: a `boundary` rule that covers a part of it, then Claude
    /// Code's destructive commands.
    fn caution(&self, input: &Value, call: &units::Call, workspace: &Workspace) -> Option<Caution> {
        for unit in &call.units {
            if let Some((rule, _)) = self.frontier.hit(Behavior::Ask, unit, input, workspace) {
                return Some(Caution::boundary(&rule.text));
            }
        }
        let commands = call
            .units
            .iter()
            .filter_map(|unit| match &unit.subject {
                Subject::Command(command) => Some(command.clone()),
                _ => None,
            })
            .collect::<Vec<_>>();
        Caution::of_commands(&commands, workspace)
    }

    /// `decision` with the caution of the call: a question carries its note, and what cannot be
    /// taken back is asked in every mode, as `sandbox_escape` is. A refusal stays one.
    fn cautioned(
        &self,
        mode: Mode,
        tool: &str,
        input: &Value,
        decision: Decision,
        call: &units::Call,
        workspace: &Workspace,
    ) -> Decision {
        if matches!(decision, Decision::Deny(_)) {
            return decision;
        }
        let Some(caution) = self.caution(input, call, workspace) else {
            return decision;
        };
        match decision {
            Decision::Ask(ask) => Decision::Ask(ask.with_caution(tool, caution)),
            Decision::Allow if caution.is_irreversible() => {
                mode.resolve(Ask::irreversible(tool, caution))
            }
            decision => decision,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn check_call(
        &self,
        mode: Mode,
        tool: &str,
        input: &Value,
        call: &units::Call,
        workspace: &Workspace,
        plan: Option<&Path>,
        turn: Option<&RuleSet>,
    ) -> Decision {
        for unit in &call.units {
            if let Subject::Path {
                access: Access::Edit,
                requested,
                resolved,
            } = &unit.subject
                && (self.sealed.contains(requested) || self.sealed.contains(resolved))
            {
                return Decision::Deny(Deny::new(
                    format!(
                        "{tool} may not change {}: the shell sources it before each command",
                        requested.display()
                    ),
                    DenyCause::Policy,
                ));
            }
        }
        if let Some(decision) = self.boundary_holds(mode, tool, input, call, workspace, plan) {
            return decision;
        }
        for behavior in [Behavior::Deny, Behavior::Ask] {
            for unit in &call.units {
                if let Some(reason) = self.exec_rules.hit(behavior, unit, tool) {
                    return match behavior {
                        Behavior::Deny => Decision::Deny(Deny::new(reason, DenyCause::Policy)),
                        _ => mode.resolve_ask(reason, AskKind::Rule),
                    };
                }
                let hit = self
                    .rules
                    .hit(behavior, unit, input, workspace)
                    .map(|(rule, found)| (rule, found, rule.source.label()))
                    .or_else(|| {
                        let (rule, found) = turn?.hit(behavior, unit, input, workspace)?;
                        Some((rule, found, TURN_RULES))
                    });
                let Some((rule, found, from)) = hit else {
                    continue;
                };
                let reason = format!(
                    "{tool} {} the rule `{}` from {}{}",
                    match (behavior, found) {
                        (Behavior::Deny, _) => "is denied by",
                        _ => "needs approval from",
                    },
                    rule.text,
                    from,
                    match found {
                        rule::Match::Unevaluable => ", which cannot be evaluated",
                        _ => "",
                    },
                );
                return match behavior {
                    Behavior::Deny => {
                        Decision::Deny(Deny::by_rule(reason, &rule.text, rule.file.as_deref()))
                    }
                    _ => mode.resolve_ask(reason, AskKind::Rule),
                };
            }
        }
        // A monitor's script is a command too: leaving the sandbox is asked the same way. Only
        // Bash is allowed by the sandbox alone, as in Claude Code.
        if tool::ToolKind::of(tool) == tool::ToolKind::Bash && self.sandbox.escape_requested(input)
        {
            return mode.resolve_ask(
                format!("{tool} needs the sandbox_escape permission to run outside the sandbox"),
                AskKind::SandboxEscape,
            );
        }
        let bash = tool == "Bash";
        // Plan mode keeps asking, and so does a call that runs outside the sandbox.
        let auto_allowed = bash
            && !mode.blocks_auto_allow()
            && self.sandbox.auto_allows_bash(input, call.parsed.as_ref());
        // The plan file is the session's own, and the memory folder the project's: no mode asks
        // about them, protected or not.
        let units = call
            .units
            .iter()
            .filter(|unit| {
                !Self::is_plan_file(unit, input, plan) && !self.is_memory_file(unit, input)
            })
            .collect::<Vec<_>>();
        for unit in &units {
            if let Some(reason) = mode.protected_edit(workspace, tool, unit) {
                return mode.resolve_ask(reason, AskKind::Protected);
            }
        }
        for unit in &units {
            if let Some(path) = mode.secret_read(unit)
                && !self.rules.names_file(unit, workspace)
            {
                return mode.resolve(Ask::secret(
                    format!(
                        "{tool} needs approval to read {}, which looks like it holds secrets",
                        path.display()
                    ),
                    secret_path::consent_rule(path),
                ));
            }
        }
        for unit in &units {
            if let Some(reason) = mode.plan_blocks(unit) {
                return mode.resolve_ask(reason, AskKind::Plan);
            }
        }
        // A command that changes files outside the working directories asks, whatever an allow
        // rule says, as in Claude Code; the sandbox holds its writes when it allows it.
        if bash
            && !mode.skips_checks()
            && !auto_allowed
            && let Some(outside) = Outside::find(workspace, call)
        {
            return mode.resolve_ask(outside.reason(), AskKind::Mode);
        }
        for unit in units {
            if self.rules.allowed_by_rule(unit, input, workspace)
                || self.exec_rules.allows(unit)
                || turn.is_some_and(|turn| turn.allowed_by_rule(unit, input, workspace))
                || (auto_allowed && self.sandbox.vouches_for(unit))
                || (bash && self.reads_only(unit, call, input, workspace))
            {
                continue;
            }
            if let Some(reason) = mode.needs_approval(workspace, tool, unit) {
                return mode.resolve_ask(reason, AskKind::Mode);
            }
            if let Some(reason) = self.gated_skill(tool, input)
                && !mode.skips_checks()
            {
                return mode.resolve_ask(reason, AskKind::Mode);
            }
        }
        Decision::Allow
    }
}

#[cfg(test)]
mod tests;
