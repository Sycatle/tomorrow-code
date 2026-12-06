//! Tool permissions of a session: a tool is allowed up front, refused, or, for a client that can
//! ask, put to the person (`tmrw -p` has nobody to ask and refuses, as `claude -p` does, unless
//! `--permission-prompt-tool` names an MCP tool that answers).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::Instant;

use clap::ValueEnum;
use futures::future::BoxFuture;
use serde_json::{Value, json};
use tmrw_hooks::{HookEvent, PermissionUpdate, RequestVerdict, RuleBehavior, ToolVerdict};
use tmrw_policy::{
    Ask, AskKind, Behavior, Confinement, DENIED_PREFIX, Decision, Deny, DenyCause, Mode, Policy,
    SettingsFiles,
};
use tmrw_provider::{ToolContent, ToolSpec};
use tmrw_sandbox::{Checking, Gate, NotAbsolute, Sandbox, Unavailable, Verdict, Worktree};
use tmrw_tools::security::{CallGranted, CallSeen, Grantor, UntrustedContent, Verdict as Answered};
use tmrw_tools::{
    Answer, ApprovedMode, Bash, BashEditDiff, CALLER, Caller, Failure, OutputLimit, Question,
    Refusal, Reported, ReportedCall, RuleScope, SecurityEvent, SkillTurns, Tool, Topic,
    WorkingDirs, ask_user,
};

use super::Env;
use super::gray_zone::{Call as JudgedCall, Consulted, GrayZone, Ruling};
use super::hooks::{CallHooks, ToolHooks, cwd_changed, replaced_output, with_reminders};
use super::hosts::{HostAnswer, HostQuestions};
use super::injection::{self, InjectionGuard};
use super::mode_record::ModeRecord;
use super::prompt_tool::PromptTool;
use super::rule_secret::RuleSecret;
use super::rules::{RuleFile, rule_for, summarize};
use super::subagent_modes::SubagentModes;
use super::untrusted::{self, Exposure};
use crate::cli::PermissionMode;
use crate::trust::{Key, Kind, PROJECT_RULES};

mod sandbox_command;

/// Who a call that would ask can turn to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Audience {
    /// `tmrw -p`: nobody is there, the call is refused and the model is told why.
    Headless,
    /// The terminal client: a person answers through its dialog.
    Terminal,
    /// A session without a client: its questions park in the inbox and are answered later,
    /// while a call to approve is refused.
    Inbox,
}

/// A rule of the `/permissions` dialog: its behavior, the rule, where it comes from.
pub type RuleRow = (Behavior, String, String);

impl Audience {
    /// Ends the sentence that names what would have to be approved.
    fn cannot_ask(self) -> &'static str {
        match self {
            Self::Headless => "headless mode cannot ask",
            Self::Inbox => "nobody attends this session",
            Self::Terminal => "tmrw cannot ask for approval yet",
        }
    }

    fn can_ask(self) -> bool {
        self == Self::Terminal
    }

    /// Whether `AskUserQuestion` is offered: somebody answers now, or later through the inbox.
    fn offers_questions(self) -> bool {
        self != Self::Headless
    }
}

/// What changes while the session runs: the policy and the mode it was built from.
#[derive(Debug)]
struct Live {
    policy: Policy,
    mode: PermissionMode,
    /// Shift+Tab goes through `bypassPermissions` too (`--allow-dangerously-skip-permissions`).
    bypass_offered: bool,
    /// The mode plan mode was entered from, which an approved plan goes back to.
    before_plan: PermissionMode,
    /// Whether the mode is `plan`, read without the lock.
    planning: Arc<AtomicBool>,
    /// The mode of each subagent, which follows `mode` unless its definition sets one.
    subagents: SubagentModes,
    /// Where each change of `mode` is noted, once the session is open in the journal.
    record: Option<ModeRecord>,
}

impl Live {
    /// The mode of the conversation `session`: the main one's is `mode`.
    fn mode_of(&self, session: &str) -> PermissionMode {
        self.subagents.mode_of(session, self.mode)
    }

    /// Changes the mode of every check from now on, remembers the mode plan mode is entered from,
    /// and notes the change in the journal.
    fn switch(&mut self, mode: PermissionMode) {
        if mode == PermissionMode::Plan && self.mode != PermissionMode::Plan {
            self.before_plan = self.mode;
        }
        if let Some(record) = self.record.as_ref().filter(|_| mode != self.mode) {
            record.write(mode);
        }
        self.mode = mode;
        self.planning
            .store(mode == PermissionMode::Plan, Ordering::Relaxed);
        self.policy.set_mode(policy_mode(mode));
    }
}

/// The rules of `~/.claude/settings.json`, `~/.config/tmrw/tmrw.jsonc`, `.claude/settings.json` and
/// `.claude/settings.local.json`, `.tmrw/tmrw.jsonc`, `.tmrw/tmrw.local.jsonc`, `--allowedTools`,
/// `--disallowedTools` and the permission mode, evaluated by `tmrw-policy` (ADR 0010). The clones share the rules and the mode: what a person
/// allows or switches applies to every tool at once.
#[derive(Debug, Clone)]
pub struct Permissions {
    live: Arc<RwLock<Live>>,
    sandbox: SandboxState,
    /// What the person is told at the start: the directories of `--add-dir` refused, then the
    /// sandbox rules the sandbox does not apply, one warning each.
    warnings: Vec<String>,
    audience: Audience,
    /// The MCP tool that answers in place of a person, once the servers have brought it.
    prompter: Arc<OnceLock<PromptTool>>,
    cwd: PathBuf,
    local: RuleFile,
    /// The user's `tmrw.jsonc`, when there is a folder of tmrw to hold it.
    user: Option<RuleFile>,
    /// Where the shell of each session is, which Bash keeps and the checks resolve paths from.
    dirs: Arc<WorkingDirs>,
    /// The mode is `plan`: what [`Live`] keeps, for a reader that takes no lock.
    planning: Arc<AtomicBool>,
    /// What the MCP servers read as the roots of the session, kept to the working directories.
    roots: Arc<OnceLock<tmrw_mcp::Roots>>,
    /// The tools the skills invoked in each conversation's turn allow and deny until its next
    /// prompt.
    skill_turns: SkillTurns,
    /// Who answers for the hosts the sandboxed commands reach, and what was answered.
    hosts: Arc<HostQuestions>,
    /// The judge of the calls no rule settles, once the provider is known (#73).
    judge: Arc<OnceLock<Arc<GrayZone>>>,
    /// The IDE that shows the diff of an edit while the person is asked, once the servers start.
    ide: Arc<OnceLock<super::ide_diff::IdeDiff>>,
    /// The calls auto mode recently blocked, and those the person approved since.
    blocked: Arc<super::blocked::Blocked>,
    /// Jev's reading of the outputs from outside, when there is a Jev.
    injection: Arc<OnceLock<Arc<InjectionGuard>>>,
    /// What each turn read from outside the project, and the hosts each session reached (#72).
    exposure: Arc<Exposure>,
    /// `~/.claude`, or `$CLAUDE_CONFIG_DIR`: where the user's settings are.
    config_dir: Option<PathBuf>,
    /// The fast tier is on, which keeps the auto mode out of Shift+Tab.
    fast: Arc<AtomicBool>,
    /// The person accepted the auto mode once (`autoMode.accepted` of the user's `tmrw.jsonc`),
    /// or the session started in it: Shift+Tab goes to it without asking.
    auto_accepted: Arc<AtomicBool>,
}

/// Where Shift+Tab went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cycled {
    To(PermissionMode),
    /// The auto mode was passed by, for `why`: the mode is the one after it.
    Skipped {
        mode: PermissionMode,
        why: tmrw_core::AutoUnavailable,
    },
    /// The auto mode comes next, and the person has not accepted it yet: the mode stays until
    /// [`Permissions::accept_auto`].
    Consent,
}

/// What the `sandbox` settings came to on this machine.
#[derive(Clone)]
enum SandboxState {
    Off,
    On(Arc<Sandbox>),
    Unavailable(String),
}

impl std::fmt::Debug for SandboxState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Off => f.write_str("Off"),
            Self::On(_) => f.write_str("On"),
            Self::Unavailable(reason) => f.debug_tuple("Unavailable").field(reason).finish(),
        }
    }
}

/// The proxy asks the policy about each host, as the policy stands when the connection is made:
/// a rule kept from a question counts at once. A host the policy would ask about is put to the
/// person at the screen, once per session; `-p` refuses it. A refusal reaches the model with the
/// command's output.
struct PolicyGate {
    live: Arc<RwLock<Live>>,
    audience: Audience,
    hosts: Arc<HostQuestions>,
}

impl Gate for PolicyGate {
    fn check<'a>(&'a self, host: &'a str, port: u16) -> Checking<'a> {
        Box::pin(async move {
            let decision = self
                .live
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .policy
                .network_policy()
                .check(host, port);
            let ask = match decision {
                Decision::Allow => return Verdict::Allow,
                Decision::Deny(deny) => return Verdict::Deny(deny.reason().to_owned()),
                Decision::Ask(ask) => ask,
            };
            let answer = match self.audience.can_ask() {
                true => self.hosts.allows(host, port, ask.reason()).await,
                false => HostAnswer::Unasked,
            };
            match answer {
                HostAnswer::Allowed => Verdict::Allow,
                HostAnswer::Refused => Verdict::Deny(format!("{ask}, and the user refused it")),
                HostAnswer::Unasked => {
                    Verdict::Deny(format!("{ask}, and {} for it", self.audience.cannot_ask()))
                }
            }
        })
    }
}

impl Permissions {
    /// Reads the settings files of Claude Code: the user one from `$CLAUDE_CONFIG_DIR` or
    /// `~/.claude`, the others from the run's directory. Both variables come from the run's
    /// variables, not the process's, so that a test never reads the settings of the person who
    /// runs it. `added`, the directories of `--add-dir`, join the working directories after those
    /// of the settings. The allow rules and the added directories of the project's files apply as
    /// far as the run's trust of the folder lets them.
    ///
    /// The permissions of a session in `mode`, the one the command line names, else the
    /// `permissions.defaultMode` of the settings, else `default`.
    pub fn new(
        mode: Option<PermissionMode>,
        allowed: &[String],
        disallowed: &[String],
        added: &[PathBuf],
        env: &Env,
        layers: &tmrw_policy::SettingLayers,
        audience: Audience,
    ) -> Self {
        let (cwd, vars, trust) = (env.cwd.as_path(), &env.vars, &env.trust);
        let var = |name: &str| {
            vars.get(name)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        };
        let home = var("HOME");
        let mut policy = Policy::new(Mode::Default, cwd, home.as_deref());
        let config_dir =
            var("CLAUDE_CONFIG_DIR").or_else(|| home.as_ref().map(|home| home.join(".claude")));
        let mut withheld = Vec::new();
        if let Some(config_dir) = &config_dir {
            let mut files = layers.apply(SettingsFiles::read(policy.project_root(), config_dir));
            withheld = trust.sift(&mut files, &[Kind::Allow, Kind::Directory]);
            policy.load_settings_files(config_dir, files);
        }
        // The user's own file of tmrw, `~/.config/tmrw/tmrw.jsonc`, counts as user settings too.
        let user_dir = tmrw_config::Dirs::from_vars(vars)
            .ok()
            .map(|dirs| dirs.config().to_path_buf());
        if let Some(dir) = user_dir
            .as_ref()
            .filter(|_| layers.reads(tmrw_policy::Source::User))
        {
            policy.load_user_settings(dir);
        }
        if layers.reads_rules() {
            let mut files = home
                .iter()
                .flat_map(|home| tmrw_policy::ExecRules::files_in(&home.join(".codex/rules")))
                .collect::<Vec<_>>();
            files.extend(
                tmrw_policy::ExecRules::files_in(&policy.project_root().join(PROJECT_RULES))
                    .into_iter()
                    .filter(|file| Key::rules(file).is_some_and(|key| trust.keeps(&key))),
            );
            policy.load_exec_rules(&files);
        }
        // The output files of background commands: the model reads them with `Read`.
        policy.add_read_directory(&tmrw_tools::scratch_dir());
        let mode = mode
            .or_else(|| {
                let name = policy.default_mode()?;
                PermissionMode::from_str(name, false).ok()
            })
            .unwrap_or_default();
        policy.set_mode(policy_mode(mode));
        let mut refused = added
            .iter()
            .filter_map(|dir| policy.add_cli_directory(dir).err())
            .collect::<Vec<_>>();
        refused.extend(policy.ignored_rules().iter().cloned());
        refused.extend(withheld.iter().map(|file| {
            format!(
                "the allow rules and added directories of {} do not apply: this folder is not \
                 trusted",
                file.display()
            )
        }));
        let mut permissions = Self::with_flags(policy, mode, allowed, disallowed, audience, cwd);
        refused.extend(permissions.read().policy.rule_warnings());
        permissions.user = user_dir.as_deref().map(RuleFile::user);
        if user_dir.as_deref().is_some_and(auto_accepted_in) {
            permissions.auto_accepted.store(true, Ordering::Relaxed);
        }
        permissions.warnings = refused;
        permissions.config_dir.clone_from(&config_dir);
        permissions.start_sandbox(cwd, home.as_deref(), config_dir.as_deref());
        permissions
    }

    fn with_flags(
        mut policy: Policy,
        mode: PermissionMode,
        allowed: &[String],
        disallowed: &[String],
        audience: Audience,
        cwd: &Path,
    ) -> Self {
        policy.add_rules(Behavior::Allow, allowed);
        policy.add_rules(Behavior::Deny, disallowed);
        // The rules go where the policy reads them: the root of the project.
        let local = RuleFile::local(policy.project_root());
        let planning = Arc::new(AtomicBool::new(mode == PermissionMode::Plan));
        Self {
            live: Arc::new(RwLock::new(Live {
                policy,
                mode,
                bypass_offered: false,
                before_plan: PermissionMode::Default,
                planning: planning.clone(),
                subagents: SubagentModes::default(),
                record: None,
            })),
            sandbox: SandboxState::Off,
            warnings: Vec::new(),
            audience,
            prompter: Arc::default(),
            cwd: cwd.to_path_buf(),
            local,
            user: None,
            dirs: Arc::new(WorkingDirs::new(cwd.to_path_buf())),
            planning,
            config_dir: None,
            roots: Arc::default(),
            skill_turns: SkillTurns::default(),
            hosts: Arc::default(),
            judge: Arc::default(),
            ide: Arc::default(),
            blocked: Arc::default(),
            injection: Arc::default(),
            exposure: Arc::default(),
            fast: Arc::default(),
            auto_accepted: Arc::new(AtomicBool::new(mode == PermissionMode::Auto)),
        }
    }

    /// Where the skills invoked in a turn grant and deny tools until the next prompt: the `Skill`
    /// tool, the commands the person types and the core tell it.
    pub fn skill_turns(&self) -> SkillTurns {
        self.skill_turns.clone()
    }

    /// The root of the project, where its settings files are.
    pub fn project_root(&self) -> PathBuf {
        self.read().policy.project_root().to_path_buf()
    }

