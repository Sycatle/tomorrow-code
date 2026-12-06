//! What `tmrw -p` and the terminal client share: the wiring of a session (provider, tools, system
//! prompt, journal, subagents, MCP servers) and the way it ends. Each client then drives the core
//! through the [`Connection`] it gets: the commands in, the events out.
//!
//! The wiring is in three parts. [`SessionPlan`] resolves which session starts and reads its past,
//! and nothing else: a client can show the past at once. [`Services`] runs what lives beside the
//! core (MCP servers, background commands), in the background when the client asks for it. The
//! [`Harness`] assembles the core from them.

mod add_dir;
mod agent_files;
mod agent_worktree;
mod blocked;
mod cache_ttl;
mod cd;
mod channel_inbox;
mod checkout;
mod cockpit;
pub(crate) mod code_mode;
mod commands;
mod effort_settings;
mod elicitation_hooks;
mod fewer_prompts;
mod file_watch;
mod gray_zone;
mod hook_mcp;
mod hooks;
mod hosts;
mod ide_diff;
mod interface;
mod judge;
pub(crate) mod main_agent;
mod memory;
mod message_display;
mod mission;
mod mode_record;
mod output_style;
pub(crate) use output_style::StyleChoice;
mod permission_rules;
mod permissions;
mod plan;
pub(crate) use plan::open_tasks;
mod planning;
mod plugins;
mod reasoning_settings;
pub use plugins::PluginHome;
pub(crate) use plugins::method_of;
mod injection;
mod insights;
pub(crate) mod notices;
mod prompt_history;
mod prompt_tool;
mod recall;
mod reminders;
mod router_signals;
mod rule_secret;
mod rules;
mod selection;
mod services;
mod share_tunnel;
mod shell;
mod skill_doctor;
mod subagent_modes;
mod subagents;
mod switcher;
mod titles;
mod transcripts;
mod untrusted;
mod worktree;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tmrw_config::AutocompactSetting;
use tmrw_context::{
    Autocompact, Changes, Environment, Instructions, Nested, PriceOverride, RelayPolicy, Sources,
    Surroundings, managed_dir,
};
use tmrw_core::{
    Command, ContextPolicy, Event, Recalled, ReminderFactory, SessionId, StagnationThresholds,
    ToolOutputBudget,
};
use tmrw_mcp::Settings;
use tmrw_provider::{Effort, Provider};
use tmrw_schedule::{Jitter, Schedule, Scheduler};
use tmrw_store::Writer;
use tmrw_tools::{
    Checkpoints, DeferredAnnouncer, Expansion, ExtensionRoots, MemoryCap, ShadowRepo, Skills,
    StructuredOutput, TaskBoards, Tool,
};
use tmrw_tui::{Level, McpServers, SessionHost, Shell, SlashCommands, Update};
use tokio::sync::{mpsc, watch};

use crate::cli::{LoginProvider, PermissionMode, PermissionPrompts};
use crate::options::{Discovery, RunOptions};
use commands::SessionCommands;
use hooks::{HookLog, HookSources, ToolHooks};
pub use interface::Interface;
pub use permissions::{Audience, Cycled, Permissions};
use permissions::{Guard, Guarded};
pub use plan::SessionPlan;
pub use prompt_tool::{PromptTool, STDIO};
pub use rules::rule_for;
use selection::ToolSelection;
pub use services::{Progress, Services, Startup};
use shell::{SkillShell, UserShell};
use subagents::Recording;
pub use switcher::catalog;
use switcher::{ActiveModel, Framing, ProfileRule, Setup, Switcher, SystemPrompt, Template};
pub use worktree::LaunchWorktree;

/// The language servers the plugins of `cwd` declare, for `tmrw debug lsp`; `claude_dir` is
/// `~/.claude`, `tmrw_dir` the directory of tmrw's settings.
pub fn plugin_lsp_servers(
    cwd: &Path,
    claude_dir: Option<&Path>,
    tmrw_dir: &Path,
    warnings: &mut Vec<String>,
) -> Vec<(String, tmrw_tools::LspServerConfig)> {
    let vars: std::collections::HashMap<String, String> = std::env::vars().collect();
    let plugins = plugins::Plugins::load(
        &plugins::PluginSources {
            config_dir: claude_dir,
            tmrw_dir: Some(tmrw_dir),
            root: cwd,
            cwd,
            dirs: &[],
            layers: &tmrw_policy::SettingLayers::default(),
        },
        &crate::trust::FolderTrust::default(),
        warnings,
    );
    plugins.lsp_servers(&vars, cwd, warnings)
}

const DEFAULT_SYSTEM: &str = "You are Tomorrow Code, a coding agent running in a terminal. \
Use the tools to read and search the code and to run commands, then answer concisely.";

pub struct Env {
    pub cwd: PathBuf,
    pub journal: PathBuf,
    /// What is piped on stdin: the prompt when it is not an argument, or the `stream-json`
    /// messages. Only `-p` reads it.
    pub stdin: Option<crate::headless::Stdin>,
    /// The environment variables: `${VAR}` in MCP configs, `MCP_TIMEOUT`, `HOME`.
    pub vars: HashMap<String, String>,
    /// The account the run starts on, when the provider uses named accounts (ADR 0016).
    pub account: Option<String>,
    /// The model is served by a local server of the user's own, named in `tmrw.jsonc` or a
    /// preset: it gets the profile of a small local model.
    pub local: bool,
    /// What of the folder's hooks, MCP servers, helpers, allow rules and added directories the
    /// session lets run (#71).
    pub trust: crate::trust::FolderTrust,
    /// The hooks an SDK host declared in `initialize`, called back through it.
    pub host: Option<crate::headless::HostHooks>,
    /// The MCP servers an SDK host serves itself, reached through it.
    pub sdk_mcp: Option<tmrw_mcp::SdkServers>,
}

/// What the provider tells about the model once it is asked, as warnings. A client awaits it
/// beside its work: the terminal shows the warnings when they come, `-p` before the prompt goes.
pub type Preflight = futures::future::BoxFuture<'static, Vec<String>>;

/// The two ends of a session's channels.
pub struct Connection {
    pub commands: mpsc::Sender<Command>,
    pub events: mpsc::Receiver<Event>,
}

/// What a client shows of a session it started.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionInfo {
    pub id: String,
    pub cwd: String,
    pub model: String,
    /// The reasoning effort the session starts with, when the model takes one.
    pub effort: Option<Effort>,
    pub permission_mode: PermissionMode,
    pub account: Option<String>,
    /// The names of the tools the main conversation is given.
    pub tool_names: Vec<String>,
    /// The `CLAUDE.md` files the context message carries.
    pub instructions: Vec<PathBuf>,
    /// The skills the user may invoke with `/name`.
    pub skills: Vec<String>,
    /// The skills and commands the user may invoke with `/name`.
    pub slash_commands: Vec<String>,
    /// The plugins loaded, as the `system/init` line lists them.
    pub plugins: Vec<serde_json::Value>,
    /// The `plugin_errors` of the `system/init` line: the plugins that did not load.
    pub plugin_errors: Vec<serde_json::Value>,
    /// The output style the settings choose at the start.
    pub output_style: String,
    /// The `additional_directories` of the `system/init` line.
    pub additional_directories: Vec<String>,
    /// What of the folder runs without the person's approval: `tomorrow.untrusted_ran`.
    pub untrusted_ran: Vec<String>,
    /// The `mcp_servers` of the `system/init` line: name, status and source of each server.
    pub mcp_servers: Vec<serde_json::Value>,
    /// The `mcp_server_errors` of the `system/init` line: the `--mcp-config` entries skipped.
    pub mcp_server_errors: Vec<serde_json::Value>,
    /// The `initialPrompt` of the agent the main conversation runs as, for a new session: the
    /// first user turn, before what the person typed.
    pub initial_prompt: Option<String>,
    /// The `color` of the agents that name one, by agent.
    pub agent_colors: Vec<(String, String)>,
    /// The call a `PreToolUse` hook deferred in the resumed session, still unanswered.
    pub deferred_call: Option<tmrw_core::DeferredCall>,
}

impl SessionInfo {
    /// The first prompt of the session: the agent's `initialPrompt`, then `typed`.
    pub fn first_prompt(&self, typed: Option<&str>) -> Option<String> {
        match (self.initial_prompt.as_deref(), typed) {
            (Some(initial), Some(typed)) if !typed.trim().is_empty() => {
                Some(format!("{initial}\n\n{typed}"))
            }
            (Some(initial), _) => Some(initial.to_owned()),
            (None, typed) => typed.map(str::to_owned),
        }
    }
}

/// A session that started.
pub struct Started {
    pub harness: Harness,
    pub connection: Connection,
    pub info: SessionInfo,
    /// What did not stop the session but the user should know.
    pub warnings: Vec<String>,
    /// How the MCP servers are doing, now and as they go on.
    pub progress: watch::Receiver<Progress>,
}

/// A session that did not start, with the warnings it gave before.
#[derive(Debug)]
pub struct StartFailure {
    pub message: String,
    pub warnings: Vec<String>,
}