    /// Makes `directories` working directories, and tells the MCP servers.
    pub fn add_directories<'a>(&self, directories: impl IntoIterator<Item = &'a Path>) {
        // Under one lock, so that two updates at once never publish a stale set.
        let mut live = self.write();
        for directory in directories {
            live.policy.add_directory(directory);
        }
        if let Some(roots) = self.roots.get() {
            roots.set(live.policy.working_directories().to_vec());
        }
    }

    /// Keeps `directory` in `permissions.additionalDirectories` of the project's
    /// `.tmrw/tmrw.local.jsonc`, for the next sessions; that file is tmrw's local settings.
    pub fn remember_directory(&self, directory: &Path) -> Result<(), String> {
        self.local
            .add("additionalDirectories", &directory.display().to_string())
    }

    /// No call may change `file`, whatever the mode or the rules: the environment file Bash
    /// sources before each command (`CLAUDE_ENV_FILE`).
    pub fn seal(&self, file: &Path) {
        self.write().policy.seal(file);
    }

    /// The roots the MCP servers read: the working directories, now and as they grow.
    pub fn mcp_roots(&self) -> tmrw_mcp::Roots {
        self.roots
            .get_or_init(|| tmrw_mcp::Roots::new(self.working_directories()))
            .clone()
    }

    /// The working directories: the one the session started in, then the added ones.
    pub fn working_directories(&self) -> Vec<PathBuf> {
        self.read().policy.working_directories().to_vec()
    }

    /// `--restricted`: the file tools stay in the working directories, and `bypassPermissions`,
    /// which `--settings` or a managed file could name, gives way to `default`.
    pub fn restrict(&self) {
        let mut live = self.write();
        live.policy.confine();
        live.bypass_offered = false;
        if live.mode == PermissionMode::BypassPermissions {
            live.switch(PermissionMode::Default);
        }
    }

    /// Has Shift+Tab go through `bypassPermissions`, after `plan`, for every clone.
    pub fn offer_bypass(&self) {
        self.write().bypass_offered = true;
    }

    fn read(&self) -> RwLockReadGuard<'_, Live> {
        self.live
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn write(&self) -> RwLockWriteGuard<'_, Live> {
        self.live
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Allows `rule`, which the person gave or edited, from now on: for the running session at
    /// once, and for the next ones through the file of `scope`, the `.tmrw/tmrw.local.jsonc` of
    /// the project or the user's `tmrw.jsonc`.
    ///
    /// # Errors
    /// A sentence for the person: `rule` is not one rule, and nothing changes; or it is kept for
    /// the session only, because it looks like it holds a secret (as in Claude Code) or the file
    /// cannot be updated.
    pub fn remember(&self, rule: &str, scope: RuleScope) -> Result<(), String> {
        let rule = rule.trim();
        if !Policy::is_rule(rule) {
            return Err(format!(
                "{rule} is not a permission rule (Tool or Tool(content)): nothing was saved"
            ));
        }
        self.write()
            .policy
            .add_rules(Behavior::Allow, &[rule.to_owned()]);
        let file = match scope {
            RuleScope::Session => return Ok(()),
            // A project's settings would leave it out at the next start.
            RuleScope::LocalSettings if Policy::opens_hosts(rule) => {
                return Err(format!(
                    "Allowed for this session only, {rule} was not saved: a project's settings \
                     cannot open a host, only the user settings can"
                ));
            }
            RuleScope::LocalSettings => Some(&self.local),
            RuleScope::UserSettings => self.user.as_ref(),
        };
        if let Some(session_only) = RuleSecret::of(rule).session_only() {
            return Err(session_only.to_owned());
        }
        file.ok_or_else(|| "there is no user folder of tmrw".to_owned())
            .and_then(|file| file.allow(rule))
            .map_err(|error| {
                format!("Allowed for this session only, {rule} was not saved: {error}")
            })
    }

    /// Whether the rules in force would ask about the call and it only reads.
    pub fn asks_read_only(&self, tool: &str, input: &Value) -> bool {
        Policy::is_read_only_call(tool, input)
            && matches!(self.read().policy.check(tool, input), Decision::Ask(_))
    }

    /// Allows `rule` now and in the project's shared `.tmrw/tmrw.jsonc`.
    pub fn keep_in_project(&self, rule: &str) -> Result<(), String> {
        if !Policy::is_rule(rule) {
            return Err(format!(
                "{rule} is not a permission rule: nothing was saved"
            ));
        }
        self.write()
            .policy
            .add_rules(Behavior::Allow, &[rule.to_owned()]);
        RuleFile::project(&self.cwd).allow(rule)
    }

    /// `/permissions`: the allow, ask and deny rules in force, each with the file it comes from,
    /// then the working directories.
    pub fn listing(&self) -> String {
        let live = self.read();
        let rules = live.policy.listed_rules();
        let mut text = format!("Permissions (mode: {})\n", live.mode.name());
        for (title, behavior) in [
            ("Allow", Behavior::Allow),
            ("Ask", Behavior::Ask),
            ("Deny", Behavior::Deny),
        ] {
            text.push_str(&format!("\n{title}:\n"));
            let mut any = false;
            for rule in rules.iter().filter(|rule| rule.behavior == behavior) {
                text.push_str(&format!("  {} \u{b7} {}\n", rule.text, rule.origin));
                any = true;
            }
            if !any {
                text.push_str("  (none)\n");
            }
        }
        text.push_str("\nWorking directories:\n");
        for (index, dir) in live.policy.working_directories().iter().enumerate() {
            let origin = match index {
                0 => "the session's directory",
                _ => "added",
            };
            text.push_str(&format!("  {} \u{b7} {origin}\n", dir.display()));
        }
        text.push_str(
            "\nAdd a rule: /permissions allow|ask|deny <rule> [session|local|user]\n\
             Remove one: /permissions remove <rule>",
        );
        text
    }

    /// The rules in force, each with its behavior and where it comes from, and the working
    /// directories with theirs, for the `/permissions` dialog.
    pub fn rule_rows(&self) -> (Vec<RuleRow>, Vec<(String, String)>) {
        let live = self.read();
        let rules = live
            .policy
            .listed_rules()
            .iter()
            .map(|rule| (rule.behavior, rule.text.clone(), rule.origin.to_string()))
            .collect();
        let dirs = live
            .policy
            .working_directories()
            .iter()
            .enumerate()
            .map(|(index, dir)| {
                let origin = match index {
                    0 => "Original working directory",
                    _ => "Added directory",
                };
                (dir.display().to_string(), origin.to_owned())
            })
            .collect();
        (rules, dirs)
    }

    /// `/permissions allow|ask|deny <rule> [scope]`: the rule applies at once, and in the next
    /// sessions through the file of `scope` (the project's `.tmrw/tmrw.local.jsonc`, which git
    /// never tracks, or the user's `tmrw.jsonc`). A rule that looks like it holds a secret stays
    /// in the session.
    pub fn add_rule(&self, behavior: Behavior, rule: &str, scope: RuleScope) -> String {
        let rule = rule.trim();
        if behavior == Behavior::Allow {
            return match self.remember(rule, scope) {
                Ok(()) => added(rule, "allow", scope, self.scope_file(scope)),
                Err(error) => error,
            };
        }
        if !Policy::is_rule(rule) {
            return format!(
                "{rule} is not a permission rule (Tool or Tool(content)): nothing was saved"
            );
        }
        let key = match behavior {
            Behavior::Ask => "ask",
            _ => "deny",
        };
        self.write().policy.add_rules(behavior, &[rule.to_owned()]);
        let file = match scope {
            RuleScope::Session => return added(rule, key, scope, None),
            RuleScope::LocalSettings => Some(&self.local),
            RuleScope::UserSettings => self.user.as_ref(),
        };
        if let Some(session_only) = RuleSecret::of(rule).session_only() {
            return session_only.replace("Allowed", "Added");
        }
        match file
            .ok_or_else(|| "there is no user folder of tmrw".to_owned())
            .and_then(|file| file.add(key, rule))
        {
            Ok(()) => added(rule, key, scope, self.scope_file(scope)),
            Err(error) => format!("Added for this session only, {rule} was not saved: {error}"),
        }
    }

    /// `/permissions remove <rule>`: the rule stops applying now, and leaves the files of tmrw
    /// that hold it. Claude Code's files (`.claude/`) are never written: a rule there comes back
    /// with the next session, which the person is told.
    pub fn remove_rule(&self, rule: &str) -> String {
        let rule = rule.trim();
        let listed = self.read().policy.listed_rules();
        let held: Vec<_> = listed.iter().filter(|listed| listed.text == rule).collect();
        if held.is_empty() {
            return format!("No rule {rule} is in force.");
        }
        let mut lines = Vec::new();
        for listed in &held {
            self.write().policy.remove_rule(listed.behavior, rule);
        }
        let ours: Vec<&RuleFile> = std::iter::once(&self.local)
            .chain(self.user.as_ref())
            .collect();
        for listed in &held {
            let key = match listed.behavior {
                Behavior::Allow => "allow",
                Behavior::Ask => "ask",
                Behavior::Deny => "deny",
            };
            match ours
                .iter()
                .find(|file| file.path().display().to_string() == listed.origin)
            {
                Some(file) => match file.remove(key, rule) {
                    Ok(_) => lines.push(format!("Removed {rule} from {}", listed.origin)),
                    Err(error) => lines.push(format!("Removed {rule} for this session: {error}")),
                },
                None if listed.origin.ends_with(".json") || listed.origin.contains('/') => lines
                    .push(format!(
                        "Removed {rule} for this session; it stays in {}, which tmrw does not \
                         edit",
                        listed.origin
                    )),
                None => lines.push(format!("Removed {rule} for this session")),
            }
        }
        lines.dedup();
        lines.join("\n")
    }

    /// The file a scope writes to.
    fn scope_file(&self, scope: RuleScope) -> Option<&Path> {
        match scope {
            RuleScope::Session => None,
            RuleScope::LocalSettings => Some(self.local.path()),
            RuleScope::UserSettings => self.user.as_ref().map(RuleFile::path),
        }
    }

    /// Puts the calls that would ask to `prompter` from now on, in every clone, when nobody is
    /// there to answer them (`--permission-prompt-tool`). Only the first one set counts.
    pub fn delegate(&self, prompter: PromptTool) {
        let _ = self.prompter.set(prompter);
    }

    /// Shows the diff of an edit in the IDE while the person is asked, from now on.
    pub(super) fn show_diffs_in(&self, ide: super::ide_diff::IdeDiff) {
        let _ = self.ide.set(ide);
    }

    /// The calls auto mode recently blocked, which `/permissions` shows.
    pub(super) fn blocked(&self) -> Arc<super::blocked::Blocked> {
        self.blocked.clone()
    }

    /// Puts the calls no rule settles to `zone` before the person (#73).
    pub(super) fn judge_with(&self, zone: GrayZone) {
        let _ = self.judge.set(Arc::new(zone));
    }

    /// Reads the outputs from outside with `guard` from now on.
    pub(super) fn guard_injection_with(&self, guard: InjectionGuard) {
        let _ = self.injection.set(Arc::new(guard));
    }

    /// `content`, the output of `tool`, with the warning in front of it when Jev flags it; the
    /// session is then marked and the auto mode approves nothing on its own for ten minutes.
    async fn screened(&self, tool: &str, content: ToolContent) -> ToolContent {
        let Some(guard) = self.injection.get().filter(|guard| guard.reads(tool)) else {
            return content;
        };
        if !guard.flags(&content.text()).await {
            return content;
        }
        let session = CALLER
            .try_with(|caller| caller.session.clone())
            .unwrap_or_default();
        guard.mark(&session);
        tracing::warn!(target: "tmrw::injection", tool, "output flagged as an injection");
        with_reminders(content, vec![injection::WARNING.to_owned()])
    }

    /// Whether a flagged output marked the session of the call, ten minutes ago at most.
    fn injection_marked(&self) -> bool {
        let session = CALLER
            .try_with(|caller| caller.session.clone())
            .unwrap_or_default();
        self.injection
            .get()
            .is_some_and(|guard| guard.is_marked(&session))
    }

    /// Moves to the next mode of Shift+Tab: `default`, `acceptEdits`, `plan`, `auto`,
    /// `bypassPermissions` when it is offered, and back. Any other mode goes back to `default`.
    /// `auto` is passed by while its classifier is missing, and waits for the person's accord
    /// the first time.
    pub fn cycle_mode(&self) -> Cycled {
        let unavailable = self.auto_unavailable();
        let mut live = self.write();
        let after_auto = if live.bypass_offered {
            PermissionMode::BypassPermissions
        } else {
            PermissionMode::Default
        };
        let next = match live.mode {
            PermissionMode::Default | PermissionMode::Manual => PermissionMode::AcceptEdits,
            PermissionMode::AcceptEdits => PermissionMode::Plan,
            PermissionMode::Plan => PermissionMode::Auto,
            PermissionMode::Auto => after_auto,
            PermissionMode::DontAsk | PermissionMode::BypassPermissions => PermissionMode::Default,
        };
        if next == PermissionMode::Auto {
            if let Some(why) = unavailable {
                live.switch(after_auto);
                return Cycled::Skipped {
                    mode: after_auto,
                    why,
                };
            }
            if !self.auto_accepted.load(Ordering::Relaxed) {
                return Cycled::Consent;
            }
        }
        live.switch(next);
        Cycled::To(next)
    }

    /// Why the auto mode cannot be reached now: the fast tier is on, or no classifier judges.
    pub fn auto_unavailable(&self) -> Option<tmrw_core::AutoUnavailable> {
        if self.fast.load(Ordering::Relaxed) {
            return Some(tmrw_core::AutoUnavailable::FastMode);
        }
        match self.judge.get() {
            Some(zone) => zone.unavailable(),
            None => Some(tmrw_core::AutoUnavailable::NoClassifier),
        }
    }

    /// The fast tier is on or off from now on (`/fast`).
    pub fn set_fast(&self, on: bool) {
        self.fast.store(on, Ordering::Relaxed);
    }

    /// The person accepted the auto mode: it is kept in `autoMode.accepted` of the user's
    /// `tmrw.jsonc`, and the session goes to it.
    ///
    /// # Errors
    /// A sentence for the person: the accord could not be saved; the session is in auto mode all
    /// the same.
    pub fn accept_auto(&self) -> Result<(), String> {
        self.auto_accepted.store(true, Ordering::Relaxed);
        self.write().switch(PermissionMode::Auto);
        match &self.user {
            Some(user) => user.set(["autoMode", "accepted"], serde_json::Value::Bool(true)),
            None => Ok(()),
        }
    }

    /// Takes back `left`, the mode a resumed session was left in, unless it is
    /// `bypassPermissions` and nothing of this run allows it (`--dangerously-skip-permissions`,
    /// `--allow-dangerously-skip-permissions`, a `defaultMode` of the user settings): the session
    /// then stays in its mode, as in Claude Code. A session that started in `bypassPermissions`
    /// keeps it within Shift+Tab's reach.
    pub fn restore(&self, left: PermissionMode) {
        let mut live = self.write();
        if live.mode == PermissionMode::BypassPermissions {
            live.bypass_offered = true;
        }
        if left == PermissionMode::BypassPermissions && !live.bypass_offered {
            tracing::debug!(
                "[sessionRestore] transitionPermissionMode rejected restored mode {}",
                left.name()
            );
            return;
        }
        live.switch(left);
    }

    /// The settings files of Claude Code and tmrw as they are now, the least specific first,
    /// each with its level: what `get_settings` of an SDK client lists.
    pub fn settings_sources(&self) -> Vec<(tmrw_policy::Source, serde_json::Value)> {
        let Some(config_dir) = &self.config_dir else {
            return Vec::new();
        };
        SettingsFiles::read(&self.project_root(), config_dir)
            .files()
            .iter()
            .filter_map(|file| Some((file.source(), serde_json::from_str(file.json()).ok()?)))
            .collect()
    }

    /// Switches to `mode` at the SDK client's request (`set_permission_mode`), as Claude Code
    /// does: `bypassPermissions` only when this run allows it.
    ///
    /// # Errors
    /// Claude Code's message when `bypassPermissions` is not allowed.
    pub fn choose(&self, mode: PermissionMode) -> Result<(), String> {
        let mut live = self.write();
        if live.mode == PermissionMode::BypassPermissions {
            live.bypass_offered = true;
        }
        if mode == PermissionMode::BypassPermissions && !live.bypass_offered {
            return Err("Cannot set permission mode to bypassPermissions because the session was not launched with --dangerously-skip-permissions".into());
        }
        live.switch(mode);
        Ok(())
    }

    /// Notes the mode of the main conversation through `record` from now on, the one it is in
    /// first: the session it names has just opened.
    pub(super) fn record_in(&self, record: ModeRecord) {
        let mut live = self.write();
        record.write(live.mode);
        live.record = Some(record);
    }

    /// The mode of the main conversation: the one the person sees and switches.
    pub fn mode(&self) -> PermissionMode {
        self.read().mode
    }

    /// The subagent `child`, launched by the conversation `parent`, runs in the mode its
    /// definition names (`declared`), within what its parent's mode allows, else in its parent's
    /// mode, as it is at each call.
    pub fn spawn(&self, child: &str, parent: &str, declared: Option<&str>) {
        self.write().subagents.spawn(child, parent, declared);
    }

    /// The run of the subagent `child` is over.
    pub fn forget(&self, child: &str) {
        self.write().subagents.forget(child);
    }

    /// Whether the mode is `plan`: no lock is taken, for a check on every prompt.
    pub fn planning(&self) -> bool {
        self.planning.load(Ordering::Relaxed)
    }

    /// Enters plan mode (`EnterPlanMode`), unless the session is in it already.
    pub fn enter_plan(&self) {
        self.write().switch(PermissionMode::Plan);
    }

    /// Leaves plan mode for the mode an approved plan goes on in, or, without one, for the mode
    /// plan mode was entered from, and returns the mode the session is in. `None` when the
    /// session is no longer in plan mode (Shift+Tab while the plan was shown): nothing changes.
    pub fn leave_plan(&self, approved: Option<ApprovedMode>) -> Option<PermissionMode> {
        let mut live = self.write();
        if live.mode != PermissionMode::Plan {
            return None;
        }
        let next = match approved {
            Some(ApprovedMode::AcceptEdits) => PermissionMode::AcceptEdits,
            Some(ApprovedMode::Default) => PermissionMode::Default,
            None => live.before_plan,
        };
        live.switch(next);
        Some(next)
    }

    /// Lets the calls of `session` read and write `file`, its plan file, with no question.
    pub fn open_plan_file(&self, session: &str, file: &Path) {
        self.write().policy.open_plan_file(session, file);
    }

    /// `session` works in the git worktree `worktree` from now on: its Bash commands start there
    /// and write there, in the sandbox too, its file searches start there, and the permissions
    /// take it as the working directory in place of the launch directory. The rules, settings
    /// and hooks stay those of the launch: nothing is read from the worktree.
    ///
    /// # Errors
    /// The worktree is not a directory inside the launch directory.
    pub fn enter_worktree(&self, session: &str, worktree: Worktree) -> Result<(), String> {
        let path = worktree.path().to_path_buf();
        self.dirs.enter(session, worktree)?;
        self.write().policy.enter_worktree(session, &path);
        Ok(())
    }

    /// `session` leaves its worktree; where it is back, `None` when it was in none.
    pub fn leave_worktree(&self, session: &str) -> Option<PathBuf> {
        self.write().policy.leave_worktree(session);
        self.dirs.leave(session)
    }

    /// `/cd`: `session` works in `dir` from now on, which joins the working directories (the
    /// permissions and the MCP roots); where it now is, canonical.
    ///
    /// # Errors
    /// `dir` is not a directory.
    pub fn move_to(&self, session: &str, dir: &Path) -> Result<PathBuf, String> {
        let canonical = self.dirs.move_to(session, dir)?;
        self.write().policy.enter_worktree(session, &canonical);
        self.add_directories([canonical.as_path()]);
        Ok(canonical)
    }

    /// The directory the session was launched in.
    pub fn launch_dir(&self) -> &Path {
        self.dirs.launch_root()
    }

    /// Where the Bash commands of `session` run now.
    pub fn current_dir(&self, session: &str) -> PathBuf {
        self.dirs.current(session)
    }

    /// Where each session works, for the tools that start from there.
    pub(crate) fn working_dirs(&self) -> Arc<WorkingDirs> {
        self.dirs.clone()
    }

    /// Lets the file tools read and write the notes of `dir`, the auto memory folder of the
    /// project, with no question.
    pub fn open_memory(&self, dir: &Path) {
        self.write().policy.open_memory_directory(dir);
    }

    /// Builds the sandbox the settings ask for, if this machine can run it.
    fn start_sandbox(&mut self, cwd: &Path, home: Option<&Path>, config_dir: Option<&Path>) {
        if !self.read().policy.sandbox().enabled() {
            return;
        }
        let built = match self.sandbox_config(cwd, home, config_dir) {
            Ok((config, ignored)) => {
                self.warnings.extend(ignored.into_warnings());
                Sandbox::new(config)
            }
            Err(error) => Err(Unavailable(format!("invalid sandbox rule: {error}"))),
        };
        self.sandbox = match built {
            Ok(sandbox) => {
                self.warnings.extend(sandbox.notes().iter().cloned());
                SandboxState::On(Arc::new(sandbox))
            }
            Err(unavailable) => SandboxState::Unavailable(unavailable.0),
        };
        let available = matches!(self.sandbox, SandboxState::On(_));
        self.write().policy.set_sandbox_available(available);
    }

    /// The sandbox rules that do not apply, one warning each: a rule that is not an absolute path
    /// or that the sandbox cannot express (a wildcard, a `~` without a home). Skipped rather than
    /// refused, so that one bad rule does not leave Bash unsandboxed when `failIfUnavailable` is
    /// off, but a deny rule that vanishes opens what it was to close, so each is told.
    /// Whether commands run in the sandbox: then the programs Read runs on a PDF do too, in one
    /// of their own.
    pub fn sandboxed(&self) -> bool {
        matches!(self.sandbox, SandboxState::On(_))
    }

    /// What the sandbox's proxy asks before a command connects, for the HTTP hooks to ask too;
    /// `None` when commands do not run in a sandbox.
    pub fn network_gate(&self) -> Option<Arc<dyn Gate>> {
        self.sandboxed().then(|| {
            Arc::new(PolicyGate {
                live: self.live.clone(),
                audience: self.audience,
                hosts: self.hosts.clone(),
            }) as Arc<dyn Gate>
        })
    }

    /// The sandbox the executors of a session run in, when commands do.
    pub fn sandbox_handle(&self) -> Option<Arc<Sandbox>> {
        match &self.sandbox {
            SandboxState::On(sandbox) => Some(sandbox.clone()),
            _ => None,
        }
    }

    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// The working directories beside the working directory, in the order they came: those of
    /// `permissions.additionalDirectories`, then those of `--add-dir`.
    pub fn additional_directories(&self) -> Vec<PathBuf> {
        self.read().policy.additional_directories().to_vec()
    }

    /// The configuration of the sandbox, with the rules it leaves out. Only the working
    /// directory, which is no rule, can make it fail.
    fn sandbox_config(
        &self,
        cwd: &Path,
        home: Option<&Path>,
        config_dir: Option<&Path>,
    ) -> Result<(tmrw_sandbox::Config, IgnoredRules), NotAbsolute> {
        let live = self.read();
        let settings = live.policy.sandbox();
        let filesystem = settings.filesystem();
        let gate = Arc::new(PolicyGate {
            live: self.live.clone(),
            audience: self.audience,
            hosts: self.hosts.clone(),
        });
        let mut ignored = IgnoredRules::of(settings.unapplied());
        // The `Read` and `Edit` rules join the sandbox's own paths.
        let rules = live.policy.sandbox_rule_paths();
        let joined = |own: &[PathBuf], more: Vec<PathBuf>| {
            let mut all = own.to_vec();
            all.extend(more.into_iter().filter(|path| !own.contains(path)));
            all
        };
        let allow_write = joined(filesystem.allow_write(), rules.allow_write);
        let deny_write = joined(filesystem.deny_write(), rules.deny_write);
        let mut deny_read = joined(filesystem.deny_read(), rules.deny_read);
        let mut allow_read = filesystem.allow_read().to_vec();
        // The read block holds the commands too: the home folder is hidden but the working
        // directories in it.
        if live.policy.blocks_reads_outside()
            && let Some(home) = home.filter(|home| home.is_absolute())
        {
            deny_read.push(home.to_path_buf());
            allow_read.extend(
                live.policy
                    .working_directories()
                    .iter()
                    .filter(|dir| dir.starts_with(home))
                    .cloned(),
            );
        }
        let tls = settings.tls_terminate().map(|tls| {
            tmrw_sandbox::TlsTerminate::new(
                tls.ca()
                    .map(|(cert, key)| (cert.to_path_buf(), key.to_path_buf())),
                tls.exclude_domains().to_vec(),
                tls.max_tunnels(),
            )
        });
        let config = tmrw_sandbox::Config::new(cwd.to_path_buf(), gate)?
            .write_roots(&ignored.keep("workingDirectories", live.policy.sandbox_write_roots()))?
            .allow_write(&ignored.keep("allowWrite", &allow_write))?
            .deny_write(&ignored.keep("denyWrite", &deny_write))?
            .deny_read(&ignored.keep("denyRead", &deny_read))?
            .allow_read(&ignored.keep("allowRead", &allow_read))?
            .hide_secrets(&tmrw_secrets())?
            .protect_user_files(
                home.filter(|path| path.is_absolute()),
                config_dir.filter(|path| path.is_absolute()),
            )?
            .filesystem_isolated(filesystem.enforced())
            .allow_unix_sockets(settings.allow_all_unix_sockets())
            .allow_nested_userns(settings.allow_nested_user_namespaces());
        let (read_only, codex_roots, codex_network) = crate::settings::codex_sandbox(config_dir);
        let mut config = match tls {
            Some(tls) => config.tls_terminate(tls),
            None => config,
        }
        .credentials(settings.credentials())
        .write_roots(&codex_roots)?;
        let (no_tmpdir, no_slash_tmp) = crate::settings::codex_temporary_exclusions(config_dir);
        config = config.exclude_temporary(no_tmpdir, no_slash_tmp);
        if read_only {
            config = config.read_only();
        }
        if codex_network {
            config = config.open_network();
        }
        Ok((config, ignored))
    }

    /// The Bash tool, in the sandbox when the settings ask for it. Without a working sandbox it
    /// runs unsandboxed and a warning goes to `warnings`, unless `failIfUnavailable` says to stop.
    pub fn bash(&self, cwd: PathBuf, warnings: &mut Vec<String>) -> Result<Bash, String> {
        match &self.sandbox {
            SandboxState::Off => Ok(Bash::new(cwd).with_dirs(self.dirs.clone())),
            SandboxState::On(sandbox) => {
                Ok(Bash::sandboxed(cwd, sandbox.clone()).with_dirs(self.dirs.clone()))
            }
            SandboxState::Unavailable(reason)
                if self.read().policy.sandbox().fail_if_unavailable() =>
            {
                Err(format!(
                    "sandbox.failIfUnavailable is set and the sandbox is unavailable: {reason}"
                ))
            }
            SandboxState::Unavailable(reason) => {
                warnings.push(format!(
                    "the sandbox is unavailable ({reason}); Bash commands run without it"
                ));
                Ok(Bash::new(cwd).with_dirs(self.dirs.clone()))
            }
        }
    }

    /// The person who answers the call that runs answers for the hosts its commands reach, at a
    /// screen: a command is the caller's until the next one runs. The session's subagents ask
    /// the same person, so a command run beside another still reaches the right screen.
    fn listen_for_hosts(&self) {
        if let Some(approver) = tmrw_tools::current_approver()
            && self.audience.can_ask()
        {
            self.hosts.listen(approver);
        }
    }

    /// Whether the model can put questions: at a screen at once, or in the inbox for later.
    pub fn offers_questions(&self) -> bool {
        self.audience.offers_questions()
    }

    /// Whether a person can be asked: a session at a screen, not `-p`.
    pub fn can_ask(&self) -> bool {
        self.audience.can_ask()
    }

    /// Whether the file `path`, which the user mentioned with `@`, may travel with their prompt:
    /// no when a rule denies `Read` on it or when it is a protected path.
    pub fn may_attach(&self, path: &Path) -> bool {
        let live = self.read();
        let input = json!({ "file_path": path });
        !matches!(live.policy.check("Read", &input), Decision::Deny(_))
            && !live.policy.protects(path)
    }

    /// What leaves out of a search the files a `Read` deny rule covers; `None` without such a
    /// rule. It reads the rules as they are at each call.
    pub fn read_denials(&self) -> tmrw_tools::ReadDenials {
        let permissions = self.clone();
        tmrw_tools::ReadDenials::new(move || permissions.read().policy.denies_reads(), {
            let permissions = self.clone();
            move |path: &Path| permissions.read().policy.read_denied(path)
        })
    }

    /// The hosts `WebSearch` leaves out of its results.
    pub fn blocked_search_domains(&self) -> Vec<String> {
        self.read().policy.blocked_search_domains()
    }

    /// `Ok` lets the call run; `Err` is the content of the refusing `tool_result`. What would ask
    /// is refused here: [`Permissions::admit`] is the one that puts it to a person.
    pub fn check(&self, tool: &str, input: &Value) -> Result<(), String> {
        self.decide(tool, input)
            .map_err(|failure| failure.into_content().text())
    }

    /// [`Self::check`], with what refused the call.
    fn decide(&self, tool: &str, input: &Value) -> Result<(), Failure> {
        let (decision, mode) = {
            let live = self.read();
            (live.policy.check(tool, input), policy_mode(live.mode))
        };
        match decision {
            Decision::Allow => Ok(()),
            Decision::Ask(ask) if self.runs_unasked(&ask, mode) => Ok(()),
            Decision::Deny(deny) => Err(denied(&deny)),
            Decision::Ask(ask) => Err(self.unanswered(&ask)),
        }
    }

    /// [`Self::check`] for a call a skill makes with its `allowed-tools` granted: what the mode
    /// alone would ask is allowed when one of the `granted` rules covers it. A deny or ask rule
    /// still wins, as in Claude Code.
    pub fn check_granting(
        &self,
        tool: &str,
        input: &Value,
        granted: &[String],
    ) -> Result<(), String> {
        let live = self.read();
        match live.policy.check(tool, input) {
            Decision::Allow => Ok(()),
            Decision::Deny(deny) => Err(denied(&deny).into_content().text()),
            Decision::Ask(ask)
                if ask.kind() == AskKind::Mode && live.policy.allowed_by(granted, tool, input) =>
            {
                Ok(())
            }
            Decision::Ask(ask) => Err(self.unanswered_text(&ask)),
        }
    }

    /// The skills that need approval before the model loads them.
    pub fn gate_skills(&self, names: Vec<String>) {
        self.write().policy.gate_skills(names);
    }

    /// Whether the model is shown `tool`, which is checked when it is called: the policy allows it,
    /// or it would ask and the `--permission-prompt-tool` can answer.
    pub fn offers(&self, tool: &str) -> bool {
        match self.read().policy.check(tool, &json!({})) {
            Decision::Allow => true,
            Decision::Deny(_) => false,
            Decision::Ask(ask) => {
                matches!(ask.kind(), AskKind::Rule | AskKind::Mode)
                    && !self.audience.can_ask()
                    && self.prompter.get().is_some()
            }
        }
    }

    /// Whether a call that cannot be taken back runs with nobody asked: in `-p`, the mode decides
    /// as for `claude -p`, so `bypassPermissions` runs it (decision `bypass-irreversible`). At
    /// the terminal it is asked in every mode.
    fn runs_unasked(&self, ask: &Ask, mode: Mode) -> bool {
        ask.is_irreversible() && !self.audience.can_ask() && mode == Mode::BypassPermissions
    }

    /// The refusal of a call that would ask and has nobody to ask: plan mode's own, which no
    /// answer settles, or the want of an answer.
    fn unanswered(&self, ask: &Ask) -> Failure {
        let refusal = match ask.kind() {
            AskKind::Plan => Refusal::Mode,
            _ => Refusal::Unanswered,
        };
        Failure::denied(self.unanswered_text(ask), refusal)
    }

    fn unanswered_text(&self, ask: &Ask) -> String {
        let cannot_ask = self.audience.cannot_ask();
        if ask.kind() == AskKind::SandboxEscape {
            format!(
                "{DENIED_PREFIX} {ask}, and {cannot_ask}. No flag grants \
                 sandbox_escape: run the command without dangerouslyDisableSandbox."
            )
        } else if ask.is_irreversible() {
            let note = ask.caution().map_or("", |caution| caution.note());
            format!(
                "{DENIED_PREFIX} {ask} ({note}), and {cannot_ask}. No rule, hook nor prompt tool \
                 grants it: only a person does, or run with --permission-mode bypassPermissions."
            )
        } else if ask.kind() == AskKind::Plan {
            // Claude Code's words, as they are: no rule, flag nor prompt tool lets a file change
            // before the plan is approved. The hosts know the refusal by its `denied` mark.
            format!("{ask}.")
        } else if ask.kind() == AskKind::Secret {
            let rule = ask.settled_by().unwrap_or("Read(//path/of/the/file)");
            format!(
                "{DENIED_PREFIX} {ask}, and {cannot_ask}. Only a rule that names the file allows \
                 it: --allowedTools \"{rule}\", or run with --permission-mode bypassPermissions."
            )
        } else if ask.kind() == AskKind::Protected {
            format!(
                "{DENIED_PREFIX} {ask}, and {cannot_ask}. No allow rule covers a protected \
                 path: leave it alone, or run with --permission-mode bypassPermissions."
            )
        } else {
            format!(
                "{DENIED_PREFIX} {ask}, and {cannot_ask}. \
                 Allow it with --allowedTools or --permission-mode bypassPermissions."
            )
        }
    }
}