/// A started session: the journal, the services and the core, wired from the command line and the
/// environment. [`Harness::shutdown`] ends what it started.
pub struct Harness {
    writer: Writer,
    services: Services,
    permissions: Permissions,
    /// Opens the other sessions of the terminal client: `/clear`, `/resume`, `/model`.
    switcher: Switcher,
    /// Runs the commands the user types after `!`, with the permissions and the sandbox of Bash.
    shell: UserShell,
    /// The skills and commands the user invokes with `/name`.
    commands: SessionCommands,
    /// The hook runs a headless `stream-json` run prints.
    hook_log: Option<Arc<HookLog>>,
    /// What the hooks that run say on the line that waits.
    hook_status: Arc<tmrw_hooks::HookStatus>,
    /// The files `FileChanged` hooks watch, until the session ends.
    _watch: Option<file_watch::FileWatch>,
    /// The language servers of the plugins, stopped with the session.
    language_servers: Option<tmrw_tools::LspDiagnostics>,
    /// The worktree the conversation may still be in when the person leaves.
    worktrees: worktree::SessionWorktrees,
    /// The scheduled prompts of the session.
    schedule: Schedule,
    /// The hooks of the session and its id, for the `Notification`s the host gives.
    notify: (tmrw_hooks::Hooks, String),
    /// The journal the session is recorded in.
    journal: PathBuf,
}

impl Harness {
    /// Opens `plan` in the journal, loads the instructions, the settings and the skills, starts
    /// the services and the core. A client that waits for nothing passes [`Startup::Immediate`]:
    /// the MCP servers then connect while the session runs.
    ///
    /// # Errors
    /// A message for the user: the journal, the MCP config or the sandbox cannot be used.
    pub async fn start(
        options: &RunOptions,
        env: Env,
        plan: SessionPlan,
        provider: Arc<dyn Provider>,
        audience: Audience,
        startup: Startup,
    ) -> Result<Started, StartFailure> {
        let mut warnings = Vec::new();
        match Self::assemble(
            options,
            env,
            plan,
            provider,
            audience,
            startup,
            &mut warnings,
        )
        .await
        {
            Ok(mut started) => {
                started.warnings = warnings;
                Ok(started)
            }
            Err(message) => Err(StartFailure { message, warnings }),
        }
    }

    async fn assemble(
        options: &RunOptions,
        mut env: Env,
        plan: SessionPlan,
        provider: Arc<dyn Provider>,
        audience: Audience,
        startup: Startup,
        warnings: &mut Vec<String>,
    ) -> Result<Started, String> {
        let cwd = env.cwd.to_string_lossy().into_owned();
        let opening = plan.opening();
        let output = match options.json_schema() {
            Some(schema) => Some(structured_output(schema, &env.cwd)?),
            None => None,
        };
        let boards = TaskBoards::default();
        let left_mode = plan.left_mode();
        let deferred_call = plan.deferred_call();
        let resumed = !matches!(options.session(), crate::options::SessionChoice::New(_));
        // A session started in Code Mode goes on only in it; one started without stays without.
        let code_mode = match plan.past_code_mode()? {
            Some(was) => {
                code_mode::resume(plan.id(), was, code_mode::requested(&env.vars), warnings)?
            }
            None => code_mode::requested(&env.vars),
        };
        let opened = plan.open(&env, &boards)?;
        let session_id = opened.id;
        let ticket_budget = options
            .ticket()
            .and_then(|ticket| link_ticket(&env, &session_id, ticket));
        if let Some(log) = crate::debug_log::DebugLog::get() {
            log.name_session(&session_id);
        }
        let writer = opened.writer;

        let model = options.model().to_owned();
        let provider_name = options
            .provider()
            .map_or_else(|| tmrw_provider::route(&model), |chosen| chosen.name());
        let permissions = Permissions::new(
            options.mode(),
            options.allowed_tools(),
            options.disallowed_tools(),
            options.add_dir(),
            &env,
            options.layers(),
            audience,
        );
        if options.offer_bypass() {
            permissions.offer_bypass();
        }
        if options.restricted() {
            permissions.restrict();
        }
        // A resumed session goes on in the mode it was left in, unless the command line names one.
        if let Some(left) = left_mode.filter(|_| options.mode().is_none()) {
            permissions.restore(left);
        }
        permissions.record_in(mode_record::ModeRecord::new(
            Arc::new(writer.clone()),
            SessionId(session_id.clone()),
        ));
        warnings.extend(permissions.warnings().iter().cloned());
        let bash = permissions.bash(env.cwd.clone(), warnings)?;
        let discovery = options.discovery(&env.vars);
        // `--bare` reaches what the session runs, as Claude Code's `CLAUDE_CODE_SIMPLE`.
        if discovery == Discovery::Bare {
            env.vars
                .insert("CLAUDE_CODE_SIMPLE".to_owned(), "1".to_owned());
        }
        // Read from the run's variables, not the process's, so that a test has its own skills.
        let home = env
            .vars
            .get("HOME")
            .filter(|home| !home.is_empty())
            .map(PathBuf::from);
        let config_dir = env
            .vars
            .get("CLAUDE_CONFIG_DIR")
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|home| home.join(".claude")));
        let claude_json = skill_doctor::claude_json(
            home.as_deref(),
            env.vars
                .get("CLAUDE_CONFIG_DIR")
                .filter(|dir| !dir.is_empty())
                .map(std::path::Path::new),
        );
        // The user's directories, the most specific first: tmrw's own, the shared `~/.agents`, and
        // the one of Claude Code (ADR 0019).
        let remote_device = tmrw_config::Dirs::from_vars(&env.vars)
            .is_ok_and(|dirs| tmrw_web::Devices::new(dirs.data()).any());
        let tmrw_dir = tmrw_config::Dirs::from_vars(&env.vars)
            .ok()
            .map(|dirs| dirs.config().to_path_buf());
        let user_dirs = tmrw_dir
            .clone()
            .into_iter()
            .chain(home.as_ref().map(|home| home.join(".agents")))
            .chain(config_dir.clone())
            .chain(foreign_dirs(&env.vars, home.as_deref()))
            .filter(|_| discovery.discovers())
            .collect::<Vec<_>>();
        // What `--bare` and `--safe-mode` leave the extensions: the folders found, the plugins of
        // `--plugin-dir`.
        let (found_config, found_tmrw) = match discovery.discovers() {
            true => (config_dir.as_deref(), tmrw_dir.as_deref()),
            false => (None, None),
        };
        let plugin_dirs = match discovery.customizes() {
            true => {
                let mut dirs = options.plugin_dir().to_vec();
                dirs.extend(plugins::PluginArchive::fetch(options.plugin_url(), warnings).await);
                dirs
            }
            false => Vec::new(),
        };
        let project_root = permissions.project_root();
        let plugins = plugins::Plugins::load(
            &plugins::PluginSources {
                config_dir: found_config,
                tmrw_dir: found_tmrw,
                root: &project_root,
                cwd: &env.cwd,
                dirs: &plugin_dirs,
                layers: options.layers(),
            },
            &env.trust,
            warnings,
        );
        let effort_settings = Arc::new(effort_settings::EffortSettings::read(
            &project_root,
            config_dir.as_deref().filter(|_| discovery.customizes()),
            options.layers(),
            &env.vars,
        ));
        let reasoning = reasoning_settings::ReasoningSettings::read(
            &project_root,
            config_dir.as_deref().filter(|_| discovery.customizes()),
            options.layers(),
            &env.vars,
        );
        let style = output_style::StyleChoice::read(
            tmrw_context::OutputStyles::load(&tmrw_context::StyleFolders::new(
                config_dir.as_deref(),
                &project_root,
                &env.cwd,
                plugins.output_styles(),
            )),
            &project_root,
            config_dir.as_deref().filter(|_| discovery.customizes()),
            options.layers(),
        );
        // The folders of `--add-dir` that exist: their skills load, and their instruction files
        // with `CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD`, as in Claude Code.
        let added = options
            .add_dir()
            .iter()
            .map(|dir| env.cwd.join(dir))
            .filter(|dir| dir.is_dir())
            .collect::<Vec<_>>();
        let roots = match discovery.discovers() {
            true => ExtensionRoots::new(&env.cwd, &user_dirs),
            false => ExtensionRoots::none(),
        };
        let roots = match options.group_folder().filter(|_| discovery.discovers()) {
            Some(folder) => roots.with_group(folder),
            None => roots,
        };
        let roots = roots
            .with_added(if discovery.customizes() { &added } else { &[] })
            .with_plugins(plugins.parts(warnings));
        // The skills of the binary, written once per version beside the journal.
        let roots = if tmrw_tools::bundled::disabled(
            bundled_disabled(&project_root, config_dir.as_deref()),
            env.vars
                .get("CLAUDE_CODE_DISABLE_BUNDLED_SKILLS")
                .map(String::as_str),
        ) {
            roots.without_bundled()
        } else {
            match env
                .journal
                .parent()
                .map(|dir| tmrw_tools::bundled::materialize(&dir.join("bundled-skills")))
            {
                Some(Ok(dir)) => roots.with_bundled(dir),
                Some(Err(error)) => {
                    warnings.push(format!("The bundled skills could not be written: {error}"));
                    roots
                }
                None => roots,
            }
        };
        let mut extensions = subagents::Extensions::load(&roots);
        if let Some(agents) = options.agents().filter(|_| discovery.customizes()) {
            warnings.extend(extensions.add_cli_agents(agents, &env.cwd, options.print()));
        }
        // `--agent`, else the `agent` setting, which only warns when no agent answers to it.
        let main_agent = match main_agent::MainAgent::chosen(
            options.agent(),
            &project_root,
            config_dir.as_deref().filter(|_| discovery.discovers()),
            options.layers(),
        ) {
            None => None,
            Some((name, true)) => Some(main_agent::MainAgent::pick(&extensions.agents, &name)?),
            Some((name, false)) => main_agent::MainAgent::pick(&extensions.agents, &name)
                .map_err(|error| warnings.push(format!("agent setting: {error}")))
                .ok(),
        };
        // A new session starts in the agent's `permissionMode`, unless the command line names a
        // mode; `bypassPermissions` only where the run allows it.
        if let Some(mode) = main_agent
            .as_ref()
            .and_then(main_agent::MainAgent::permission_mode)
            .filter(|_| options.mode().is_none() && !resumed)
        {
            permissions.restore(mode);
        }
        let initial_prompt = main_agent
            .as_ref()
            .and_then(main_agent::MainAgent::initial_prompt)
            .filter(|_| !resumed)
            .map(str::to_owned);
        let agent_colors = extensions
            .agents
            .iter()
            .filter_map(|agent| Some((agent.name.clone(), agent.color.clone()?)))
            .collect();
        // The agent's model, unless `--model` names one.
        let model = match (options.model_chosen(), &main_agent) {
            (false, Some(agent)) => agent.model(&model).unwrap_or(model),
            _ => model,
        };
        // `--disable-slash-commands` turns every skill and command off, as in Claude Code.
        if options.disable_slash_commands() || !discovery.customizes() {
            extensions.skills = Skills::default();
        }
        extensions.skills = std::mem::take(&mut extensions.skills)
            .with_overrides(skill_overrides(
                &project_root,
                config_dir.as_deref(),
                options.layers(),
            ))
            .with_listing_limits(listing_limits(
                &project_root,
                config_dir.as_deref(),
                options.layers(),
            ));
        let project_root = permissions.project_root();
        let instructions = {
            // The instructions read the user's directories from the least specific.
            let user_dirs = user_dirs.iter().rev().cloned().collect::<Vec<_>>();
            let (home, cwd, root) = (home.clone(), env.cwd.clone(), project_root.clone());
            let (config_dir, vars) = (config_dir.clone(), env.vars.clone());
            let group = options.group_folder().map(Path::to_path_buf);
            let layers = options.layers().clone();
            let discovers = discovery.discovers();
            let added = match vars
                .get("CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD")
                .is_some_and(|value| truthy(value))
            {
                true => added.clone(),
                false => Vec::new(),
            };
            tokio::task::spawn_blocking(move || {
                let user_dirs = user_dirs.iter().map(PathBuf::as_path).collect::<Vec<_>>();
                let additional = added.iter().map(PathBuf::as_path).collect::<Vec<_>>();
                let settings = memory::MemorySettings::read(&root, config_dir.as_deref(), &layers);
                let auto_memory = settings
                    .auto_memory(&vars, config_dir.as_deref(), home.as_deref(), &cwd)
                    .filter(|_| discovers);
                let sources = Sources {
                    managed: Some(managed_dir()),
                    user_dirs: &user_dirs,
                    home: home.as_deref(),
                    cwd: &cwd,
                    additional: &additional,
                    excludes: settings.excludes(),
                    memory: auto_memory.as_ref(),
                    group: group.as_deref(),
                };
                // `--bare` and `--safe-mode` find no instruction file.
                let instructions = match discovers {
                    true => Instructions::load(&sources),
                    false => Instructions::default(),
                };
                let followed = Followed {
                    nested: Nested::new(&sources, &instructions),
                    changes: Changes::new(&sources, &instructions),
                };
                (instructions, auto_memory, followed)
            })
            .await
            .map_err(|error| format!("cannot read the instructions: {error}"))?
        };
        let (instructions, auto_memory, followed) = instructions;
        if let Some(memory) = &auto_memory {
            permissions.open_memory(memory.dir());
        }
        warnings.extend(instructions.warnings().iter().cloned());
        // A headless run in `stream-json` prints hook runs.
        let hook_log = (audience == Audience::Headless
            && options.output_format() == crate::cli::OutputFormat::StreamJson)
            .then(|| Arc::new(HookLog::new(options.include_hook_events())));
        let hook_status = Arc::new(tmrw_hooks::HookStatus::default());
        let judge = judge::HookJudge::new(provider.clone(), model.clone());
        let hook_mcp = hook_mcp::HookMcp::new();
        // The hooks of the project's skills and agents run once the person trusts the folder.
        let held_back = if !env.trust.trusts_all() {
            extensions.hold_back_project_hooks(&env.cwd, &|hooks| env.trust.sift_hooks(hooks))
        } else {
            Vec::new()
        };
        // Made absolute once, so that no `cd` changes which file it is, and sealed: no call may
        // write what the shell runs before each command. Without one of the person's, the
        // session's own, which `SessionStart` and `CwdChanged` hooks write as in Claude Code.
        let env_file = env
            .vars
            .get("CLAUDE_ENV_FILE")
            .filter(|file| !file.is_empty())
            .map(|file| env.cwd.join(file))
            .unwrap_or_else(|| tmrw_tools::scratch_dir().join("session-env.sh"));
        permissions.seal(&env_file);
        let env_file = Some(env_file);
        let hooks = ToolHooks::load(
            &HookSources {
                cwd: &env.cwd,
                root: &project_root,
                home: home.as_deref(),
                config_dir: found_config,
                tmrw_dir: found_tmrw,
                stop_continuations: env
                    .vars
                    .get("CLAUDE_CODE_STOP_HOOK_BLOCK_CAP")
                    .and_then(|cap| cap.parse().ok())
                    .unwrap_or(tmrw_hooks::STOP_CONTINUATIONS),
                observer: Some(match hook_log.clone() {
                    Some(log) => log as Arc<dyn tmrw_hooks::HookObserver>,
                    None => hook_status.clone(),
                }),
                held_back: &held_back,
                plugins: &match discovery.discovers() {
                    true => plugins.hooks(warnings),
                    false => Vec::new(),
                },
                mcp: Some(hook_mcp.clone()),
                host: env.host.as_ref(),
                layers: options.layers(),
                env_file: env_file.as_deref(),
                network: permissions.network_gate(),
            },
            &env.trust,
            Some(env.journal.clone()),
            Arc::new(permissions.clone()),
            judge.clone(),
            &extensions,
            warnings,
        );
        let session_hooks = hooks.hooks().clone();
        let guard = Guard::new(&permissions, hooks);
        // The hooks of the main conversation's agent run for the whole session.
        if let Some(agent_hooks) = main_agent
            .as_ref()
            .and_then(|agent| Some((agent, agent.hooks_in(&extensions.agents)?)))
        {
            let (agent, value) = agent_hooks;
            let mut set = tmrw_hooks::HookSet::default();
            warnings
                .extend(set.add_frontmatter(tmrw_hooks::Origin::Agent(agent.name().into()), value));
            guard.hooks().scope(&session_id, set);
        }
        permissions.gate_skills(extensions.skills.gated());
        let skills = extensions.skills.clone();
        let subagents = tmrw_tools::SubagentLimits::from_vars(
            &env.vars,
            crate::settings::subagent_limit(&env.cwd, &env.vars),
        );
        // The web search budget is read once the background of the tree exists.
        let search_vars = env
            .vars
            .iter()
            .filter(|(key, _)| key.contains("WEB_SEARCH"))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        let cache_ttl = cache_ttl::read(
            &project_root,
            config_dir.as_deref(),
            &env.vars,
            options.layers(),
        );
        // Read once, at the start: the journal keeps the block and a resume sends it as it was.
        let environment = Environment::new(&Surroundings {
            additional: permissions
                .additional_directories()
                .iter()
                .map(|dir| dir.display().to_string())
                .collect(),
            ..Surroundings::probe(&env.cwd, env.vars.get("SHELL").map(String::as_str))
        });
        let bash_length = env.vars.get("BASH_MAX_OUTPUT_LENGTH").cloned();
        let edit_diff = env.vars.get("CLAUDE_CODE_BASH_EDIT_DIFF").cloned();
        let memory_limit = env.vars.get("CLAUDE_CODE_TOOL_MEMORY_LIMIT").cloned();
        MemoryCap::exclude(tmrw_tools::ProcessClass::excluded(
            env.vars
                .get("CLAUDE_CODE_TOOL_MEMORY_CGROUP_EXCLUDE")
                .map(String::as_str),
            env.vars
                .get("CLAUDE_CODE_MCP_MEMORY_CGROUP")
                .map(String::as_str),
        ));
        let reap_disabled = env
            .vars
            .get("CLAUDE_CODE_DISABLE_BG_SHELL_PRESSURE_REAP")
            .is_some_and(|value| truthy(value));
        let tasks = subagents::TaskTools::from_vars(&env.vars, audience == Audience::Headless);
        let glob = tmrw_tools::Glob::from_vars(env.cwd.clone(), &env.vars)
            .with_dirs(permissions.working_dirs())
            .with_read_denials(permissions.read_denials());
        let subagent_defaults = subagents::SubagentDefaults::from_vars(&env.vars);
        // The judge reads its mode and its key once `env.vars` has gone to the MCP settings.
        let judge_vars = env.vars.clone();
        // The language servers of the plugins, each started at the first call on a file of its.
        let lsp_servers = match discovery.discovers() && !options.restricted() {
            true => plugins.lsp_servers(&env.vars, &project_root, warnings),
            false => Vec::new(),
        };
        let lsp = tmrw_tools::Lsp::new(env.cwd.clone(), env.vars.clone(), lsp_servers, warnings);
        let lsp_diagnostics = lsp.as_ref().map(tmrw_tools::Lsp::diagnostics);
        let language_servers = lsp_diagnostics.clone();
        let tasks_reminded = env.vars.get("CLAUDE_CODE_ENABLE_TASKS").map(String::as_str)
            != Some("false")
            && env
                .vars
                .get("CLAUDE_CODE_TODO_REMINDER_MODE")
                .map(String::as_str)
                != Some("off");
        // As Claude Code: `--bare` (`CLAUDE_CODE_SIMPLE`) and `CLAUDE_CODE_DISABLE_ATTACHMENTS` join
        // no reminder to the conversation.
        let attachments = !["CLAUDE_CODE_SIMPLE", "CLAUDE_CODE_DISABLE_ATTACHMENTS"]
            .iter()
            .any(|key| {
                env.vars.get(*key).is_some_and(|value| {
                    matches!(
                        value.trim().to_ascii_lowercase().as_str(),
                        "1" | "true" | "yes" | "on"
                    )
                })
            });
        let mut settings = Settings::new(env.cwd.clone(), env.vars);
        if let Some(json) = options.layers().flag_json() {
            settings.paths = settings.paths.with_flag(json);
        }
        settings.config = match discovery.customizes() {
            true => options.mcp_config().to_vec(),
            false => Vec::new(),
        };
        settings.strict = options.strict_mcp_config() || !discovery.discovers();
        let joins_ide = options.ide()
            || settings.env.contains_key("CLAUDE_CODE_SSE_PORT")
            || settings
                .env
                .get("CLAUDE_CODE_AUTO_CONNECT_IDE")
                .is_some_and(|v| {
                    matches!(
                        v.trim().to_lowercase().as_str(),
                        "1" | "true" | "yes" | "on"
                    )
                });
        if let Some(ide) = joins_ide
            .then(|| settings.paths.ide_to_join(&settings.env))
            .flatten()
        {
            settings.config.push(ide.config());
        }
        settings.roots = permissions.mcp_roots();
        settings.connect_on_use = true;
        settings.plugins = plugins.mcp_servers(warnings);
        settings.withheld = env.trust.withheld_servers();
        if code_mode {
            settings.unused = code_mode::unused_servers();
        }
        let channels = tmrw_mcp::Channels::new(
            options.channels().to_vec(),
            std::fs::read_to_string(managed_dir().join("managed-settings.json"))
                .ok()
                .and_then(|text| serde_json::from_str(&text).ok())
                .map(|managed| tmrw_mcp::ChannelPolicy::from_settings(&managed))
                .unwrap_or_default(),
        );
        settings.channels = channels.clone();
        settings.sdk = env.sdk_mcp.clone();
        settings.elicitation_hooks = Some(Arc::new(
            elicitation_hooks::SessionElicitationHooks::new(session_hooks, session_id.clone()),
        ));
        let (mut services, mcp_warnings) =
            Services::start(settings, &guard, startup, subagents).await?;
        hook_mcp.install(services.mcp_control().roster());
        if ide_diff::IdeDiff::wanted(&judge_vars) {
            permissions.show_diffs_in(ide_diff::IdeDiff::new(services.mcp_control().roster()));
        }
        // The skills the servers serve join as `server:skill`.
        services
            .mcp_control()
            .roster()
            .serve_skills_to(skills.clone());
        // Not in `-p`, which ends with its commands.
        if audience == Audience::Terminal && !reap_disabled {
            services.reap_under_pressure();
        }
        warnings.extend(mcp_warnings);
        if code_mode {
            let unused = code_mode::unused_servers();
            warnings.extend(
                services
                    .mcp_servers()
                    .iter()
                    .filter_map(|server| server["name"].as_str())
                    .filter(|name| unused.contains(*name))
                    .map(code_mode::unused_server_warning),
            );
        }
        // Only a client without a person at the screen hands the questions to a tool.
        if let Some(name) = options.permission_prompt_tool()
            && name != STDIO
            && audience == Audience::Headless
            && options.permission_prompts() == PermissionPrompts::Host
        {
            let tool = services.mcp_tool(name, "--permission-prompt-tool")?;
            permissions.delegate(PromptTool::new(tool));
        }
        // What `/model` changes beside the core: the profile of the model in use.
        let profiles = ProfileRule::new(options.provider().map(LoginProvider::name), env.local);
        let active = ActiveModel::new(profiles, model.clone());
        judge.follow(active.clone());
        // The judge of the gray zone: only the user's own `tmrw.jsonc` sets it (#73). Its small
        // model follows the model in use; its opinions go to the journal.
        let small = gray_zone::SmallModel::new(provider.clone(), active.clone());
        let user_settings = tmrw_dir.as_deref().and_then(|dir| {
            let found = options
                .layers()
                .apply_user(tmrw_policy::SettingsFiles::read_user_tmrw(dir));
            let file = found.files().first()?;
            serde_json::from_str::<serde_json::Value>(file.json()).ok()
        });
        let (zone, judge_warnings) =
            gray_zone::GrayZone::configured(user_settings.as_ref(), &judge_vars, Arc::new(small));
        warnings.extend(judge_warnings);
        permissions.judge_with(zone.journaled(Arc::new(writer.clone())));
        if let Some(guard) =
            injection::InjectionGuard::configured(user_settings.as_ref(), &judge_vars)
        {
            permissions.guard_injection_with(guard);
        }
        let context = instructions.render();
        // Snapshots are for `/undo` and `/diff`, which only the terminal client has. They live
        // beside the journal, one shadow git per project.
        let checkpoints = (audience == Audience::Terminal
            || (audience == Audience::Headless
                && std::env::var_os("CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING").is_some()))
        .then(|| env.journal.parent())
        .flatten()
        .map(|data| {
            Arc::new(Checkpoints::new(
                ShadowRepo::for_project(&data.join("shadow"), &env.cwd).with_user_global_ignore(),
                session_id.clone(),
            ))
        });
        let bash_chars = crate::settings::bash_output_chars(
            &env.cwd,
            config_dir.as_deref(),
            bash_length.as_deref(),
        );
        let bash = match bash_chars {
            Some(chars) => bash.with_max_output_chars(chars),
            None => bash,
        };
        // The `bin` folders of the plugins, as Claude Code adds them to the commands' `PATH`.
        let bash = bash.with_path(plugins.bin_dirs());
        // The files a command changes, compared in the shadow git of the snapshots.
        let edit_diff =
            crate::settings::bash_edit_diff(&env.cwd, config_dir.as_deref(), edit_diff.as_deref());
        let bash = match env.journal.parent().filter(|_| edit_diff) {
            Some(data) => bash.with_edit_diff(
                ShadowRepo::for_project(&data.join("shadow"), &env.cwd).with_user_global_ignore(),
            ),
            None => bash,
        };
        let bash = match env_file {
            Some(file) => bash.with_env_file(file),
            None => bash,
        };
        let bash = match crate::settings::shell_environment_policy(config_dir.as_deref()) {
            Some(policy) => {
                policy.clone().install();
                bash.with_env_policy(policy)
            }
            None => bash,
        };
        // One memory cgroup for all the commands; without it, they run uncapped.
        let bash = match MemoryCap::from_env(memory_limit.as_deref()) {
            Ok(Some(cap)) => bash.with_memory_cap(cap),
            Ok(None) => bash,
            Err(why) => {
                tracing::debug!("CLAUDE_CODE_TOOL_MEMORY_LIMIT: commands run uncapped: {why}");
                bash
            }
        };
        let tool_output = tool_output_budget(&env.cwd, tmrw_dir.as_deref(), bash_chars, warnings);
        let (policy, stagnation) = context_policy(
            &env.cwd,
            tmrw_dir.as_deref(),
            audience == Audience::Terminal,
            warnings,
        );
        let router = router_mode(&env.cwd, tmrw_dir.as_deref(), warnings);
        let progress = progress_interval(&env.cwd, tmrw_dir.as_deref(), warnings);
        let mut context_policy = ContextPolicy {
            cache_ttl,
            ..policy
        };
        // `--autocompact` wins over `context.autocompact` for this session.
        if let Some(autocompact) = options.autocompact() {
            context_policy.autocompact = autocompact;
        }
        // The commands the user types are theirs: no hook runs on them.
        let shell = UserShell::new(Guarded::new(
            bash.clone(),
            &Guard::new(&permissions, ToolHooks::default()),
        ));
        let reader: commands::PluginReader = {
            let (config, tmrw, root, cwd) = (
                found_config.map(Path::to_path_buf),
                found_tmrw.map(Path::to_path_buf),
                project_root.clone(),
                env.cwd.clone(),
            );
            let (dirs, layers, trust) = (
                plugin_dirs.clone(),
                options.layers().clone(),
                env.trust.clone(),
            );
            Arc::new(move || {
                plugins::Plugins::load(
                    &plugins::PluginSources {
                        config_dir: config.as_deref(),
                        tmrw_dir: tmrw.as_deref(),
                        root: &root,
                        cwd: &cwd,
                        dirs: &dirs,
                        layers: &layers,
                    },
                    &trust,
                    &mut Vec::new(),
                )
                .parts(&mut Vec::new())
            })
        };
        let skill_source =
            commands::SkillSource::new(roots, permissions.clone()).with_plugins(reader);
        skill_source.reload_on_hook(guard.hooks(), &skills);
        let (shells, background) = (services.shells(), services.background());
        guard.hooks().on_background_tasks(move || {
            let mut tasks = shells.in_flight();
            tasks.extend(background.in_flight());
            tasks
        });
        // Deferred as in Claude Code: the session moves into a git worktree and back.
        let worktrees = tmrw_worktree::Worktrees::new(
            guard.hooks().clone(),
            tmrw_worktree::WorktreeSettings::load(&project_root, home.as_deref()),
        );
        let session_worktrees = worktree::SessionWorktrees::new(
            permissions.clone(),
            worktrees.clone(),
            services.background(),
        )
        .with_dir(cd::SessionDir::new(
            home.clone(),
            permissions.clone(),
            guard.hooks().clone(),
            judge_vars.clone(),
        ));
        let slash_commands = SessionCommands::new(
            skills.clone(),
            Arc::new(
                SkillShell::new(bash.clone(), permissions.clone())
                    .with_hooks(guard.hooks().clone(), project_root.clone()),
            ),
            guard.hooks().clone(),
            project_root.clone(),
            services.mcp_control().roster(),
            permissions.skill_turns(),
            skill_source.clone(),
        )
        .with_chrome(services.mcp_control())
        .with_adder(
            add_dir::DirectoryAdder::new(
                env.cwd.clone(),
                home.clone(),
                permissions.clone(),
                skills.clone(),
                skill_source,
                guard.hooks().clone(),
            )
            .with_instructions(
                judge_vars
                    .get("CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD")
                    .is_some_and(|value| truthy(value))
                    .then(|| followed.nested.added_rules()),
            ),
        )
        .with_dir(cd::SessionDir::new(
            home.clone(),
            permissions.clone(),
            guard.hooks().clone(),
            judge_vars.clone(),
        ))
        .with_worktrees(session_worktrees.clone())
        .with_suggester(judge.clone())
        .with_rules(permission_rules::PermissionRules::new(permissions.clone()))
        .with_plugin_home_of(&env.cwd, &judge_vars)
        .with_fewer(fewer_prompts::FewerPrompts::new(
            permissions.clone(),
            env.journal.clone(),
            env.cwd.clone(),
        ))
        .with_new_init(
            judge_vars
                .get("CLAUDE_CODE_NEW_INIT")
                .is_some_and(|value| truthy(value)),
        );
        let slash_commands = match audience {
            Audience::Terminal => match judge_vars
                .get("DISABLE_DOCTOR_COMMAND")
                .filter(|value| truthy(value))
            {
                None => match tmrw_config::Dirs::from_vars(&judge_vars) {
                    Ok(dirs) => slash_commands.with_checkup(crate::doctor::Checkup::new(
                        &env.cwd,
                        dirs,
                        &judge_vars,
                    )),
                    Err(_) => slash_commands,
                },
                Some(_) => slash_commands,
            }
            .with_importer_if(crate::import::Importer::new(&env.cwd, &judge_vars))
            .with_agents(agent_files::AgentFiles::new(
                extensions.agents.clone(),
                &project_root,
                config_dir.as_deref(),
            ))
            .with_memory(
                commands::MemoryFiles::new(
                    config_dir.as_ref().map(|dir| dir.join("CLAUDE.md")),
                    env.cwd.join("CLAUDE.md"),
                    instructions.loaded().map(|file| {
                        (
                            file.memory_type,
                            file.path.to_path_buf(),
                            file.parent.map(Path::to_path_buf),
                        )
                    }),
                    auto_memory
                        .as_ref()
                        .map(|memory| memory.dir().to_path_buf()),
                )
                .with_written(env.journal.clone())
                .for_dialog(
                    home.clone(),
                    extensions
                        .agents
                        .iter()
                        .filter_map(|agent| {
                            let scope = agent.memory?;
                            let name = match scope {
                                tmrw_tools::MemoryScope::User => "user",
                                tmrw_tools::MemoryScope::Project => "project",
                                tmrw_tools::MemoryScope::Local => "local",
                            };
                            let dir =
                                scope.dir(&agent.name, config_dir.as_deref(), &project_root)?;
                            Some((agent.name.clone(), name, dir))
                        })
                        .collect(),
                    config_dir.as_ref().map(|dir| dir.join("settings.json")),
                    (discovery == Discovery::Safe).then(|| {
                        "off in safe mode · restart without --safe-mode to re-enable".to_owned()
                    }),
                ),
            ),
            Audience::Headless | Audience::Inbox => slash_commands,
        }
        .with_style(style.clone())
        .with_doctor(skill_doctor::SkillDoctor::new(
            env.journal.clone(),
            claude_json,
            env.cwd.display().to_string(),
        ));
        // Plan mode: its files beside the user's settings, as Claude Code's are in `~/.claude`.
        let plans_dir = tmrw_dir.as_ref().map(|dir| dir.join("plans"));
        let plans = Arc::new(planning::Plans::new(plans_dir, permissions.clone()));
        services.deferred().add([
            Arc::new(Guarded::new(session_worktrees.enter_tool(), &guard)) as Arc<dyn Tool>,
            Arc::new(Guarded::new(session_worktrees.exit_tool(), &guard)),
        ]);
        // `claude -p` disables the plan tools: nobody is there to approve.
        services.background().searches().configure(&search_vars);
        let disabled = match audience {
            Audience::Terminal => {
                // A person may prompt: a turn ends while monitors run, and what they report
                // later starts a turn of its own.
                services.background().wake_between_turns();
                services.deferred().add([
                    Arc::new(Guarded::new(
                        planning::EnterPlanMode::new(plans.clone()),
                        &guard,
                    )) as Arc<dyn Tool>,
                    Arc::new(Guarded::new(
                        planning::ExitPlanMode::new(plans.clone()),
                        &guard,
                    )),
                ]);
                Vec::new()
            }
            Audience::Headless if tasks == subagents::TaskTools::Off => vec![
                planning::ENTER,
                planning::EXIT,
                "TaskCreate",
                "TaskGet",
                "TaskList",
                "TaskUpdate",
            ],
            Audience::Headless | Audience::Inbox => vec![planning::ENTER, planning::EXIT],
        };
        let (reminded_skills, reminded_cwd, reminded_permissions, reminded_style) = (
            skills.clone(),
            env.cwd.clone(),
            permissions.clone(),
            style.clone(),
        );
        let mut selection = ToolSelection::new(options.tools(), options.disallowed_tools());
        if options.restricted() {
            selection = selection.restricted();
        }
        let deferred = services.deferred();
        let offered = selection.clone();
        let instruction_files = discovery.discovers();
        let heard = hooks::InstructionsHeard::new(guard.hooks(), &instructions);
        // As in Claude Code: `CLAUDE_CODE_ENABLE_TASKS=false` or
        // `CLAUDE_CODE_TODO_REMINDER_MODE=off` turn the reminder of the task tools off.
        // Claude Code's `-p` offers no task tool, so it never tells this reminder there.
        let remind_tasks =
            audience != Audience::Headless && offered.keeps("TaskUpdate") && tasks_reminded;
        let reminded_boards = boards.clone();
        let reminded_channels = channels.clone();
        let reminded_background = services.background();
        let reminders: ReminderFactory = Arc::new(move |id: &SessionId, past: &[Recalled]| {
            if !attachments {
                return Box::new(reminders::Chained(Vec::new())) as Box<dyn tmrw_core::Reminders>;
            }
            let mut chain: Vec<Box<dyn tmrw_core::Reminders>> = vec![Box::new(
                planning::PlanReminders::new(plans.clone(), id.0.clone(), past),
            )];
            // `--bare` and `--safe-mode` follow no instruction file either.
            if instruction_files {
                chain.push(Box::new(reminders::InstructionReminders::new(
                    followed.nested.clone(),
                    followed.changes.clone(),
                    past,
                    heard.clone().map(|heard| (heard, id.0.clone())),
                )));
            }
            if !reminded_permissions.can_ask() {
                chain.push(Box::new(reminders::UnattendedReminders::new(past)));
            }
            chain.push(Box::new(reminders::SkillReminders::new(
                reminded_skills.clone(),
                reminded_cwd.clone(),
                reminded_permissions.clone(),
                past,
            )));
            chain.push(Box::new(reminders::DeferredReminders::new(
                {
                    let offered = offered.clone();
                    DeferredAnnouncer::new(deferred.clone(), move |name| offered.keeps(name))
                },
                past,
            )));
            // As in Claude Code, only a conversation that can run commands is told.
            if let Some(diagnostics) = lsp_diagnostics
                .as_ref()
                .filter(|_| offered.keeps("Bash") || offered.keeps("PowerShell"))
            {
                chain.push(Box::new(reminders::LspReminders::new(diagnostics.clone())));
            }
            chain.push(Box::new(reminders::IdeReminders::new(
                reminded_channels.clone(),
            )));
            chain.push(Box::new(blocked::BlockedReminders::new(
                reminded_permissions.blocked(),
            )));
            if remind_tasks {
                chain.push(Box::new(reminders::TaskReminders::new(
                    reminded_boards.clone(),
                    id.0.clone(),
                    past,
                )));
            }
            // Last: what it told is read back from the end of the message on a resume.
            chain.push(Box::new(
                reminded_style
                    .reminders(past)
                    .waiting_on(reminded_background.clone(), id.0.clone()),
            ));
            Box::new(reminders::Chained(chain)) as Box<dyn tmrw_core::Reminders>
        });
        let framing = Arc::new(Framing {
            profiles,
            system: SystemPrompt::new(
                options.system_prompt().map(str::to_owned).or_else(|| {
                    let agent = main_agent.as_ref()?;
                    Some(agent.prompt(config_dir.as_deref(), &env.cwd))
                }),
                &cwd,
                services.note().into_iter().collect(),
            )
            .with_addition(options.append_system_prompt().map(str::to_owned))
            .with_subagent_addition(options.append_subagent_system_prompt().map(str::to_owned))
            .with_code_mode(code_mode.then(|| code_mode::prompt(tmrw_tools::REPL_PART_CHARS))),
            effort: options.effort(),
            settings: effort_settings,
            reasoning,
        });
        let schedule = Schedule::new(Scheduler::new(
            session_id.clone(),
            &project_root,
            jiff::tz::TimeZone::system(),
            Jitter::default(),
        ));
        guard.hooks().on_session_crons({
            let schedule = schedule.clone();
            move || {
                let jobs = schedule
                    .with(|scheduler| scheduler.list())
                    .unwrap_or_default();
                jobs.iter().map(tmrw_tools::cron_entry).collect()
            }
        });
        let tools = subagents::registry(
            &env.cwd,
            extensions,
            Recording {
                journal: Some(Arc::new(writer.clone())),
                tool_output: tool_output.clone(),
                context: context_policy.clone(),
                checkpoints: checkpoints.clone(),
            },
            subagents::Target {
                provider: provider.clone(),
                active: active.clone(),
                effort: options.effort(),
                defaults: subagent_defaults,
                framing: framing.clone(),
                context: context.clone(),
                environment: environment.clone(),
                selection,
                main_agent,
                max_turns: options.max_turns(),
                advisor: options.advisor().map(str::to_owned),
                router,
                judge: judge.clone(),
                output,
                disabled,
                tasks,
                boards: boards.clone(),
                teammates: crate::teammate_panes::watcher(
                    options.teammate_mode(),
                    &judge_vars,
                    &env.journal,
                ),
                schedule: schedule.clone(),
                glob,
                config_dir: config_dir.clone(),
                lsp,
                code_mode,
                worktrees: worktrees.clone(),
                artifacts: Some((
                    Arc::new(crate::artifacts::JournalShelf::new(
                        env.journal.clone(),
                        session_id.clone(),
                    )),
                    PathBuf::from(&cwd),
                )),
                notifier: Some((
                    Arc::new(crate::notifier::SessionNotifier::new(
                        tmrw_core::Inbox::new(Arc::new(writer.clone())),
                        SessionId(session_id.clone()),
                        PathBuf::from(&cwd),
                        audience == Audience::Terminal,
                    )),
                    remote_device,
                )),
            },
            &guard,
            bash,
            &services,
        );
        // Offered only when the Router is on: it answers the requests (granted or refused).
        if router == tmrw_core::RouterMode::On {
            services
                .deferred()
                .add([Arc::new(tmrw_tools::RequestEffort) as Arc<dyn tmrw_tools::Tool>]);
        }
        let tool_names = (tools.factory)()
            .specs()
            .into_iter()
            .map(|spec| spec.name)
            .collect::<Vec<_>>();

        let switcher = Switcher::new(Setup {
            template: Template {
                provider,
                tools: tools.factory,
                framing,
                context,
                environment,
                journal: Arc::new(writer.clone()),
                max_turns: options.max_turns(),
                tool_output,
                context_policy,
                stagnation,
                progress,
                router,
                reminders,
                hooks: guard.hooks().clone(),
                skill_turns: permissions.skill_turns(),
                repository: Arc::new(checkout::GitCheckout::new(
                    PathBuf::from(&cwd),
                    session_worktrees.shown(),
                )),
                checkpoints: checkpoints.clone(),
                forker: tools.forker,
                // `-p` keeps Claude Code's `--max-budget-usd` alone.
                ticket_budget: ticket_budget
                    .map(|budget| (budget, tmrw_core::Inbox::new(Arc::new(writer.clone())))),
                unattended: (audience == Audience::Inbox).then(|| {
                    let project = env
                        .cwd
                        .file_name()
                        .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
                    (project, tmrw_core::Inbox::new(Arc::new(writer.clone())))
                }),
                postmortem: auto_memory.as_ref().map(|memory| {
                    (
                        memory.dir().to_path_buf(),
                        judge.clone() as Arc<dyn tmrw_hooks::Judge>,
                    )
                }),
                missions: Arc::new(mission::JournalMission::new(env.journal.clone())),
                insights: Arc::new(insights::JournalReport::new(env.journal.clone())),
                recall: Arc::new(recall::JournalRecall::new(
                    env.journal.clone(),
                    env.cwd.to_string_lossy().into_owned(),
                    config_dir.clone(),
                )),
                catalog: Arc::new(slash_commands.clone()),
                worktrees: Arc::new(worktree::PoolCleaner::new(
                    worktrees.clone(),
                    project_root.clone(),
                )),
                plan_b: tmrw_config::Dirs::from_vars(&judge_vars).ok().map(|dirs| {
                    let registry = dirs.accounts_registry();
                    tmrw_core::PlanB::new(
                        tmrw_core::Inbox::new(Arc::new(writer.clone())),
                        move || crate::accounts::plan_b_choices(&registry),
                    )
                }),
                executors: Arc::new(crate::acp::client::Executors::new(
                    user_dir_for_executors(&env.cwd, tmrw_dir.as_deref()),
                    permissions.sandbox_handle(),
                    env.cwd.clone(),
                )),
                signals: tmrw_jev(&judge_vars),
                budget_usd: match (audience, &tmrw_dir) {
                    (Audience::Terminal, Some(dir)) => options.max_budget_usd().or_else(|| {
                        let group = tmrw_config::Dirs::from_vars(&judge_vars)
                            .ok()
                            .and_then(|dirs| {
                                crate::projects::SessionGroup::of(dirs.data(), &env.cwd)
                            })
                            .and_then(|group| group.group().settings().budget_cents)
                            .map(|cents| cents as f64 / 100.0);
                        crate::settings::session_budget(&env.cwd, dir, None, group)
                    }),
                    _ => None,
                },
            },
            journal: env.journal.clone(),
            cwd: cwd.clone(),
            account: env.account.clone(),
            permissions: permissions.clone(),
            provider: provider_name,
            chosen: options.provider().is_some(),
            router,
            pinned: options.model_chosen(),
            active,
            boards,
            shells: services.shells(),
            session: session_id.clone(),
            model: model.clone(),
            claude_dir: config_dir.clone(),
        });
        let start = opened.history.start();
        let (commands, events) = switcher
            .core(&model, opening)
            .with_session_start(start)
            .open(SessionId(session_id.clone()), opened.history);
        let events = switcher.watch(events);
        channel_inbox::forward(&channels, commands.clone());
        let events = channel_inbox::relay_permissions(&channels, events);
        // Only the screen shows the lines of a message as they come.
        let events = match audience {
            Audience::Terminal => {
                message_display::MessageDisplay::wrap(guard.hooks().clone(), events)
            }
            Audience::Headless | Audience::Inbox => events,
        };
        let info = SessionInfo {
            id: session_id,
            cwd,
            effort: switcher.effort(&model),
            model,
            permission_mode: permissions.mode(),
            initial_prompt,
            account: env.account,
            tool_names,
            instructions: instructions.paths().map(PathBuf::from).collect(),
            skills: skills.skill_names(),
            slash_commands: skills.command_names(),
            plugins: plugins.describe(),
            plugin_errors: plugins.errors(),
            output_style: style.chosen(),
            additional_directories: add_dir::told_directories(
                &permissions.additional_directories(),
                &project_root,
                config_dir.as_deref(),
            ),
            untrusted_ran: env.trust.untrusted_ran().to_vec(),
            mcp_servers: services.mcp_servers(),
            mcp_server_errors: services.mcp_server_errors(),
            agent_colors,
            deferred_call,
        };
        let progress = services.progress();
        let watch = file_watch::FileWatch::start(
            guard.hooks(),
            switcher.clone(),
            &env.cwd,
            config_dir.as_deref(),
        );
        hooks::instructions_loaded(guard.hooks(), &info.id, &instructions);
        Ok(Started {
            harness: Self {
                writer,
                services,
                permissions,
                switcher,
                shell,
                commands: slash_commands,
                hook_log,
                hook_status,
                _watch: watch,
                language_servers,
                worktrees: session_worktrees.clone(),
                schedule,
                notify: (guard.hooks().clone(), info.id.clone()),
                journal: env.journal.clone(),
            },
            connection: Connection { commands, events },
            info,
            warnings: Vec::new(),
            progress,
        })
    }

    /// The scheduled prompts of the session, fired by [`crate::schedule_host::ScheduleHost`].
    pub fn schedule(&self) -> Schedule {
        self.schedule.clone()
    }

    /// The permissions of the session, to change while it runs: the rules and the mode.
    pub fn permissions(&self) -> Permissions {
        self.permissions.clone()
    }

    /// Stops the background task `id` (`stop_task` of an SDK client), as `TaskStop` would.
    ///
    /// # Errors
    /// No task runs under `id`.
    pub fn stop_task(&self, id: &str) -> Result<String, String> {
        tmrw_tools::TaskStop::new(self.services.shells())
            .with_agents(self.services.background())
            .stop(id)
    }

    /// The output style in force and the available ones, for the `initialize` answer.
    pub fn style_told(&self) -> Option<serde_json::Value> {
        self.commands.style_told()
    }

    /// Whether the files are snapshotted in this run (`rewind_files`).
    pub fn checkpointing(&self) -> bool {
        std::env::var_os("CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING").is_some()
    }

    /// What reconnects, enables and disables the MCP servers of the session.
    pub fn mcp_control(&self) -> tmrw_mcp::Control {
        self.services.mcp_control()
    }

    /// The `mcp_servers` of the session as they stand now: name, status and source of each.
    pub fn mcp_servers(&self) -> Vec<serde_json::Value> {
        self.services.mcp_servers()
    }

    /// What the terminal client asks to change the session or its model.
    pub fn host(&self) -> Arc<dyn SessionHost> {
        Arc::new(self.switcher.clone())
    }

    /// What `/mcp` acts on: the MCP servers of the session. Their answers go to `updates`.
    pub fn mcp(&self, updates: mpsc::UnboundedSender<Update>) -> Arc<dyn McpServers> {
        Arc::new(ScreenMcp {
            control: self.services.mcp_control(),
            updates,
            resources: Arc::default(),
        })
    }

    /// What runs the commands the user types after `!`. No snapshot of the files is taken for
    /// them: `/undo` takes back what the model did, not what the user did.
    pub fn shell(&self) -> Arc<dyn Shell> {
        Arc::new(self.shell.clone())
    }

    /// Tells the end of each background hook among the hook notices (verbose mode).
    pub fn tell_background_hooks(&self, on: bool) {
        self.notify.0.tell_background(on);
    }

    /// `Notification` of type `auth_success`, for a login that succeeded in the session.
    pub fn auth_success(&self) -> Arc<dyn Fn() + Send + Sync> {
        let (hooks, session) = self.notify.clone();
        Arc::new(move || {
            hooks::notify(
                &hooks,
                &session,
                "auth_success",
                "Authentication succeeded",
                None,
            );
        })
    }

    /// What the `statusMessage` of the hook that runs says, for the line that waits.
    pub fn hook_status(&self) -> Arc<tmrw_hooks::HookStatus> {
        self.hook_status.clone()
    }

    /// The hook runs heard since the last call, for a run that prints them.
    pub fn take_hook_lines(&self) -> Vec<tmrw_hooks::HookLine> {
        self.hook_log
            .as_ref()
            .map_or_else(Vec::new, |log| log.take())
    }

    /// A prompt as the model gets it: `/name args` loads the skill or command `name` of the
    /// session `session`, as Claude Code does.
    pub async fn expand(&self, prompt: &str, session: &str) -> Expansion {
        self.commands.expand(prompt, session).await
    }

    /// What loads the skills and commands the terminal client invokes with `/name`.
    pub fn commands(&self) -> Arc<dyn SlashCommands> {
        Arc::new(self.commands.clone())
    }

    /// The journal the session is recorded in.
    pub fn journal(&self) -> &Path {
        &self.journal
    }

    /// The error that stopped the journal from recording, once.
    pub fn journal_error(&self) -> Option<String> {
        self.writer.take_error()
    }

    /// Ends what the session started: `SessionEnd` hooks, the commands left in the background
    /// (`claude -p` waits for them; tmrw does not) and the MCP servers.
    pub async fn shutdown(self, ending: Ending) {
        let session = self.switcher.session_id();
        if matches!(ending, Ending::PromptInputExit) {
            eprintln!("{}", self.worktrees.farewell(&session).await);
        }
        let reason = match ending {
            Ending::PromptInputExit => "prompt_input_exit",
            Ending::Other => "other",
        };
        hooks::session_end(self.switcher.hooks(), &session, reason).await;
        if let Some(servers) = &self.language_servers {
            servers.shutdown().await;
        }
        self.services.shutdown().await;
    }
}