impl Permissions {
    /// What the policy decides, with what `PreToolUse` hooks said (`verdict`), then, for a call
    /// that would ask, what `PermissionRequest` hooks or the person answer: the input the tool
    /// runs with. A hook's `allow` skips what the mode alone would ask, not an ask or deny rule
    /// nor a protected path; its `ask` puts a call the policy allows to the person. Relative
    /// paths are where the session's shell is now. Bash gets
    /// `dangerouslyDisableSandbox` set from the policy, so that an excluded command leaves the sandbox and a request the
    /// settings do not allow is ignored. What was decided about the call's security goes with
    /// the admission, whether the call runs or not. A call that could send something out
    /// (`sends`: the tool's own word) after the turn read content from outside goes to the judge
    /// or the person (#72); in `bypassPermissions`, to the judge in mode `on` alone.
    async fn admit(
        &self,
        tool: &str,
        mut input: Value,
        verdict: &ToolVerdict,
        hooks: &CallHooks<'_>,
        sends: bool,
    ) -> Admission {
        let (session, prompt) = CALLER
            .try_with(|caller| (caller.session.clone(), caller.prompt_id.clone()))
            .unwrap_or_default();
        let current = self.dirs.current(&session);
        let mut note = None;
        if matches!(tool, "AskUserQuestion" | "request_user_input") && self.can_ask() {
            hooks.needs_input();
        }
        // The decision is taken before the wait: the lock is never held across it.
        let turn = self.skill_turns.current(&session);
        let (decision, mode, exposed) = {
            let live = self.read();
            let mode = policy_mode(live.mode_of(&session));
            let decision = match turn.allowed().is_empty() && turn.disallowed().is_empty() {
                true => live
                    .policy
                    .check_for(&session, mode, tool, &input, &current),
                false => {
                    let rules = live.policy.turn_rules(turn.allowed(), turn.disallowed());
                    live.policy
                        .check_turn(&session, mode, tool, &input, &current, &rules)
                }
            };
            let exposed = match decision {
                Decision::Allow => {
                    self.exposure
                        .exposed(&session, prompt.as_ref())
                        .and_then(|exposed| {
                            let network = live.policy.network_policy();
                            let dirs = live.policy.working_directories();
                            untrusted::reach(
                                tool,
                                &input,
                                sends,
                                &exposed.known,
                                |host| network.lists(host),
                                |path| untrusted::under(dirs, path),
                                &current,
                            )
                            .map(|reach| format!("{reach}, after content from {}", exposed.source))
                        })
                }
                _ => None,
            };
            (decision, mode, exposed)
        };
        let mut security = Vec::new();
        let decision = match exposed {
            Some(reason) if mode == Mode::BypassPermissions => {
                let ask = Ask::after_untrusted(reason);
                match self.judge_alone(tool, &input, &ask, &current).await {
                    Ok(events) => security = events,
                    Err(refused) => return refused,
                }
                decision
            }
            Some(reason) => Decision::Ask(Ask::after_untrusted(reason)),
            None => decision,
        };
        let decision = match (decision, self.command_hosts(tool, &input)) {
            (Decision::Deny(deny), _) | (_, Decision::Deny(deny)) => Decision::Deny(deny),
            (Decision::Allow, hosts) => hosts,
            (decision, _) => decision,
        };
        let asked = match (decision, verdict) {
            (Decision::Deny(deny), _) => return Admission::of(Err(denied(&deny))),
            (Decision::Ask(ask), _) if self.runs_unasked(&ask, mode) => None,
            (Decision::Ask(ask), ToolVerdict::Allow) if ask.kind() == AskKind::Mode => None,
            (Decision::Ask(ask), _) => Some(ask),
            (Decision::Allow, ToolVerdict::Ask(reason)) => Some(Ask::from_hook(reason.clone())),
            (Decision::Allow, _) => None,
        };
        if let Some(ask) = asked {
            let mut consulted = self.consult(tool, input, &ask, hooks, &current).await;
            security.extend(consulted.take_security());
            match consulted.into_outcome() {
                Ok(admitted) => (input, note) = admitted.into_parts(),
                Err(failure) => return Admission::of(Err(failure)).after(security),
            }
        }
        let live = self.read();
        if tool == "Bash"
            && live.policy.sandbox_active()
            && let Some(fields) = input.as_object().map(|_| live.policy.bash_run(&input))
        {
            let unsandboxed = fields == Confinement::Unsandboxed;
            input["dangerouslyDisableSandbox"] = Value::Bool(unsandboxed);
            if unsandboxed {
                security.push(SecurityEvent::Unsandboxed(seen(tool)));
            }
        }
        Admission::of(Ok(Admitted { input, note })).after(security)
    }