/// The resources of the `@` menu as listed, and when the next listing may start.
type Listed = (Vec<(String, String)>, Option<std::time::Instant>);

/// `/mcp` on the screen: the servers answer in a task, and the answer comes back as a notice.
struct ScreenMcp {
    control: tmrw_mcp::Control,
    updates: mpsc::UnboundedSender<Update>,
    /// The resources of the `@` menu as last listed, and when the next listing may start.
    resources: Arc<std::sync::Mutex<Listed>>,
}

/// How long the `@` menu shows the resources it has before it lists them again.
const RESOURCES_FRESH: Duration = Duration::from_secs(5);

impl McpServers for ScreenMcp {
    fn command(&self, args: String) {
        let (control, updates) = (self.control.clone(), self.updates.clone());
        tokio::spawn(async move {
            let shown = updates.clone();
            let mut show = move |line: String| {
                let _ = shown.send(Update::Notice(Level::Info, line));
            };
            let answer = control.command(&args, &mut show).await;
            let _ = updates.send(Update::Notice(Level::Info, answer));
        });
    }

    fn read_resource(
        &self,
        server: String,
        uri: String,
    ) -> futures::future::BoxFuture<'static, Option<Result<String, String>>> {
        let control = self.control.clone();
        Box::pin(async move { control.read_resource(&server, &uri).await })
    }

    fn resources(&self) -> Vec<(String, String)> {
        let mut held = self
            .resources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = std::time::Instant::now();
        if held.1.is_none_or(|next| now >= next) {
            held.1 = Some(now + RESOURCES_FRESH);
            let (control, resources) = (self.control.clone(), self.resources.clone());
            tokio::spawn(async move {
                let mut listed = control.mentionable_resources().await;
                listed.extend(control.mentionable_templates().await);
                resources
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .0 = listed;
            });
        }
        held.0.clone()
    }
}