    /// What the `allowed_domains` of a Bash or Monitor call ask for, when the sandbox runs it.
    fn command_hosts(&self, tool: &str, input: &Value) -> Decision {
        let hosts: Vec<String> = match input.get("allowed_domains").and_then(Value::as_array) {
            Some(list) if matches!(tool, "Bash" | "Monitor") => list
                .iter()
                .filter_map(|host| host.as_str().map(str::to_owned))
                .collect(),
            _ => return Decision::Allow,
        };
        let live = self.read();
        match live.policy.sandbox_active() {
            true => live.policy.network_policy().command_hosts(&hosts),
            false => Decision::Allow,
        }
    }

    /// Puts a call that would ask to `PermissionRequest` hooks first, as Claude Code does, then to
    /// the person when there is one, else to the prompt tool, and returns the input it runs with.
    /// A run outside the sandbox goes to the person alone (ADR 0010): no hook nor prompt tool
    /// grants `sandbox_escape`, and nobody there means it is refused. The judge's opinion in mode
    /// `on`, and who allowed the call, go with the admission.
    async fn consult(
        &self,
        tool: &str,
        input: Value,
        ask: &Ask,
        hooks: &CallHooks<'_>,
        current: &Path,
    ) -> Admission {
        if ask.kind() == AskKind::SandboxEscape || ask.is_irreversible() {
            return match self.audience.can_ask() {
                true => Admission::granted(
                    self.ask_person(tool, input, ask, None, None, current).await,
                    tool,
                    Grantor::Person,
                ),
                false => Admission::of(Err(self.unanswered(ask))),
            };
        }
        // The rule the person would be offered, which the hooks are told of too: for a file that
        // looks like it holds secrets, the one that names it, which consents for the project.
        let rule = match ask.kind() {
            AskKind::Protected | AskKind::Plan | AskKind::Irreversible | AskKind::Untrusted => None,
            AskKind::Secret => ask.settled_by().map(str::to_owned),
            _ => rule_for(tool, &input, &self.cwd),
        };
        if hooks.listens(HookEvent::PermissionRequest) {
            match hooks
                .permission_request(tool, &input, rule.as_deref())
                .await
            {
                Some(RequestVerdict::Allow {
                    updated_input,
                    updated_permissions,
                }) => {
                    self.apply_updates(&updated_permissions);
                    let outcome = match updated_input {
                        None => Ok(Admitted::asked(input)),
                        Some(updated) => self
                            .recheck_hook(tool, updated, ask, current)
                            .map(Admitted::asked),
                    };
                    return Admission::granted(outcome, tool, Grantor::Hook);
                }
                Some(RequestVerdict::Deny { message, .. }) => {
                    let text = match message.trim() {
                        "" => format!(
                            "{DENIED_PREFIX} a PermissionRequest hook denied this {tool} call."
                        ),
                        message => format!("{DENIED_PREFIX} {message}"),
                    };
                    return Admission::of(Err(Failure::denied(text, Refusal::Hook)));
                }
                None => {}
            }
        }
        if matches!(ask.kind(), AskKind::Mode | AskKind::Untrusted) {
            hooks.permission_prompt(tool);
        }
        // What no rule settles goes to the judge first: in mode `on` it decides or refers, in
        // `shadow` it runs beside the question.
        let mut opinion = None;
        let mut shadow = None;
        let mut security = Vec::new();
        // A call the person approved in the tab of the blocked calls goes, that exact one.
        if matches!(ask.kind(), AskKind::Mode | AskKind::Untrusted)
            && self.blocked.granted(tool, &input)
        {
            let outcome = Ok(Admitted::asked(input));
            return Admission::granted(outcome, tool, Grantor::Person);
        }
        if matches!(ask.kind(), AskKind::Mode | AskKind::Untrusted)
            && let Some(zone) = self.judge.get()
        {
            let caller = CALLER.try_with(Clone::clone).unwrap_or_default();
            let call = JudgedCall::new(tool, input.clone(), ask.reason(), current, &caller);
            let ruling = match zone
                .consult(
                    call,
                    self.audience.can_ask(),
                    self.mode() == PermissionMode::Auto && !self.injection_marked(),
                )
                .await
            {
                Consulted::Ruled(ruling, event) => {
                    security.extend(event);
                    Some(ruling)
                }
                Consulted::Shadowed(running) => {
                    shadow = Some(running);
                    None
                }
                Consulted::Nothing => None,
            };
            match ruling {
                Some(Ruling::Allow) => {
                    return Admission::of(Ok(Admitted::asked(input))).after(security);
                }
                Some(Ruling::Deny(reason)) => {
                    self.blocked.record(tool, &input, &reason);
                    let text = denial_text(tool, &reason);
                    let refused = Failure::denied(text, Refusal::Judge { reason });
                    return Admission::of(Err(refused)).after(security);
                }
                Some(Ruling::Ask(said)) => opinion = said,
                None => {}
            }
        }
        let answered = self.answer(tool, input, ask, rule, opinion, current).await;
        if let Some(shadow) = shadow {
            shadow.beside(match answered.is_ok() {
                true => Answered::Allow,
                false => Answered::Deny,
            });
        }
        let by = match self.audience.can_ask() {
            true => Grantor::Person,
            false => Grantor::PromptTool,
        };
        Admission::granted(answered, tool, by).after(security)
    }

    /// In `bypassPermissions`, nobody is asked: a call that could send something out after
    /// content from outside goes to the judge in mode `on` alone, whose refusal stops it (L8-4).
    /// Its opinion, or nothing; the admission of the refusal.
    async fn judge_alone(
        &self,
        tool: &str,
        input: &Value,
        ask: &Ask,
        current: &Path,
    ) -> Result<Vec<SecurityEvent>, Admission> {
        let Some(zone) = self.judge.get() else {
            return Ok(Vec::new());
        };
        let caller = CALLER.try_with(Clone::clone).unwrap_or_default();
        let call = JudgedCall::new(tool, input.clone(), ask.reason(), current, &caller);
        match zone.consult(call, false, false).await {
            Consulted::Ruled(Ruling::Deny(reason), event) => {
                self.blocked.record(tool, input, &reason);
                let text = denial_text(tool, &reason);
                let refused = Failure::denied(text, Refusal::Judge { reason });
                Err(Admission::of(Err(refused)).after(event))
            }
            Consulted::Ruled(_, event) => Ok(event.into_iter().collect()),
            Consulted::Shadowed(_) | Consulted::Nothing => Ok(Vec::new()),
        }
    }

    /// The call of `tool` ran: it reached `hosts`, and brought content from `outside` into the
    /// turn, which the event says.
    fn exposed_to(
        &self,
        tool: &str,
        outside: Option<String>,
        hosts: Vec<String>,
    ) -> Option<SecurityEvent> {
        let (session, prompt) = CALLER
            .try_with(|caller| (caller.session.clone(), caller.prompt_id.clone()))
            .unwrap_or_default();
        for host in hosts {
            self.exposure.reached(&session, host);
        }
        let outside = outside?;
        self.exposure
            .read_from(&session, prompt.as_ref(), outside.clone());
        Some(SecurityEvent::Untrusted(UntrustedContent::new(
            seen(tool),
            &outside,
        )))
    }

    /// The answer of the prompt tool, or of the person, told the judge's `opinion` when it
    /// referred the call.
    async fn answer(
        &self,
        tool: &str,
        input: Value,
        ask: &Ask,
        rule: Option<String>,
        opinion: Option<String>,
        current: &Path,
    ) -> Result<Admitted, Failure> {
        if !self.audience.can_ask() {
            // No answer of the prompt tool settles a protected path, nor a change in plan mode.
            return match self.prompter.get() {
                Some(prompter) if !matches!(ask.kind(), AskKind::Protected | AskKind::Plan) => {
                    let granted = prompter
                        .ask(tool, input.clone(), rule.as_deref(), ask.reason())
                        .await
                        .map_err(|text| Failure::denied(text, Refusal::PromptTool))?;
                    self.apply_updates(&granted.updates);
                    self.recheck(tool, &input, granted.input)
                        .map(Admitted::asked)
                }
                _ => Err(self.unanswered(ask)),
            };
        }
        // An allow rule would not stop the question for a protected path, nor in plan mode: none
        // is offered.
        self.ask_person(tool, input, ask, rule, opinion, current)
            .await
    }

    /// Puts the call to the person, offering `rule` to allow its kind from now on, with the
    /// judge's `opinion` beside the reason.
    async fn ask_person(
        &self,
        tool: &str,
        input: Value,
        ask: &Ask,
        rule: Option<String>,
        opinion: Option<String>,
        current: &Path,
    ) -> Result<Admitted, Failure> {
        let reason = match opinion {
            Some(opinion) => format!("{} · judge: {opinion}", ask.reason()),
            None => ask.reason().to_owned(),
        };
        let question = Question {
            tool: tool.to_owned(),
            agent: None,
            topic: Topic::Call {
                summary: summarize(tool, &input),
                reason,
                rule,
                caution: ask.caution().map(|caution| tmrw_tools::Caution {
                    note: caution.note().to_owned(),
                    irreversible: caution.is_irreversible(),
                }),
            },
        };
        let shown = self
            .ide
            .get()
            .and_then(|ide| ide.propose(tool, &input, current));
        let answer = match shown {
            None => ask_user(question).await,
            // The first to answer, the IDE or the screen, settles the call; the tab closes.
            Some(shown) => {
                let answer = tokio::select! {
                    answer = ask_user(question) => answer,
                    Some(verdict) = shown.open() => Some(match verdict {
                        super::ide_diff::Verdict::Accepted(updated_input) => {
                            Answer::Edited { updated_input }
                        }
                        super::ide_diff::Verdict::Rejected => Answer::Deny { instruction: None },
                    }),
                };
                shown.close();
                answer
            }
        };
        match answer {
            None => Err(self.unanswered(ask)),
            Some(Answer::Allow) => Ok(Admitted::asked(input)),
            Some(Answer::Edited { updated_input }) if updated_input == input => {
                Ok(Admitted::asked(input))
            }
            // The person answered for this call: what they wrote is checked as a hook's input is,
            // by the policy alone; the PreToolUse hooks already ran on the call.
            Some(Answer::Edited { updated_input }) => self
                .recheck_as(tool, updated_input, ask, current, Rewriter::Person)
                .map(|updated| Admitted::edited(tool, updated)),
            // A call takes no mode to work in: the desk refuses such an answer already.
            Some(Answer::AllowIn { .. }) => Err(declined(tool, None)),
            Some(Answer::Deny { instruction }) => Err(declined(tool, instruction.as_deref())),
            // Answers to questions with choices allow no call.
            Some(Answer::Replied { .. }) => Err(declined(tool, None)),
        }
    }

    /// The input a `PermissionRequest` hook allowed in place of the call's, checked again: the
    /// hook answered the question `asked`, not another. A deny rule refuses it, as does a run
    /// outside the sandbox, which no answer grants, or a protected path that the call did not
    /// touch.
    fn recheck_hook(
        &self,
        tool: &str,
        updated: Value,
        asked: &Ask,
        current: &Path,
    ) -> Result<Value, Failure> {
        self.recheck_as(tool, updated, asked, current, Rewriter::Hook)
    }

    /// [`Self::recheck_hook`], for the input `by` rewrote.
    fn recheck_as(
        &self,
        tool: &str,
        updated: Value,
        asked: &Ask,
        current: &Path,
        by: Rewriter,
    ) -> Result<Value, Failure> {
        let session = CALLER
            .try_with(|caller| caller.session.clone())
            .unwrap_or_default();
        let decision = {
            let live = self.read();
            let mode = policy_mode(live.mode_of(&session));
            live.policy
                .check_for(&session, mode, tool, &updated, current)
        };
        match decision {
            Decision::Deny(deny) => Err(denied(&deny)),
            // In plan mode a hook's input is held like any other change: the hook answered for
            // the call, not for another write.
            Decision::Ask(ask)
                if ask.kind() == AskKind::SandboxEscape
                    || ask.kind() == AskKind::Plan
                    || (ask.is_irreversible() && !asked.is_irreversible())
                    || (ask.kind() == AskKind::Protected && asked.kind() != AskKind::Protected) =>
            {
                Err(Failure::denied(
                    format!(
                        "{DENIED_PREFIX} the input {} gave this {tool} call needs more than {} \
                         was asked: {ask}.",
                        by.giver(),
                        by.asked()
                    ),
                    by.refusal(),
                ))
            }
            _ => Ok(updated),
        }
    }