/// The `StructuredOutput` tool of `--json-schema`, whose value is the schema itself or, when it is
/// no JSON, the path of a file that holds it (relative to `cwd`).
///
/// # Errors
/// Claude Code's messages: the value is not JSON, or not a JSON Schema that tmrw can use.
fn structured_output(schema: &str, cwd: &Path) -> Result<Arc<dyn Tool>, String> {
    let schema = match serde_json::from_str::<serde_json::Value>(schema) {
        Ok(schema) => schema,
        Err(error) => {
            let path = cwd.join(schema);
            if !path.is_file() {
                return Err(format!("--json-schema is not valid JSON: {error}"));
            }
            let text = std::fs::read_to_string(&path).map_err(|error| {
                format!("cannot read --json-schema {}: {error}", path.display())
            })?;
            serde_json::from_str(&text).map_err(|error| {
                format!(
                    "--json-schema {} is not valid JSON: {error}",
                    path.display()
                )
            })?
        }
    };
    let tool = StructuredOutput::new(schema).map_err(|error| format!("--json-schema {error}"))?;
    Ok(Arc::new(tool))
}

/// Why a session ends, as `SessionEnd` hooks read it in `reason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ending {
    /// The person left the terminal client from its prompt.
    PromptInputExit,
    /// The run ended, or was interrupted.
    Other,
}

/// The budget of the tool results from `context.tool_output` in `tmrw.jsonc`. A file that cannot
/// give it is a warning, and the defaults apply. `bash_chars`, Claude Code's
/// `bashOutputMaxChars`, is the budget of Bash unless `tmrw.jsonc` names one.
fn tool_output_budget(
    cwd: &std::path::Path,
    user_dir: Option<&std::path::Path>,
    bash_chars: Option<usize>,
    warnings: &mut Vec<String>,
) -> ToolOutputBudget {
    let config = user_dir.map(|dir| tmrw_config::Config::load(cwd, dir));
    let settings = match config.as_ref().map(tmrw_config::Config::tool_output) {
        Some(Ok(settings)) => Some(settings),
        Some(Err(error)) => {
            warnings.push(format!(
                "{error}: the default budget of tool results applies"
            ));
            None
        }
        None => None,
    };
    let (tokens, preview, mut per_tool, summarize) = match settings {
        Some(settings) => (
            settings.budget_tokens,
            settings.preview_chars,
            settings.per_tool,
            settings.summarize.unwrap_or(false),
        ),
        None => (None, None, Default::default(), false),
    };
    if let Some(chars) = bash_chars {
        per_tool
            .entry("Bash".to_owned())
            .or_insert((chars as u64).div_ceil(tmrw_context::BYTES_PER_TOKEN));
    }
    ToolOutputBudget::new(tokens, preview, per_tool).with_summary(summarize)
}