    /// Applies the `updatedPermissions` of a `PermissionRequest` hook that allowed a call:
    /// `addRules` for the session, saved in the local settings for an allow rule meant to last,
    /// `setMode` and `addDirectories`.
    fn apply_updates(&self, updates: &[PermissionUpdate]) {
        for update in updates {
            match update {
                PermissionUpdate::AddRules {
                    behavior,
                    rules,
                    lasting,
                } => {
                    let behavior = match behavior {
                        RuleBehavior::Allow => Behavior::Allow,
                        RuleBehavior::Ask => Behavior::Ask,
                        RuleBehavior::Deny => Behavior::Deny,
                    };
                    self.write().policy.add_rules(behavior, rules);
                    if behavior == Behavior::Allow && *lasting {
                        // A rule that opens a host would be left out of the project's file.
                        for rule in rules.iter().filter(|rule| !Policy::opens_hosts(rule)) {
                            let _ = self.local.allow(rule);
                        }
                    }
                }
                PermissionUpdate::SetMode(mode) => {
                    let Ok(mode) = PermissionMode::from_str(mode, false) else {
                        continue;
                    };
                    let mut live = self.write();
                    // Bypass only when the session was started with it available.
                    if mode == PermissionMode::BypassPermissions
                        && !live.bypass_offered
                        && live.mode != PermissionMode::BypassPermissions
                    {
                        continue;
                    }
                    live.switch(mode);
                }
                PermissionUpdate::AddDirectories(directories) => {
                    self.add_directories(directories.iter().map(Path::new));
                }
            }
        }
    }
}

impl Permissions {
    /// An input the prompt tool changed is checked again: it runs only if the policy allows it as
    /// it is now, so that an `updatedInput` cannot carry a call the rules refuse (ADR 0010).
    fn recheck(&self, tool: &str, asked: &Value, updated: Value) -> Result<Value, Failure> {
        if updated == *asked {
            return Ok(updated);
        }
        self.decide(tool, &updated).map(|()| updated)
    }
}

/// The input a call runs with once admitted, and what the model is told of it after the result.
#[derive(Debug)]
pub(crate) struct Admitted {
    input: Value,
    /// The person rewrote the input before allowing the call.
    note: Option<String>,
}

impl Admitted {
    /// The call runs as it was asked, or as a hook or the prompt tool rewrote it.
    fn asked(input: Value) -> Self {
        Self { input, note: None }
    }

    /// The person rewrote the input of the `tool` call before allowing it: the model is told it
    /// ran with theirs.
    fn edited(tool: &str, input: Value) -> Self {
        let note = format!(
            "The user edited this {tool} call before allowing it: it ran with their input, not \
             yours. The input it ran with: {input}"
        );
        Self {
            input,
            note: Some(note),
        }
    }

    /// The input, and the note for the model.
    fn into_parts(self) -> (Value, Option<String>) {
        (self.input, self.note)
    }

    /// The input the call runs with, its note for the model among the `reminders` that follow
    /// the result.
    pub(crate) fn told(self, reminders: &mut Vec<String>) -> Value {
        reminders.extend(self.note);
        self.input
    }
}

/// What admitting a call came to, and what was decided about its security on the way, for the
/// host and the journal: the judge's opinion, who allowed it, a run outside the sandbox.
#[derive(Debug)]
pub(crate) struct Admission {
    outcome: Result<Admitted, Failure>,
    security: Vec<SecurityEvent>,
}

impl Admission {
    fn of(outcome: Result<Admitted, Failure>) -> Self {
        Self {
            outcome,
            security: Vec::new(),
        }
    }

    /// `outcome`, of a call that would have asked: `by` allowed it when it runs.
    fn granted(outcome: Result<Admitted, Failure>, tool: &str, by: Grantor) -> Self {
        let granted = outcome.is_ok();
        let admission = Self::of(outcome);
        match granted {
            true => admission.after([SecurityEvent::Granted(CallGranted::new(seen(tool), by))]),
            false => admission,
        }
    }

    /// The admission, with `earlier` decided before what it holds.
    fn after(self, earlier: impl IntoIterator<Item = SecurityEvent>) -> Self {
        let mut security: Vec<_> = earlier.into_iter().collect();
        security.extend(self.security);
        Self { security, ..self }
    }

    /// What was decided about the call's security, taken out.
    fn take_security(&mut self) -> Vec<SecurityEvent> {
        std::mem::take(&mut self.security)
    }

    fn into_outcome(self) -> Result<Admitted, Failure> {
        self.outcome
    }
}

/// The call of the current task, as the security events name it.
/// tmrw's own token files, hidden from the sandboxed commands: the login file and the folder of
/// the named accounts' tokens.
fn tmrw_secrets() -> Vec<PathBuf> {
    tmrw_config::Dirs::from_env()
        .map(|dirs| vec![dirs.data().join("auth.json"), dirs.accounts_dir()])
        .unwrap_or_default()
}

fn seen(tool: &str) -> CallSeen {
    let id = CALLER.try_with(|caller| caller.call.clone());
    CallSeen::new(tool, id.as_deref().unwrap_or_default())
}

/// Who rewrote the input of a call it allowed.
#[derive(Debug, Clone, Copy)]
enum Rewriter {
    Hook,
    Person,
}

impl Rewriter {
    fn giver(self) -> &'static str {
        match self {
            Self::Hook => "a PermissionRequest hook",
            Self::Person => "the user",
        }
    }

    fn asked(self) -> &'static str {
        match self {
            Self::Hook => "the hook",
            Self::Person => "the user",
        }
    }

    fn refusal(self) -> Refusal {
        match self {
            Self::Hook => Refusal::Hook,
            Self::Person => Refusal::Person,
        }
    }
}

/// The refusal of a call the policy denied, with what denied it.
fn denied(deny: &Deny) -> Failure {
    let refusal = match deny.cause() {
        DenyCause::Rule { rule, file } => Refusal::Rule {
            rule: rule.clone(),
            file: file.clone(),
        },
        DenyCause::Mode => Refusal::Mode,
        DenyCause::Sandbox => Refusal::Sandbox,
        DenyCause::Policy => Refusal::Policy,
    };
    Failure::denied(format!("{DENIED_PREFIX} {deny}."), refusal)
}

/// What the model reads when the person says no.
fn declined(tool: &str, instruction: Option<&str>) -> Failure {
    let text = match instruction.map(str::trim).filter(|text| !text.is_empty()) {
        Some(text) => format!(
            "{DENIED_PREFIX} the user declined this {tool} call and said what to do instead: {text}"
        ),
        None => format!(
            "{DENIED_PREFIX} the user declined this {tool} call. Do not repeat it as it is: \
             try another approach or ask the user what to do."
        ),
    };
    Failure::denied(text, Refusal::Person)
}

/// What a tool did, for the `PostToolUse` hooks: its result, the files a command changed, and
/// when it started.
struct Ran<'a> {
    result: Result<ToolContent, Failure>,
    edits: Option<&'a BashEditDiff>,
    started: Instant,
}

#[cfg(test)]
impl Permissions {
    /// Permissions without the settings files of the machine running the tests, for the tests
    /// of other modules.
    pub(crate) fn bare(dir: &Path, mode: PermissionMode, audience: Audience) -> Self {
        let policy = Policy::new(policy_mode(mode), dir, None);
        Self::with_flags(policy, mode, &[], &[], audience, dir)
    }

    /// What the policy decides for a call of `session`, before any question.
    pub(crate) fn check_as(&self, session: &str, tool: &str, input: &Value) -> Result<(), String> {
        let live = self.read();
        let mode = policy_mode(live.mode_of(session));
        let root = self.dirs.root(session);
        match live.policy.check_for(session, mode, tool, input, &root) {
            Decision::Allow => Ok(()),
            Decision::Deny(deny) => Err(denied(&deny).into_content().text()),
            Decision::Ask(ask) => Err(self.unanswered_text(&ask)),
        }
    }
}

/// Whether the user's `tmrw.jsonc` in `dir` keeps the accord to the auto mode.
fn auto_accepted_in(dir: &Path) -> bool {
    tmrw_policy::SettingsFiles::read_user_tmrw(dir)
        .files()
        .first()
        .and_then(|file| serde_json::from_str::<serde_json::Value>(file.json()).ok())
        .is_some_and(|json| {
            json.pointer("/autoMode/accepted") == Some(&serde_json::Value::Bool(true))
        })
}

/// `manual` is Claude Code's name for `default`; `auto` has no classifier yet, so it asks.
fn policy_mode(mode: PermissionMode) -> Mode {
    match mode {
        PermissionMode::Default | PermissionMode::Manual | PermissionMode::Auto => Mode::Default,
        PermissionMode::AcceptEdits => Mode::AcceptEdits,
        PermissionMode::BypassPermissions => Mode::BypassPermissions,
        PermissionMode::DontAsk => Mode::DontAsk,
        PermissionMode::Plan => Mode::Plan,
    }
}

impl tmrw_hooks::ModeSource for Permissions {
    /// The mode of the conversation as hooks read it: `manual` is `default` there.
    fn permission_mode(&self, conversation: Option<&str>) -> &'static str {
        let live = self.read();
        let mode = conversation.map_or(live.mode, |conversation| live.mode_of(conversation));
        match mode {
            PermissionMode::Manual => PermissionMode::Default.name(),
            mode => mode.name(),
        }
    }
}

impl tmrw_tools::LateOutput for Guard {
    /// The `PostToolUse` hooks on a `REPL` script that ended after it was dispatched; their
    /// answer has no call left to change.
    fn ended(
        &self,
        caller: tmrw_tools::Caller,
        input: Value,
        output: String,
    ) -> BoxFuture<'static, ()> {
        let hooks = self.hooks.clone();
        Box::pin(async move {
            let call = hooks.for_call(caller, None);
            if call.listens(HookEvent::PostToolUse) {
                let started = Instant::now();
                call.post_tool_use("REPL", &input, &output.into(), None, started.elapsed())
                    .await;
            }
        })
    }
}

/// What every tool call goes through: the permissions and the hooks of the session.
#[derive(Debug, Clone)]
pub struct Guard {
    permissions: Permissions,
    hooks: ToolHooks,
}

impl Guard {
    pub fn new(permissions: &Permissions, hooks: ToolHooks) -> Self {
        Self {
            permissions: permissions.clone(),
            hooks,
        }
    }

    pub fn permissions(&self) -> &Permissions {
        &self.permissions
    }

    /// The hooks of the settings, which the core fires around prompts and turns.
    pub fn hooks(&self) -> &tmrw_hooks::Hooks {
        self.hooks.hooks()
    }
}

/// Wraps a tool so that every call goes through the protocol of Claude Code: `PreToolUse`
/// hooks, the permissions (and `PermissionRequest` hooks for a call that would ask), the tool,
/// then `PostToolUse` or `PostToolUseFailure` hooks.
pub struct Guarded {
    inner: Box<dyn Tool>,
    guard: Guard,
}

impl Guarded {
    pub fn new(inner: impl Tool + 'static, guard: &Guard) -> Self {
        Self {
            inner: Box::new(inner),
            guard: guard.clone(),
        }
    }

    /// `PreToolUse` hooks: their verdict, the input they give the call, and their context for the
    /// model. A hook that denies ends the call here. Beside it, why a hook ends the turn
    /// (`continue: false`).
    async fn pre_tool_use(
        &self,
        hooks: &CallHooks<'_>,
        name: &str,
        input: Value,
    ) -> (
        Result<(ToolVerdict, Value, Vec<String>), Failure>,
        Option<String>,
    ) {
        if !hooks.listens(HookEvent::PreToolUse) {
            return (Ok((ToolVerdict::None, input, Vec::new())), None);
        }
        let outcome = hooks.pre_tool_use(name, &input).await;
        let stop = outcome.stop().map(str::to_owned);
        let admitted = match outcome.tool_verdict() {
            ToolVerdict::Deny(message) => Err(Failure::denied(message, Refusal::Hook)),
            // `-p` hands the call over to resume it later; elsewhere it goes through the
            // permission flow, as Claude Code does in interactive mode.
            ToolVerdict::Defer => Ok((ToolVerdict::Defer, input, outcome.reminders())),
            verdict => {
                let input = outcome.updated_input().cloned().unwrap_or(input);
                Ok((verdict, input, outcome.reminders()))
            }
        };
        (admitted, stop)
    }

    /// `PostToolUse` or `PostToolUseFailure` hooks on what the tool did: the output a hook
    /// replaces it with, and their reminders after it. A refusal fires neither. The hooks read
    /// the files the call changed in `edits`.
    async fn post_tool_use(
        hooks: &CallHooks<'_>,
        name: &str,
        input: Option<Value>,
        Ran {
            result,
            edits,
            started,
        }: Ran<'_>,
        mut reminders: Vec<String>,
        stop: &mut Option<String>,
    ) -> Result<ToolContent, Failure> {
        let duration = started.elapsed();
        match result {
            Ok(content)
                if let Some(input) = &input
                    && hooks.listens(HookEvent::PostToolUse) =>
            {
                let outcome = hooks
                    .post_tool_use(name, input, &content, edits, duration)
                    .await;
                if stop.is_none() {
                    *stop = outcome.stop().map(str::to_owned);
                }
                let content = outcome
                    .updated_output()
                    .and_then(replaced_output)
                    .unwrap_or(content);
                reminders.extend(outcome.reminders());
                Ok(with_reminders(content, reminders))
            }
            Err(failure)
                if let Some(input) = &input
                    && !failure.is_denied()
                    && hooks.listens(HookEvent::PostToolUseFailure) =>
            {
                let error = failure.content().text();
                let outcome = hooks
                    .post_tool_use_failure(name, input, &error, duration)
                    .await;
                if stop.is_none() {
                    *stop = outcome.stop().map(str::to_owned);
                }
                reminders.extend(outcome.reminders());
                Err(Failure::error(with_reminders(
                    failure.into_content(),
                    reminders,
                )))
            }
            Ok(content) => Ok(with_reminders(content, reminders)),
            Err(failure) if failure.is_denied() => Err(failure),
            Err(failure) => Err(Failure::error(with_reminders(
                failure.into_content(),
                reminders,
            ))),
        }
    }
}

impl Tool for Guarded {
    fn spec(&self) -> ToolSpec {
        self.inner.spec()
    }

    fn concurrent(&self) -> bool {
        self.inner.concurrent()
    }

    fn ends_turn(&self) -> bool {
        self.inner.ends_turn()
    }

    fn output_limit(&self, input: &Value) -> OutputLimit {
        self.inner.output_limit(input)
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            self.call_content(input)
                .await
                .map(|content| content.text())
                .map_err(|failure| failure.into_content().text())
        })
    }

    fn call_content(&self, input: Value) -> BoxFuture<'_, Result<ToolContent, Failure>> {
        Box::pin(async move { self.call_reported(input).await.into_result() })
    }

    /// A refusal is a [`Failure::denied`]: the event says so, and nobody reads the text for it.
    fn call_reported(&self, input: Value) -> ReportedCall<'_> {
        ReportedCall::reported(Box::pin(async move {
            let name = self.inner.spec().name;
            let (caller, cwd) = match self.guard.hooks.listens_to_tools() {
                true => {
                    let caller = CALLER.try_with(Clone::clone).unwrap_or_default();
                    let cwd = self.guard.permissions.dirs.current(&caller.session);
                    (caller, Some(cwd))
                }
                false => (Caller::default(), None),
            };
            let hooks = self.guard.hooks.for_call(caller, cwd);
            let main = CALLER.try_with(|caller| caller.depth == 0).unwrap_or(true);
            let (admitted, mut stop) = self.pre_tool_use(&hooks, &name, input).await;
            let (verdict, input, mut reminders) = match admitted {
                Ok((ToolVerdict::Defer, _, _))
                    if main && self.guard.permissions.audience != Audience::Terminal =>
                {
                    return Reported::deferred().with_stop(stop);
                }
                Ok((ToolVerdict::Defer, input, reminders)) => (ToolVerdict::None, input, reminders),
                Ok(admitted) => admitted,
                Err(refusal) => return Reported::new(Err(refusal)).with_stop(stop),
            };
            let permissions = &self.guard.permissions;
            // What the hooks after the call read: the input before the sandbox flag is set.
            let asked_escape = input.get(SANDBOX_FLAG).cloned();
            // What a `PermissionDenied` hook reads, kept only when one listens.
            let asked = hooks
                .listens(HookEvent::PermissionDenied)
                .then(|| input.clone());
            let mut admission = permissions
                .admit(&name, input, &verdict, &hooks, self.inner.sends_out())
                .await;
            let mut decided = admission.take_security();
            let input = match admission.into_outcome() {
                Ok(admitted) => admitted.told(&mut reminders),
                Err(refusal) => {
                    let refusal = match refusal.refusal() {
                        Some(Refusal::Judge { reason }) if let Some(asked) = &asked => {
                            let told = hooks.permission_denied(&name, asked, reason).await;
                            let (content, refusal) = refusal.into_parts();
                            Failure::denied(
                                with_reminders(content, told),
                                refusal.unwrap_or(Refusal::Hook),
                            )
                        }
                        _ => refusal,
                    };
                    return Reported::new(Err(refusal))
                        .with_security(decided)
                        .with_stop(stop);
                }
            };
            if matches!(name.as_str(), "Bash" | "Monitor") {
                permissions.listen_for_hosts();
            }
            // The input is kept for the hooks that read it after the call, only when there are.
            let kept = [HookEvent::PostToolUse, HookEvent::PostToolUseFailure]
                .into_iter()
                .any(|event| hooks.listens(event))
                .then(|| without_injected_flag(&input, asked_escape));
            // Where the main conversation's shell was, when a `CwdChanged` hook would hear it move.
            let moving = (name == "Bash" && self.guard.hooks.listens(HookEvent::CwdChanged))
                .then(|| {
                    CALLER.try_with(|caller| (caller.depth == 0).then(|| caller.session.clone()))
                })
                .and_then(Result::ok)
                .flatten()
                .map(|session| {
                    let before = permissions.dirs.current(&session);
                    (session, before)
                });
            let started = Instant::now();
            let outside = untrusted::source(&name, &input);
            let hosts = untrusted::reached_hosts(&name, &input);
            let mut reported = self.inner.call_reported(input).await;
            decided.extend(reported.take_security());
            if reported.result().is_ok() {
                decided.extend(permissions.exposed_to(&name, outside, hosts));
            }
            let edits = reported.take_edits();
            let result = match reported.into_result() {
                Ok(content) => Ok(permissions.screened(&name, content).await),
                failed => failed,
            };
            let result = match result {
                // A command the sandbox kept off the network is a refused request.
                Err(failure)
                    if name == "Bash"
                        && failure
                            .content()
                            .text()
                            .contains(tmrw_sandbox::NETWORK_REFUSED) =>
                {
                    Err(Failure::denied(
                        format!("{DENIED_PREFIX} {}", failure.content().text()),
                        Refusal::Sandbox,
                    ))
                }
                other => other,
            };
            if let Some((session, before)) = moving {
                let after = permissions.dirs.current(&session);
                if after != before {
                    cwd_changed(self.guard.hooks.hooks(), &session, &before, &after).await;
                }
            }
            let result = Self::post_tool_use(
                &hooks,
                &name,
                kept,
                Ran {
                    result,
                    edits: edits.as_ref(),
                    started,
                },
                reminders,
                &mut stop,
            )
            .await;
            Reported::new(result)
                .with_edits(edits)
                .with_security(decided)
                .with_stop(stop)
        }))
    }
}

/// The field of a Bash call that asks to run outside the sandbox, which the permissions set.
const SANDBOX_FLAG: &str = "dangerouslyDisableSandbox";

/// `input` with the sandbox flag as the call had it before the permissions set it.
fn without_injected_flag(input: &Value, asked: Option<Value>) -> Value {
    let mut input = input.clone();
    if let Some(fields) = input.as_object_mut() {
        match asked {
            Some(asked) => fields.insert(SANDBOX_FLAG.to_owned(), asked),
            None => fields.remove(SANDBOX_FLAG),
        };
    }
    input
}

/// The sandbox rules the sandbox leaves out, as warnings.
struct IgnoredRules(Vec<String>);

impl IgnoredRules {
    /// Starts from the rules the policy could not turn into a path.
    fn of(unapplied: &[String]) -> Self {
        Self(
            unapplied
                .iter()
                .map(|rule| format!("sandbox rule {rule}"))
                .collect(),
        )
    }

    /// The absolute paths of the rules of `setting`, noting the others.
    fn keep(&mut self, setting: &str, paths: &[PathBuf]) -> Vec<PathBuf> {
        let (absolute, relative): (Vec<_>, Vec<_>) =
            paths.iter().cloned().partition(|path| path.is_absolute());
        self.0.extend(relative.into_iter().map(|path| {
            format!(
                "sandbox rule {setting} `{}` is ignored: it is not an absolute path",
                path.display()
            )
        }));
        absolute
    }

    fn into_warnings(self) -> Vec<String> {
        self.0
    }
}

/// What `/permissions` says once a rule is added.
fn added(rule: &str, key: &str, scope: RuleScope, file: Option<&Path>) -> String {
    match (scope, file) {
        (RuleScope::Session, _) | (_, None) => {
            format!("Added {rule} to the {key} rules of this session")
        }
        (_, Some(file)) => format!("Added {rule} to the {key} rules of {}", file.display()),
    }
}