/// The settings of the context engine from `context.*` in `tmrw.jsonc`: when the cost model
/// rewrites the context, and with which prices and weights. A file that cannot give them is a
/// warning, and the defaults apply. Only a session with a person at the screen lets the model
/// weigh the wait of a compaction. With it, when a session is stuck (`context.stagnation`).
fn context_policy(
    cwd: &std::path::Path,
    user_dir: Option<&std::path::Path>,
    interactive: bool,
    warnings: &mut Vec<String>,
) -> (ContextPolicy, StagnationThresholds) {
    let defaults = ContextPolicy {
        interactive,
        ..ContextPolicy::default()
    };
    let Some(user_dir) = user_dir else {
        return (defaults, StagnationThresholds::default());
    };
    match tmrw_config::Config::load(cwd, user_dir).context() {
        Ok(settings) => (
            ContextPolicy {
                autocompact: match settings.autocompact {
                    None | Some(AutocompactSetting::On) => Autocompact::On,
                    Some(AutocompactSetting::Off) => Autocompact::Off,
                    Some(AutocompactSetting::Quality(tokens)) => Autocompact::Quality(tokens),
                },
                quality_tokens: settings.quality_tokens,
                hard_percent: settings.hard_percent,
                margin: settings.margin,
                quality_weight: settings.quality_weight,
                latency_weight: settings.latency_weight,
                horizon_turns: settings.horizon_turns,
                cold_cleanup: settings.cold_cleanup.unwrap_or(defaults.cold_cleanup),
                compact_prompt: settings.compact_prompt.clone(),
                interactive,
                prices: PriceOverride {
                    read: settings.prices.read,
                    write: settings.prices.write,
                    output: settings.prices.output,
                    ttl: settings.prices.ttl_secs.map(Duration::from_secs),
                },
                relay: RelayPolicy {
                    enabled: settings.relay.enabled.unwrap_or(defaults.relay.enabled),
                    margin: settings
                        .relay
                        .margin_secs
                        .map_or(defaults.relay.margin, Duration::from_secs),
                    max_prepare: settings
                        .relay
                        .max_prepare
                        .map_or(defaults.relay.max_prepare, |count| {
                            u32::try_from(count).unwrap_or(u32::MAX)
                        }),
                    max_pings: match settings.keepalive.enabled {
                        Some(false) => 0,
                        _ => settings
                            .keepalive
                            .max_pings
                            .map_or(defaults.relay.max_pings, |count| {
                                u32::try_from(count).unwrap_or(u32::MAX)
                            }),
                    },
                },
                stagger: std::env::var("CLAUDE_CODE_WORKFLOW_PREFIX_STAGGER_MS")
                    .ok()
                    .and_then(|ms| ms.trim().parse::<u64>().ok())
                    .or(settings.stagger_ms)
                    .map_or(defaults.stagger, Duration::from_millis),
                cache_ttl: defaults.cache_ttl,
            },
            stagnation_thresholds(&settings.stagnation),
        ),
        Err(error) => {
            warnings.push(format!("{error}: the default context settings apply"));
            (defaults, StagnationThresholds::default())
        }
    }
}