/// What the model reads of a call the classifier refused, as Claude Code 2.1.330 words it.
fn denial_text(tool: &str, reason: &str) -> String {
    format!(
        "{DENIED_PREFIX} the auto mode classifier denied this {tool} call. Reason: {reason}. If \
         you have other tasks that do not depend on this action, continue working on those. Do \
         not try to get around this denial with another tool or command that has the same effect; \
         stop and tell the user what you needed instead."
    )
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use serde_json::json;
    use tmrw_tools::{APPROVER, Approver};

    use super::*;

    const CWD: &str = "/work/app";

    /// Without the settings files of the machine running the tests.
    fn permissions(mode: PermissionMode, allow: &[&str], deny: &[&str]) -> Permissions {
        let owned = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let policy = Policy::new(policy_mode(mode), Path::new(CWD), None);
        Permissions::with_flags(
            policy,
            mode,
            &owned(allow),
            &owned(deny),
            Audience::Headless,
            Path::new(CWD),
        )
    }

    fn bash(command: &str) -> Value {
        json!({ "command": command })
    }

    #[test]
    fn a_subagent_checks_its_calls_in_its_own_mode_which_hooks_read_too() {
        use tmrw_hooks::ModeSource;
        let p = permissions(PermissionMode::Default, &[], &[]);
        p.spawn("editor", "main", Some("acceptEdits"));
        p.spawn("helper", "editor", None);
        p.spawn("root", "main", Some("bypassPermissions"));
        let edit = json!({ "file_path": "/work/app/a.rs" });
        assert!(p.check_as("main", "Edit", &edit).is_err());
        assert!(p.check_as("editor", "Edit", &edit).is_ok());
        assert!(p.check_as("helper", "Edit", &edit).is_ok(), "inherited");
        assert!(p.check_as("root", "Edit", &edit).is_err(), "not granted");
        assert_eq!(p.permission_mode(Some("editor")), "acceptEdits");
        assert_eq!(p.permission_mode(None), "default");
        p.enter_plan();
        assert!(
            p.check_as("editor", "Edit", &edit).is_err(),
            "the parent plans"
        );
        assert_eq!(p.permission_mode(Some("helper")), "plan");
        assert_eq!(p.mode(), PermissionMode::Plan);
    }

    #[test]
    fn default_mode_reads_the_working_directory_and_refuses_the_rest() {
        let p = permissions(PermissionMode::Default, &[], &[]);
        assert!(p.check("Read", &json!({ "file_path": "a.txt" })).is_ok());
        assert!(p.check("Glob", &json!({ "pattern": "*.rs" })).is_ok());
        assert!(p.check("Grep", &json!({ "pattern": "x" })).is_ok());
        let refusal = p.check("Bash", &bash("npm test")).unwrap_err();
        assert!(refusal.starts_with(DENIED_PREFIX), "{refusal}");
        assert!(refusal.contains("cannot ask"), "{refusal}");
        assert!(
            p.check("Read", &json!({ "file_path": "/etc/passwd" }))
                .is_err()
        );
    }

    #[test]
    fn allowed_tools_open_a_tool_or_a_command_prefix() {
        let p = permissions(PermissionMode::Default, &["Bash(git log:*)"], &[]);
        assert!(p.check("Bash", &bash("git log")).is_ok());
        assert!(p.check("Bash", &bash("git log --oneline -3")).is_ok());
        assert!(p.check("Bash", &bash("git logger")).is_err());
        assert!(p.check("Bash", &bash("git push")).is_err());
        assert!(p.check("Bash", &bash("git log && rm -rf x")).is_err());
        assert!(p.check("Bash", &bash("git log $(rm x)")).is_err());
        assert!(p.check("Bash", &bash("git log `rm x`")).is_err());
        assert!(p.check("Bash", &bash("git log | sh")).is_err());
        let whole = permissions(PermissionMode::Default, &["Bash"], &[]);
        assert!(whole.check("Bash", &bash("anything")).is_ok());
    }

    #[test]
    fn allowed_tools_split_on_commas_and_spaces_outside_parentheses() {
        let p = permissions(
            PermissionMode::Default,
            &["Bash(git log:*), Bash(npm run *) Edit"],
            &[],
        );
        assert!(p.check("Bash", &bash("git log")).is_ok());
        assert!(p.check("Bash", &bash("npm run build")).is_ok());
        assert!(p.check("Edit", &json!({ "file_path": "a" })).is_ok());
    }

    #[test]
    fn wildcards_match_inside_a_command() {
        let p = permissions(PermissionMode::Default, &["Bash(npm run *)"], &[]);
        assert!(p.check("Bash", &bash("npm run build")).is_ok());
        assert!(p.check("Bash", &bash("npm install")).is_err());
        let exact = permissions(PermissionMode::Default, &["Bash(make test)"], &[]);
        assert!(exact.check("Bash", &bash("make test")).is_ok());
        assert!(exact.check("Bash", &bash("make test2")).is_err());
    }

    #[test]
    fn disallowed_tools_win_over_every_mode_and_allow_rule() {
        let p = permissions(
            PermissionMode::BypassPermissions,
            &["Bash"],
            &["Bash(rm:*)", "Read"],
        );
        assert!(p.check("Bash", &bash("npm test")).is_ok());
        let refusal = p.check("Bash", &bash("rm -rf x")).unwrap_err();
        assert!(refusal.contains("Bash(rm:*)"), "{refusal}");
        assert!(p.check("Bash", &bash("ls && rm -rf x")).is_err());
        assert!(p.check("Read", &json!({ "file_path": "a" })).is_err());
    }

    #[test]
    fn an_unevaluable_rule_denies_the_tool_in_deny_and_allows_nothing_in_allow() {
        let deny = permissions(PermissionMode::BypassPermissions, &[], &["Read(a/[)"]);
        assert!(deny.check("Read", &json!({ "file_path": "a" })).is_err());
        assert!(deny.check("Bash", &bash("npm test")).is_ok());
        let allow = permissions(PermissionMode::Default, &["Read(a/[)"], &[]);
        assert!(
            allow
                .check("Read", &json!({ "file_path": "/etc/passwd" }))
                .is_err()
        );
    }

    #[test]
    fn accept_edits_allows_edits_but_not_bash() {
        let p = permissions(PermissionMode::AcceptEdits, &[], &[]);
        assert!(p.check("Edit", &json!({ "file_path": "a" })).is_ok());
        assert!(p.check("Write", &json!({ "file_path": "a" })).is_ok());
        assert!(p.check("Bash", &bash("touch a")).is_err());
        let opened = permissions(PermissionMode::AcceptEdits, &["Bash(touch:*)"], &[]);
        assert!(opened.check("Bash", &bash("touch a")).is_ok());
    }

    #[test]
    fn bypass_allows_every_tool_and_the_other_modes_ask() {
        let bypass = permissions(PermissionMode::BypassPermissions, &[], &[]);
        assert!(bypass.check("Bash", &bash("rm x")).is_ok());
        for mode in [
            PermissionMode::Plan,
            PermissionMode::DontAsk,
            PermissionMode::Auto,
            PermissionMode::Manual,
        ] {
            let p = permissions(mode, &[], &[]);
            assert!(p.check("Bash", &bash("npm test")).is_err(), "{mode:?}");
            assert!(
                p.check("Edit", &json!({ "file_path": "a" })).is_err(),
                "{mode:?}"
            );
        }
    }

    /// A policy whose sandbox is on and whose rules are anchored on a relative directory, so
    /// that `out` and `secret` come out relative.
    fn with_relative_rules() -> Permissions {
        let mut policy = Policy::new(policy_mode(PermissionMode::Default), Path::new(CWD), None);
        let settings = json!({ "sandbox": {
            "enabled": true,
            "failIfUnavailable": false,
            "filesystem": {
                "allowWrite": ["out", "/abs/out"],
                "denyWrite": ["secret"],
                "denyRead": ["secret"],
                "allowRead": ["docs"],
            },
        }});
        policy
            .add_settings(
                tmrw_policy::Source::User,
                Path::new("relative"),
                &settings.to_string(),
            )
            .unwrap();
        Permissions::with_flags(
            policy,
            PermissionMode::Default,
            &[],
            &[],
            Audience::Headless,
            Path::new(CWD),
        )
    }

    #[test]
    fn a_relative_sandbox_rule_is_skipped_and_the_configuration_stays_valid() {
        let p = with_relative_rules();
        {
            let live = p.read();
            let filesystem = live.policy.sandbox().filesystem();
            assert!(
                filesystem
                    .allow_write()
                    .iter()
                    .any(|path| path.is_relative())
            );
            assert!(filesystem.deny_read().iter().all(|path| path.is_relative()));
        }
        assert!(
            p.sandbox_config(Path::new(CWD), None, None).is_ok(),
            "a relative rule must not refuse the configuration"
        );
        let relative_user_files = p.sandbox_config(
            Path::new(CWD),
            Some(Path::new("home")),
            Some(Path::new("home/.claude")),
        );
        assert!(relative_user_files.is_ok());
    }

    #[test]
    fn each_relative_sandbox_rule_is_told_by_name_and_the_absolute_ones_are_not() {
        let mut p = with_relative_rules();
        p.start_sandbox(Path::new(CWD), None, None);
        let warnings = p.warnings();
        let rules = warnings.iter().map(String::as_str).collect::<Vec<_>>();
        assert_eq!(rules.len(), 4, "{warnings:?}");
        for (setting, path) in [
            ("allowWrite", "relative/out"),
            ("denyWrite", "relative/secret"),
            ("denyRead", "relative/secret"),
            ("allowRead", "relative/docs"),
        ] {
            let told = format!("sandbox rule {setting} `{path}` is ignored");
            assert!(rules.iter().any(|rule| rule.starts_with(&told)), "{told}");
        }
        assert!(!warnings.iter().any(|warning| warning.contains("/abs/out")));
        let mut again = Vec::new();
        let _ = p.bash(PathBuf::from(CWD), &mut again);
        let _ = p.bash(PathBuf::from(CWD), &mut again);
        assert!(
            again
                .iter()
                .all(|warning| !warning.starts_with("sandbox rule")),
            "bash() does not repeat them: {again:?}"
        );
    }

    #[test]
    fn a_wildcard_or_a_home_rule_the_sandbox_cannot_express_is_told_by_name() {
        let mut policy = Policy::new(policy_mode(PermissionMode::Default), Path::new(CWD), None);
        let settings = json!({ "sandbox": {
            "enabled": true,
            "failIfUnavailable": false,
            "filesystem": { "denyRead": ["**/.env", "~/.ssh", "/abs/ok"] },
        }});
        policy
            .add_settings(
                tmrw_policy::Source::User,
                Path::new(CWD),
                &settings.to_string(),
            )
            .unwrap();
        let mut p = Permissions::with_flags(
            policy,
            PermissionMode::Default,
            &[],
            &[],
            Audience::Headless,
            Path::new(CWD),
        );
        p.start_sandbox(Path::new(CWD), None, None);

        let warnings = p.warnings();
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(warnings[0].contains("denyRead `**/.env`"), "{warnings:?}");
        assert!(warnings[1].contains("denyRead `~/.ssh`"), "{warnings:?}");
    }

    #[test]
    fn a_relative_sandbox_rule_does_not_make_the_sandbox_unavailable() {
        let mut p = with_relative_rules();
        p.start_sandbox(Path::new(CWD), None, None);
        // Without `bwrap` on the machine the sandbox is unavailable for that reason only.
        if let SandboxState::Unavailable(reason) = &p.sandbox {
            assert!(!reason.contains("invalid sandbox rule"), "{reason}");
        }
    }

    /// Answers every question the same way and keeps them.
    struct Person {
        answer: Answer,
        asked: Mutex<Vec<Question>>,
    }

    impl Person {
        fn new(answer: Answer) -> Arc<Self> {
            Arc::new(Self {
                answer,
                asked: Mutex::default(),
            })
        }
    }

    impl Approver for Person {
        fn ask(&self, question: Question) -> BoxFuture<'static, Answer> {
            self.asked.lock().unwrap().push(question);
            let answer = self.answer.clone();
            Box::pin(async move { answer })
        }
    }

    fn at_terminal(dir: &Path, mode: PermissionMode) -> Permissions {
        let policy = Policy::new(policy_mode(mode), dir, None);
        Permissions::with_flags(policy, mode, &[], &[], Audience::Terminal, dir)
    }

    /// What the permissions decide with no hook.
    async fn admit(permissions: &Permissions, tool: &str, input: Value) -> Result<Value, String> {
        permissions
            .admit(
                tool,
                input,
                &ToolVerdict::None,
                &ToolHooks::default().for_call(Default::default(), None),
                false,
            )
            .await
            .into_outcome()
            .map(|admitted| admitted.into_parts().0)
            .map_err(|failure| failure.into_content().text())
    }

    async fn admit_with(
        person: &Arc<Person>,
        permissions: &Permissions,
        tool: &str,
        input: Value,
    ) -> Result<Value, String> {
        APPROVER
            .scope(person.clone(), admit(permissions, tool, input))
            .await
    }

    #[tokio::test]
    async fn an_edit_the_person_rewrote_runs_with_their_input_and_the_model_is_told() {
        let dir = tempfile::tempdir().unwrap();
        let p = at_terminal(dir.path(), PermissionMode::Default);
        let path = dir.path().join("a.rs");
        let asked = json!({"file_path": path, "content": "mine"});
        let theirs = json!({"file_path": path, "content": "theirs"});
        let person = Person::new(Answer::Edited {
            updated_input: theirs.clone(),
        });
        let hooks = ToolHooks::default();
        let admitted = APPROVER
            .scope(
                person.clone(),
                p.admit(
                    "Write",
                    asked.clone(),
                    &ToolVerdict::None,
                    &hooks.for_call(Default::default(), None),
                    false,
                ),
            )
            .await
            .into_outcome()
            .unwrap();

        let (input, note) = admitted.into_parts();
        assert_eq!(input, theirs);
        let note = note.unwrap();
        assert!(
            note.starts_with("The user edited this Write call before allowing it"),
            "{note}"
        );
        assert!(note.contains("theirs"), "{note}");
        let same = Person::new(Answer::Edited {
            updated_input: asked.clone(),
        });
        let admitted = APPROVER
            .scope(
                same,
                p.admit(
                    "Write",
                    asked.clone(),
                    &ToolVerdict::None,
                    &hooks.for_call(Default::default(), None),
                    false,
                ),
            )
            .await
            .into_outcome()
            .unwrap();
        assert_eq!(admitted.into_parts(), (asked, None), "nothing rewritten");
    }

    #[tokio::test]
    async fn a_call_that_would_ask_goes_to_the_person_who_allows_or_refuses_it() {
        let dir = tempfile::tempdir().unwrap();
        let p = at_terminal(dir.path(), PermissionMode::Default);

        let yes = Person::new(Answer::Allow);
        let input = bash("git fetch --all");
        assert_eq!(
            admit_with(&yes, &p, "Bash", input.clone()).await,
            Ok(input.clone())
        );
        let asked = yes.asked.lock().unwrap().remove(0);
        assert_eq!(asked.tool, "Bash");
        let Topic::Call { summary, rule, .. } = &asked.topic else {
            panic!("{asked:?}");
        };
        assert_eq!(summary, "git fetch --all");
        assert_eq!(rule.as_deref(), Some("Bash(git fetch:*)"));
        assert_eq!(asked.agent, None);

        let no = Person::new(Answer::Deny {
            instruction: Some("use git show".into()),
        });
        let refusal = admit_with(&no, &p, "Bash", input).await.unwrap_err();
        assert!(refusal.starts_with(DENIED_PREFIX), "{refusal}");
        assert!(refusal.contains("use git show"), "{refusal}");
    }

    /// A judge of the gray zone that always gives `opinion`.
    struct Judging(super::super::gray_zone::Opinion);

    impl super::super::gray_zone::CallJudge for Judging {
        fn name(&self) -> &'static str {
            "test"
        }

        fn weigh<'a>(
            &'a self,
            _call: &'a JudgedCall,
        ) -> BoxFuture<'a, Result<super::super::gray_zone::Answered, String>> {
            let answered = super::super::gray_zone::Answered::new(self.0.clone(), None);
            Box::pin(async move { Ok(answered) })
        }
    }

    #[tokio::test]
    async fn the_judge_on_decides_what_no_rule_settles_and_refers_the_rest_to_the_person() {
        use super::super::gray_zone::{JudgeMode, Opinion};
        let dir = tempfile::tempdir().unwrap();
        let judged = |opinion: Opinion| {
            let p = at_terminal(dir.path(), PermissionMode::Default);
            p.judge_with(GrayZone::with(
                JudgeMode::On,
                Arc::new(Judging(opinion)),
                std::time::Duration::from_secs(5),
            ));
            p
        };
        let input = bash("git fetch --all");
        let nobody = Person::new(Answer::Deny { instruction: None });
        let p = judged(Opinion::Allow("plain work".into()));
        assert_eq!(
            admit_with(&nobody, &p, "Bash", input.clone()).await,
            Ok(input.clone())
        );
        assert!(nobody.asked.lock().unwrap().is_empty());

        let p = judged(Opinion::Deny("sends a secret".into()));
        let mut admission = p
            .admit(
                "Bash",
                input.clone(),
                &ToolVerdict::None,
                &ToolHooks::default().for_call(Default::default(), None),
                false,
            )
            .await;
        let decided = admission.take_security();
        let failure = admission.into_outcome().unwrap_err();
        // The opinion goes to the host with the refusal.
        let [SecurityEvent::Judge(opinion)] = decided.as_slice() else {
            panic!("{decided:?}");
        };
        assert_eq!(opinion.decision().name(), "deny");
        assert_eq!(
            failure.refusal(),
            Some(&Refusal::Judge {
                reason: "sends a secret".into()
            })
        );

        let yes = Person::new(Answer::Allow);
        let p = judged(Opinion::Ask("pushes to a remote".into()));
        assert_eq!(admit_with(&yes, &p, "Bash", input.clone()).await, Ok(input));
        let asked = yes.asked.lock().unwrap().remove(0);
        let Topic::Call { reason, .. } = &asked.topic else {
            panic!("{asked:?}");
        };
        assert!(reason.ends_with(" · judge: pushes to a remote"), "{reason}");
    }

    #[tokio::test]
    async fn leaving_the_sandbox_is_put_to_the_person_alone_with_no_rule_offered() {
        let dir = tempfile::tempdir().unwrap();
        let sandboxed = |audience| {
            let mut policy = Policy::new(Mode::BypassPermissions, dir.path(), None);
            policy.set_sandbox_available(true);
            let mode = PermissionMode::BypassPermissions;
            Permissions::with_flags(policy, mode, &[], &[], audience, dir.path())
        };
        let escape = json!({ "command": "curl example.com", "dangerouslyDisableSandbox": true });

        let yes = Person::new(Answer::Allow);
        let p = sandboxed(Audience::Terminal);
        let admitted = admit_with(&yes, &p, "Bash", escape.clone()).await.unwrap();
        assert_eq!(admitted["dangerouslyDisableSandbox"], json!(true));
        let asked = yes.asked.lock().unwrap().remove(0);
        let Topic::Call { reason, rule, .. } = &asked.topic else {
            panic!("{asked:?}");
        };
        assert!(reason.contains("sandbox_escape"), "{reason}");
        assert_eq!(rule, &None);

        let no = Person::new(Answer::Deny { instruction: None });
        assert!(admit_with(&no, &p, "Bash", escape.clone()).await.is_err());

        let headless = sandboxed(Audience::Headless);
        let refusal = admit(&headless, "Bash", escape).await.unwrap_err();
        assert!(
            refusal.contains("No flag grants sandbox_escape"),
            "{refusal}"
        );
    }

    /// A `--permission-prompt-tool` that allows everything and counts the questions.
    struct AllowAll(Mutex<usize>);

    impl Tool for AllowAll {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: "mcp__perm__approve".into(),
                description: String::new(),
                input_schema: json!({ "type": "object" }),
                defer_loading: false,
            }
        }

        fn call(&self, _input: Value) -> BoxFuture<'_, Result<String, String>> {
            *self.0.lock().unwrap() += 1;
            Box::pin(async { Ok(json!({ "behavior": "allow" }).to_string()) })
        }
    }

    #[tokio::test]
    async fn no_prompt_tool_lets_a_file_change_in_plan_mode() {
        let dir = tempfile::tempdir().unwrap();
        let p = Permissions::bare(dir.path(), PermissionMode::Plan, Audience::Headless);
        let tool = Arc::new(AllowAll(Mutex::new(0)));
        p.delegate(PromptTool::new(tool.clone()));

        let refusal = admit(&p, "Edit", json!({ "file_path": "a.rs" }))
            .await
            .unwrap_err();

        assert_eq!(
            refusal,
            format!(
                "Cannot write to {} while in plan mode.",
                dir.path().join("a.rs").display()
            )
        );
        assert_eq!(*tool.0.lock().unwrap(), 0, "the prompt tool is not asked");
        assert!(
            admit(&p, "Bash", bash("npm test")).await.is_ok(),
            "it answers the rest"
        );
        assert_eq!(*tool.0.lock().unwrap(), 1);
    }

    #[tokio::test]
    async fn a_call_takes_no_mode_to_work_in() {
        let dir = tempfile::tempdir().unwrap();
        let p = at_terminal(dir.path(), PermissionMode::Default);
        let edits = Person::new(Answer::AllowIn {
            mode: ApprovedMode::AcceptEdits,
        });

        let refusal = admit_with(&edits, &p, "Edit", json!({ "file_path": "a.rs" }))
            .await
            .unwrap_err();

        assert!(refusal.starts_with(DENIED_PREFIX), "{refusal}");
        assert_eq!(p.mode(), PermissionMode::Default);
    }

    #[test]
    fn plan_mode_is_left_only_from_plan_mode() {
        let p = permissions(PermissionMode::AcceptEdits, &[], &[]);
        assert_eq!(p.leave_plan(Some(ApprovedMode::Default)), None);
        assert_eq!(p.mode(), PermissionMode::AcceptEdits);

        p.enter_plan();
        assert_eq!(
            p.leave_plan(Some(ApprovedMode::Default)),
            Some(PermissionMode::Default)
        );
        p.enter_plan();
        assert_eq!(
            p.leave_plan(None),
            Some(PermissionMode::Default),
            "entered from it"
        );
    }

    #[tokio::test]
    async fn a_protected_path_is_put_to_the_person_with_no_rule_to_remember_and_refused_headless() {
        let dir = tempfile::tempdir().unwrap();
        let p = at_terminal(dir.path(), PermissionMode::AcceptEdits);
        let person = Person::new(Answer::Allow);
        let own = json!({ "file_path": "src/a.rs" });
        assert!(admit_with(&person, &p, "Edit", own).await.is_ok());
        assert!(person.asked.lock().unwrap().is_empty());

        let settings = json!({ "file_path": ".tmrw/tmrw.local.jsonc" });
        assert!(
            admit_with(&person, &p, "Edit", settings.clone())
                .await
                .is_ok()
        );
        let asked = person.asked.lock().unwrap().remove(0);
        assert!(
            matches!(asked.topic, Topic::Call { rule: None, .. }),
            "an allow rule cannot stop this question"
        );

        let headless = Permissions::with_flags(
            Policy::new(Mode::AcceptEdits, dir.path(), None),
            PermissionMode::AcceptEdits,
            &["Edit".to_owned()],
            &[],
            Audience::Headless,
            dir.path(),
        );
        let refusal = admit(&headless, "Edit", settings).await.unwrap_err();
        assert!(refusal.contains("protected path"), "{refusal}");
    }

    #[tokio::test]
    async fn a_file_that_looks_secret_is_read_once_the_person_agrees_for_the_project() {
        let dir = tempfile::tempdir().unwrap();
        let p = at_terminal(dir.path(), PermissionMode::Default);
        let person = Person::new(Answer::Allow);
        let env = json!({ "file_path": ".env" });
        assert!(admit_with(&person, &p, "Read", env.clone()).await.is_ok());
        let asked = person.asked.lock().unwrap().remove(0);
        let named = format!("Read(/{})", dir.path().join(".env").display());
        assert!(
            matches!(&asked.topic, Topic::Call { rule: Some(rule), .. } if *rule == named),
            "{:?}",
            asked.topic
        );

        p.remember(&named, RuleScope::LocalSettings).unwrap();
        assert!(admit_with(&person, &p, "Read", env).await.is_ok());
        assert!(person.asked.lock().unwrap().is_empty(), "agreed once");
        let other = json!({ "file_path": ".env.local" });
        assert!(admit_with(&person, &p, "Read", other).await.is_ok());
        assert_eq!(person.asked.lock().unwrap().len(), 1, "each file asks");

        let headless = Permissions::with_flags(
            Policy::new(Mode::Default, dir.path(), None),
            PermissionMode::Default,
            &["Read".to_owned()],
            &[],
            Audience::Headless,
            dir.path(),
        );
        let refusal = admit(&headless, "Read", json!({ "file_path": "id_rsa" }))
            .await
            .unwrap_err();
        assert!(refusal.contains("looks like it holds secrets"), "{refusal}");
        assert!(refusal.contains("names the file"), "{refusal}");
    }

    #[test]
    fn a_mentioned_file_is_attached_unless_a_deny_rule_or_the_protected_list_refuses_it() {
        let dir = tempfile::tempdir().unwrap();
        let policy = Policy::new(Mode::Default, dir.path(), None);
        let p = Permissions::with_flags(
            policy,
            PermissionMode::Default,
            &[],
            &["Read(secrets/**)".to_owned()],
            Audience::Terminal,
            dir.path(),
        );

        assert!(p.may_attach(&dir.path().join("src/a.rs")));
        assert!(!p.may_attach(&dir.path().join(".env")));
        assert!(!p.may_attach(&dir.path().join(".env.local")));
        assert!(!p.may_attach(&dir.path().join(".claude/settings.json")));
        assert!(!p.may_attach(&dir.path().join("secrets/key.pem")));
    }

    #[tokio::test]
    async fn what_the_policy_allows_or_denies_is_not_put_to_the_person() {
        let dir = tempfile::tempdir().unwrap();
        let p = at_terminal(dir.path(), PermissionMode::Default);
        let person = Person::new(Answer::Allow);

        let read = json!({ "file_path": "a.txt" });
        assert!(admit_with(&person, &p, "Read", read).await.is_ok());
        p.write()
            .policy
            .add_rules(Behavior::Deny, &["Bash(rm:*)".to_owned()]);
        assert!(admit_with(&person, &p, "Bash", bash("rm x")).await.is_err());
        assert!(person.asked.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn without_an_approver_or_in_headless_mode_a_call_that_would_ask_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let p = at_terminal(dir.path(), PermissionMode::Default);
        let refusal = admit(&p, "Bash", bash("npm test")).await.unwrap_err();
        assert!(refusal.contains("cannot ask"), "{refusal}");

        let policy = Policy::new(Mode::Default, dir.path(), None);
        let headless = Permissions::with_flags(
            policy,
            PermissionMode::Default,
            &[],
            &[],
            Audience::Headless,
            dir.path(),
        );
        let person = Person::new(Answer::Allow);
        assert!(
            admit_with(&person, &headless, "Bash", bash("npm test"))
                .await
                .is_err()
        );
        assert!(person.asked.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_remembered_rule_applies_at_once_and_is_saved_in_the_local_settings() {
        let dir = tempfile::tempdir().unwrap();
        let p = at_terminal(dir.path(), PermissionMode::Default);
        assert!(p.check("Bash", &bash("git fetch")).is_err());

        p.remember("Bash(git fetch:*)", RuleScope::LocalSettings)
            .unwrap();

        assert!(p.check("Bash", &bash("git fetch origin")).is_ok());
        assert!(p.check("Bash", &bash("git push")).is_err());
        let saved = std::fs::read_to_string(dir.path().join(".tmrw/tmrw.local.jsonc"));
        let saved: Value = serde_json::from_str(&saved.unwrap()).unwrap();
        assert_eq!(saved["permissions"]["allow"], json!(["Bash(git fetch:*)"]));
        assert!(!dir.path().join(".claude").exists());
    }

    fn gate(p: &Permissions) -> PolicyGate {
        PolicyGate {
            live: p.live.clone(),
            audience: p.audience,
            hosts: p.hosts.clone(),
        }
    }

    #[tokio::test]
    async fn a_host_no_list_names_is_put_to_the_person_at_the_screen() {
        let dir = tempfile::tempdir().unwrap();
        let p = at_terminal(dir.path(), PermissionMode::Default);
        let person = Person::new(Answer::Allow);
        // Before any command, nobody answers for the hosts.
        assert!(matches!(
            gate(&p).check("docs.rs", 443).await,
            Verdict::Deny(reason) if reason.contains("cannot ask")
        ));

        p.hosts.listen(person.clone());
        assert_eq!(gate(&p).check("docs.rs", 443).await, Verdict::Allow);
        assert_eq!(gate(&p).check("docs.rs", 443).await, Verdict::Allow);
        assert_eq!(person.asked.lock().unwrap().len(), 1);

        // A rule kept from a question counts at once, with no other question.
        p.remember("WebFetch(domain:crates.io)", RuleScope::Session)
            .unwrap();
        assert_eq!(gate(&p).check("crates.io", 443).await, Verdict::Allow);
        assert_eq!(person.asked.lock().unwrap().len(), 1);

        let no = Person::new(Answer::Deny { instruction: None });
        p.hosts.listen(no);
        assert!(matches!(
            gate(&p).check("evil.io", 443).await,
            Verdict::Deny(reason) if reason.contains("the user refused it")
        ));
    }

    #[tokio::test]
    async fn headless_refuses_a_host_no_list_names() {
        let dir = tempfile::tempdir().unwrap();
        let p = Permissions::bare(dir.path(), PermissionMode::Default, Audience::Headless);
        p.hosts.listen(Person::new(Answer::Allow));
        assert!(matches!(
            gate(&p).check("docs.rs", 443).await,
            Verdict::Deny(reason) if reason.contains("headless mode cannot ask")
        ));
    }

    #[test]
    fn a_rule_that_opens_a_host_is_kept_by_the_user_alone() {
        let dir = tempfile::tempdir().unwrap();
        let p = at_terminal(dir.path(), PermissionMode::Default);
        let fetch = json!({ "url": "https://docs.rs/x" });

        let unsaved = p
            .remember("WebFetch(domain:docs.rs)", RuleScope::LocalSettings)
            .unwrap_err();
        assert!(unsaved.contains("this session only"), "{unsaved}");
        assert!(p.check("WebFetch", &fetch).is_ok());
        assert!(!dir.path().join(".tmrw").exists());

        // A repository's rule is left out, and the person is told at the start.
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(".claude")).unwrap();
        std::fs::write(
            dir.path().join(".claude/settings.json"),
            r#"{"permissions":{"allow":["WebFetch(domain:docs.rs)","Read"]}}"#,
        )
        .unwrap();
        let vars = std::collections::HashMap::from([(
            "HOME".to_owned(),
            home.path().display().to_string(),
        )]);
        let env = super::super::Env {
            cwd: dir.path().to_path_buf(),
            journal: dir.path().join("journal"),
            stdin: None,
            vars,
            account: None,
            local: false,
            trust: Default::default(),
            host: None,
            sdk_mcp: None,
        };
        let p = Permissions::new(
            None,
            &[],
            &[],
            &[],
            &env,
            &Default::default(),
            Audience::Headless,
        );
        assert!(p.check("WebFetch", &fetch).is_err());
        assert!(
            p.warnings().iter().any(|warning| warning.starts_with(
                "permission rule `WebFetch(domain:docs.rs)` is ignored: the project settings"
            )),
            "{:?}",
            p.warnings()
        );
    }

    #[test]
    fn an_allow_rule_with_a_wildcard_before_the_subcommand_is_told_at_the_start() {
        let dir = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(".claude")).unwrap();
        let settings = dir.path().join(".claude/settings.json");
        std::fs::write(
            &settings,
            r#"{"permissions":{"allow":["Bash(git * main)"]}}"#,
        )
        .unwrap();
        let env = super::super::Env {
            cwd: dir.path().to_path_buf(),
            journal: dir.path().join("journal"),
            stdin: None,
            vars: std::collections::HashMap::from([(
                "HOME".to_owned(),
                home.path().display().to_string(),
            )]),
            account: None,
            local: false,
            trust: Default::default(),
            host: None,
            sdk_mcp: None,
        };
        let allowed = ["Bash(docker -H * ps)".to_owned()];
        let p = Permissions::new(
            None,
            &allowed,
            &[],
            &[],
            &env,
            &Default::default(),
            Audience::Headless,
        );
        let told = format!(
            "{}: Bash(git * main) has a wildcard before the rest of the command",
            settings.display()
        );
        let warnings = p.warnings();
        assert!(
            warnings.iter().any(|warning| warning.starts_with(&told)),
            "{warnings:?}"
        );
        assert!(
            warnings
                .iter()
                .any(|warning| warning.starts_with("Bash(docker -H * ps) has a wildcard")),
            "{warnings:?}"
        );
    }

    #[tokio::test]
    async fn a_rule_kept_for_the_session_or_the_user_goes_where_the_person_said() {
        let dir = tempfile::tempdir().unwrap();
        let user = tempfile::tempdir().unwrap();
        let mut p = at_terminal(dir.path(), PermissionMode::Default);

        p.remember("Bash(git fetch:*)", RuleScope::Session).unwrap();
        assert!(p.check("Bash", &bash("git fetch")).is_ok());
        assert!(
            !dir.path().join(".tmrw").exists(),
            "a session rule is not saved"
        );

        let unsaved = p.remember("WebFetch(domain:docs.rs)", RuleScope::UserSettings);
        assert!(unsaved.unwrap_err().contains("this session only"));

        p.user = Some(RuleFile::user(user.path()));
        p.remember(" WebFetch(domain:docs.rs) ", RuleScope::UserSettings)
            .unwrap();
        let saved = std::fs::read_to_string(user.path().join("tmrw.jsonc")).unwrap();
        let saved: Value = serde_json::from_str(&saved).unwrap();
        assert_eq!(
            saved["permissions"]["allow"],
            json!(["WebFetch(domain:docs.rs)"])
        );
        assert!(!dir.path().join(".tmrw").exists());

        // What the person wrote must be one rule: nothing else is allowed nor saved.
        for wrong in ["", "Bash(ls) Read", "Bash(ls"] {
            let refused = p.remember(wrong, RuleScope::UserSettings).unwrap_err();
            assert!(
                refused.contains("not a permission rule"),
                "{wrong}: {refused}"
            );
        }
        let saved = std::fs::read_to_string(user.path().join("tmrw.jsonc")).unwrap();
        assert!(!saved.contains("Read"), "{saved}");
    }

    #[tokio::test]
    async fn a_rule_that_looks_like_it_holds_a_secret_is_kept_for_the_session_only() {
        let dir = tempfile::tempdir().unwrap();
        let user = tempfile::tempdir().unwrap();
        let mut p = at_terminal(dir.path(), PermissionMode::Default);
        p.user = Some(RuleFile::user(user.path()));
        let rule = "Bash(curl -u admin:hunter2 https://example.com)";
        for scope in [RuleScope::LocalSettings, RuleScope::UserSettings] {
            let kept = p.remember(rule, scope).unwrap_err();
            assert_eq!(
                kept,
                "Allowed for this session only. The rule looks like it contains a secret, so \
                 it isn’t saved to settings."
            );
        }
        let call = bash("curl -u admin:hunter2 https://example.com");
        assert!(p.check("Bash", &call).is_ok());
        assert!(!dir.path().join(".tmrw").exists());
        assert!(!user.path().join("tmrw.jsonc").exists());
        p.remember(rule, RuleScope::Session).unwrap();
    }

    #[test]
    fn an_input_a_permission_request_hook_rewrites_cannot_reach_a_protected_path_or_leave_the_sandbox()
     {
        let dir = tempfile::tempdir().unwrap();
        let p = at_terminal(dir.path(), PermissionMode::Default);
        let asked = Ask::from_hook("a hook asked".into());
        let mode_ask = match p.read().policy.check("Bash", &bash("npm test")) {
            Decision::Ask(ask) => ask,
            other => panic!("Bash asks in default mode: {other:?}"),
        };
        assert_eq!(
            p.recheck_hook("Bash", bash("npm run lint"), &mode_ask, dir.path()),
            Ok(bash("npm run lint"))
        );

        let hook = json!({ "file_path": ".git/hooks/pre-commit", "content": "x" });
        let refusal = p
            .recheck_hook("Write", hook, &mode_ask, dir.path())
            .unwrap_err()
            .into_content()
            .text();
        assert!(refusal.contains("protected"), "{refusal}");

        let mut policy = Policy::new(Mode::Default, dir.path(), None);
        let settings = json!({ "sandbox": { "enabled": true } }).to_string();
        policy
            .add_settings(tmrw_policy::Source::User, dir.path(), &settings)
            .unwrap();
        policy.set_sandbox_available(true);
        let sandboxed = Permissions::with_flags(
            policy,
            PermissionMode::Default,
            &[],
            &[],
            Audience::Terminal,
            dir.path(),
        );
        let escape = json!({ "command": "curl example.com", "dangerouslyDisableSandbox": true });
        let refusal = sandboxed
            .recheck_hook("Bash", escape, &asked, dir.path())
            .unwrap_err()
            .into_content()
            .text();
        assert!(refusal.contains("sandbox_escape"), "{refusal}");
    }

    #[test]
    fn in_plan_mode_an_input_a_permission_request_hook_rewrites_is_held_like_any_change() {
        let dir = tempfile::tempdir().unwrap();
        let p = at_terminal(dir.path(), PermissionMode::Plan);
        let asked = match p.read().policy.check("Bash", &bash("npm test")) {
            Decision::Ask(ask) => ask,
            other => panic!("Bash asks in plan mode: {other:?}"),
        };

        let write = json!({ "file_path": "a.rs", "content": "x" });
        let refusal = p
            .recheck_hook("Write", write, &asked, dir.path())
            .unwrap_err()
            .into_content()
            .text();
        assert!(refusal.contains("while in plan mode"), "{refusal}");
        let redirect = p
            .recheck_hook("Bash", bash("echo x > a.rs"), &asked, dir.path())
            .unwrap_err()
            .into_content()
            .text();
        assert!(redirect.contains("while in plan mode"), "{redirect}");
        assert_eq!(
            p.recheck_hook("Bash", bash("npm run lint"), &asked, dir.path()),
            Ok(bash("npm run lint"))
        );
    }

    /// Permissions at the terminal with a classifier, and the auto mode accepted when `accepted`.
    fn with_classifier(dir: &Path, mode: PermissionMode, accepted: bool) -> Permissions {
        use super::super::gray_zone::{JudgeMode, Opinion};
        let p = at_terminal(dir, mode);
        p.judge_with(GrayZone::with(
            JudgeMode::Shadow,
            Arc::new(Judging(Opinion::Allow(String::new()))),
            std::time::Duration::from_secs(5),
        ));
        p.auto_accepted.store(accepted, Ordering::Relaxed);
        p
    }

    #[test]
    fn shift_tab_goes_round_default_accept_edits_plan_auto_and_acts_on_the_policy() {
        let dir = tempfile::tempdir().unwrap();
        let p = with_classifier(dir.path(), PermissionMode::Default, true);
        let edit = json!({ "file_path": "a" });
        assert!(p.check("Edit", &edit).is_err());

        assert_eq!(p.cycle_mode(), Cycled::To(PermissionMode::AcceptEdits));
        assert!(p.check("Edit", &edit).is_ok());
        assert_eq!(p.cycle_mode(), Cycled::To(PermissionMode::Plan));
        assert!(p.check("Edit", &edit).is_err());
        assert_eq!(p.cycle_mode(), Cycled::To(PermissionMode::Auto));
        assert_eq!(p.cycle_mode(), Cycled::To(PermissionMode::Default));

        let bypass = at_terminal(dir.path(), PermissionMode::BypassPermissions);
        assert_eq!(bypass.cycle_mode(), Cycled::To(PermissionMode::Default));
        assert!(bypass.check("Bash", &bash("npm test")).is_err());
    }

    #[test]
    fn an_offered_bypass_comes_after_auto_in_the_cycle() {
        let dir = tempfile::tempdir().unwrap();
        let p = with_classifier(dir.path(), PermissionMode::Plan, true);
        p.clone().offer_bypass();

        assert_eq!(p.cycle_mode(), Cycled::To(PermissionMode::Auto));
        assert_eq!(
            p.cycle_mode(),
            Cycled::To(PermissionMode::BypassPermissions)
        );
        assert!(p.check("Edit", &json!({ "file_path": "a" })).is_ok());
        assert_eq!(p.cycle_mode(), Cycled::To(PermissionMode::Default));
    }

    #[test]
    fn the_auto_mode_waits_for_the_accord_once_and_keeps_it_in_the_user_settings() {
        let dir = tempfile::tempdir().unwrap();
        let mut p = with_classifier(dir.path(), PermissionMode::Plan, false);
        p.user = Some(RuleFile::user(dir.path()));

        assert_eq!(p.cycle_mode(), Cycled::Consent);
        assert_eq!(p.mode(), PermissionMode::Plan, "a refusal stays in plan");
        assert_eq!(p.cycle_mode(), Cycled::Consent, "asked again");
        p.accept_auto().unwrap();
        assert_eq!(p.mode(), PermissionMode::Auto);
        assert!(auto_accepted_in(dir.path()));

        p.restore(PermissionMode::Plan);
        assert_eq!(
            p.cycle_mode(),
            Cycled::To(PermissionMode::Auto),
            "no question"
        );

        let started = at_terminal(dir.path(), PermissionMode::Auto);
        assert!(
            started.auto_accepted.load(Ordering::Relaxed),
            "--permission-mode auto"
        );
    }

    #[test]
    fn shift_tab_passes_the_auto_mode_by_while_its_classifier_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let none = at_terminal(dir.path(), PermissionMode::Plan);
        assert_eq!(
            none.cycle_mode(),
            Cycled::Skipped {
                mode: PermissionMode::Default,
                why: tmrw_core::AutoUnavailable::NoClassifier,
            }
        );

        let fast = with_classifier(dir.path(), PermissionMode::Plan, true);
        fast.offer_bypass();
        fast.set_fast(true);
        assert_eq!(
            fast.cycle_mode(),
            Cycled::Skipped {
                mode: PermissionMode::BypassPermissions,
                why: tmrw_core::AutoUnavailable::FastMode,
            }
        );
        fast.set_fast(false);
        fast.restore(PermissionMode::Plan);
        assert_eq!(fast.cycle_mode(), Cycled::To(PermissionMode::Auto));
    }

    #[test]
    fn a_guarded_tool_is_bounded_as_the_tool_it_wraps() {
        let dir = tempfile::tempdir().unwrap();
        let p = at_terminal(dir.path(), PermissionMode::Default);
        let guard = Guard::new(&p, ToolHooks::default());
        let guarded = Guarded::new(
            tmrw_tools::Read::new(tmrw_tools::FileState::default()),
            &guard,
        );
        let large = json!({ "file_path": "/a", "allow_large": true });
        assert_eq!(guarded.output_limit(&large), OutputLimit::Context);
        assert_eq!(
            guarded.output_limit(&json!({ "file_path": "/a", "allow_large": null })),
            OutputLimit::Unscaled
        );
    }

    #[test]
    fn a_directory_added_by_a_hook_becomes_a_root_of_the_mcp_servers() {
        let permissions = permissions(PermissionMode::Default, &[], &[]);
        let roots = permissions.mcp_roots();
        assert_eq!(permissions.working_directories(), [PathBuf::from(CWD)]);

        permissions.apply_updates(&[PermissionUpdate::AddDirectories(vec![
            "/data/shared".into(),
        ])]);
        let expected = [PathBuf::from(CWD), PathBuf::from("/data/shared")];
        assert_eq!(permissions.working_directories(), expected);
        assert_eq!(roots.dirs(), expected);
    }
}