/// Jev as the classifier of the Router's signals, when `TYPESAFE_API_KEY` names it.
fn tmrw_jev(
    vars: &std::collections::HashMap<String, String>,
) -> Option<Arc<dyn tmrw_core::RouterSignals>> {
    let jev = crate::jev::Jev::shared(vars)?;
    Some(Arc::new(router_signals::JevSignals::new(jev)))
}

/// `router.mode`: what the Router does with its decisions, shadow unless `tmrw.jsonc` says.
fn router_mode(
    cwd: &std::path::Path,
    user_dir: Option<&std::path::Path>,
    warnings: &mut Vec<String>,
) -> tmrw_core::RouterMode {
    let Some(user_dir) = user_dir else {
        return tmrw_core::RouterMode::default();
    };
    let config = tmrw_config::Config::load(cwd, user_dir);
    match config.router_mode() {
        Ok(mode) => mode.and_then(|mode| mode.parse().ok()).unwrap_or_default(),
        Err(error) => {
            warnings.push(format!("{error}: the Router stays in shadow"));
            tmrw_core::RouterMode::default()
        }
    }
}

/// `progress.interval`: how often autonomous work pushes its state, every 30 minutes unless
/// `tmrw.jsonc` says.
fn progress_interval(
    cwd: &std::path::Path,
    user_dir: Option<&std::path::Path>,
    warnings: &mut Vec<String>,
) -> std::time::Duration {
    let Some(user_dir) = user_dir else {
        return tmrw_core::PROGRESS_INTERVAL;
    };
    match tmrw_config::Config::load(cwd, user_dir).progress_interval() {
        Ok(minutes) => minutes.map_or(tmrw_core::PROGRESS_INTERVAL, |minutes| {
            std::time::Duration::from_secs(minutes * 60)
        }),
        Err(error) => {
            warnings.push(format!("{error}: the state is pushed every 30 minutes"));
            tmrw_core::PROGRESS_INTERVAL
        }
    }
}

/// The thresholds of stagnation `context.stagnation` sets, the defaults where it says nothing.
fn stagnation_thresholds(settings: &tmrw_config::StagnationSettings) -> StagnationThresholds {
    let defaults = StagnationThresholds::default();
    let count = |value: Option<u64>, default: u32| {
        value.map_or(default, |value| u32::try_from(value).unwrap_or(u32::MAX))
    };
    StagnationThresholds {
        repeats: count(settings.repeats, defaults.repeats),
        idle_steps: count(settings.idle_steps, defaults.idle_steps),
    }
}

pub(crate) fn is_uuid(value: &str) -> bool {
    value.len() == 36
        && value.char_indices().all(|(at, ch)| match at {
            8 | 13 | 18 | 23 => ch == '-',
            _ => ch.is_ascii_hexdigit(),
        })
}

/// A random version 4 UUID, for session ids and the `uuid` of each output line.
pub(crate) fn uuid() -> String {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("the system provides randomness");
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = bytes.map(|byte| format!("{byte:02x}")).concat();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

/// What follows the instruction files of the context message as the session runs.
struct Followed {
    nested: Nested,
    changes: Changes,
}

/// Whether a variable holds a true value, as Claude Code reads its switches.
pub(crate) fn truthy(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// Whether `disableBundledSkills` of a settings file of the project `root` or of the user's
/// `config_dir` turns the bundled skills off.
fn bundled_disabled(root: &Path, config_dir: Option<&Path>) -> bool {
    let Some(config_dir) = config_dir else {
        return false;
    };
    tmrw_policy::SettingsFiles::read(root, config_dir)
        .files()
        .iter()
        .filter_map(|file| serde_json::from_str::<serde_json::Value>(file.json()).ok())
        .any(|settings| {
            settings.get("disableBundledSkills") == Some(&serde_json::Value::Bool(true))
        })
}

/// The `skillOverrides` of the settings of the project `root` and of the user's `config_dir`,
/// the most specific file first.
fn skill_overrides(
    root: &Path,
    config_dir: Option<&Path>,
    layers: &tmrw_policy::SettingLayers,
) -> tmrw_tools::SkillOverrides {
    let Some(config_dir) = config_dir else {
        return tmrw_tools::SkillOverrides::default();
    };
    let found = layers.apply(tmrw_policy::SettingsFiles::read(root, config_dir));
    let settings = found
        .files()
        .iter()
        .rev()
        .filter_map(|file| serde_json::from_str::<serde_json::Value>(file.json()).ok())
        .collect::<Vec<_>>();
    tmrw_tools::SkillOverrides::from_settings(
        settings
            .iter()
            .filter_map(|settings| settings.get("skillOverrides")),
    )
}

/// `skillListingMaxDescChars` and `skillListingBudgetFraction` of the settings, the most specific
/// file first; the budget counts on a window of 200 000 tokens.
fn listing_limits(
    root: &Path,
    config_dir: Option<&Path>,
    layers: &tmrw_policy::SettingLayers,
) -> tmrw_tools::ListingLimits {
    let Some(config_dir) = config_dir else {
        return tmrw_tools::ListingLimits::default();
    };
    let found = layers.apply(tmrw_policy::SettingsFiles::read(root, config_dir));
    let settings = found
        .files()
        .iter()
        .rev()
        .filter_map(|file| serde_json::from_str::<serde_json::Value>(file.json()).ok())
        .collect::<Vec<_>>();
    let first = |key: &str| settings.iter().find_map(|settings| settings.get(key));
    tmrw_tools::ListingLimits::new(
        first("skillListingMaxDescChars")
            .and_then(serde_json::Value::as_u64)
            .map(|n| n as usize),
        first("skillListingBudgetFraction").and_then(serde_json::Value::as_f64),
        200_000,
    )
}

/// Links the session to the ticket `--ticket` names, in the backlog of the project, and reads the
/// budget the ticket sets (`budget:<usd>` label) with what its earlier sessions cost. A ticket
/// that is not a reference, or a project without a backlog, links nothing.
fn link_ticket(env: &Env, session_id: &str, ticket: &str) -> Option<tmrw_core::TicketBudget> {
    let reference = tmrw_work::TicketRef::parse(ticket.trim())?;
    let backlog = crate::daemon::backlog_of(&env.cwd)?;
    let journal = tmrw_store::Journal::open(&env.journal).ok()?;
    let source = tmrw_work::TicketSource::id(&backlog).to_owned();
    let budget = journal
        .ticket_budget_usd(&source, reference.as_str())
        .ok()
        .flatten()
        .map(|limit| {
            let earlier = journal
                .ticket_sessions(&source, reference.as_str(), 500)
                .unwrap_or_default();
            let spent = journal
                .sessions_cost(&earlier)
                .map_or(0, |cost| cost.cost_micro_usd);
            tmrw_core::TicketBudget::new(
                reference.to_string(),
                env.cwd.display().to_string(),
                limit,
                spent as f64 / 1e6,
            )
        });
    let _ = journal.record_session_work(&tmrw_store::SessionWork {
        session_id: session_id.to_owned(),
        source: Some(source),
        reference: Some(reference.to_string()),
        objective: None,
    });
    budget
}

/// The read-only folders of the other tools, below every folder of tmrw's and Claude Code's:
/// `$CODEX_HOME` (else `~/.codex`) and opencode's `$XDG_CONFIG_HOME/opencode` (else `~/.config/opencode`).
fn foreign_dirs(vars: &HashMap<String, String>, home: Option<&Path>) -> Vec<PathBuf> {
    let set = |name: &str| {
        vars.get(name)
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from)
    };
    let codex = set("CODEX_HOME").or_else(|| home.map(|home| home.join(".codex")));
    let opencode = set("XDG_CONFIG_HOME")
        .or_else(|| home.map(|home| home.join(".config")))
        .map(|dir| dir.join("opencode"));
    codex.into_iter().chain(opencode).collect()
}

/// The `executors` of the settings: those of the user's directory, overridden by the project's.
fn user_dir_for_executors(
    cwd: &Path,
    tmrw_dir: Option<&Path>,
) -> serde_json::Map<String, serde_json::Value> {
    tmrw_dir
        .and_then(|dir| tmrw_config::Config::load(cwd, dir).executors().ok())
        .unwrap_or_default()
}

/// Why the auto mode has no classifier, from the user's `tmrw.jsonc` in `tmrw_dir`.
pub(crate) fn auto_classifier_unavailable(
    tmrw_dir: &std::path::Path,
) -> Option<tmrw_core::AutoUnavailable> {
    gray_zone::GrayZone::unavailable_in(tmrw_dir)
}
