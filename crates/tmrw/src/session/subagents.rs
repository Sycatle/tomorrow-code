//! The tools of a headless session and what its subagents need from the host: their journal and
//! the same guarded tools as the main conversation, so that the parent's permissions apply to
//! every call a subagent makes.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};

use futures::future::BoxFuture;
use serde_json::json;
use tmrw_context::{AgentMemory, EditFormat, Environment, ToolSet};
use tmrw_core::{
    Child, ContextPolicy, Inherited, Journal, SubagentHost, Subagents, ToolFactory,
    ToolOutputBudget,
};
use tmrw_mcp::{Manager, Settings, Status, WaitForMcpServers};
use tmrw_provider::{Effort, Provider, ToolSpecs};
use tmrw_tools::{
    Advisor, AgentDef, ApplyPatch, AskUserQuestion, Background, Bash, CALLER, Checkpointed,
    Checkpoints, CronCreate, CronDelete, CronList, DeferredTools, Edit, ExtensionRoots, FileState,
    Forker, Glob, Grep, Injector, Isolation, KeptWorktree, ListAgents, Lsp, LspDiagnostics,
    LspShown, Monitor, NotebookEdit, Preloaded, Read, Repl, ReplTools, ReportFindings,
    RequestUserInput, SendMessage, Shells, Skill, Skills, SubagentRun, SubagentRunner, Task,
    TaskBoards, TaskCreate, TaskGet, TaskList, TaskStop, TaskUpdate, TodoList, TodoWrite, Tool,
    ToolRegistry, WebFetch, WebSearch, agents_of_json, load_agents,
};

use tmrw_schedule::Schedule;

use super::agent_worktree::AgentWorktrees;
use super::hooks::{ScopedSkill, TaskEvents, TeammateIdle, ToolHooks};
use super::main_agent::MainAgent;
use super::permissions::{Guard, Guarded};
use super::selection::ToolSelection;
use super::services::Services;
use super::switcher::{Active, ActiveModel, Framing, Opening};
use crate::cli::PermissionMode;

/// The model calls of the subagent of an `agent` hook.
const HOOK_AGENT_TURNS: u32 = 50;

/// What the session runs on: the provider, and the model with the profile of its family that
/// shapes the tools it is given. The model is the one in use: `/model` changes it, and the
/// sessions opened after it get the tools of the new one.
pub struct Target {
    pub provider: Arc<dyn Provider>,
    pub active: ActiveModel,
    /// What `--effort` asked for; subagents without it use the default of their family.
    pub effort: Option<Effort>,
    /// The model and effort of the subagents that name none (`CLAUDE_CODE_SUBAGENT_*`).
    pub defaults: SubagentDefaults,
    /// The system prompt of the main conversation, which subagents share in the cache.
    pub framing: Arc<Framing>,
    /// The project context (`CLAUDE.md`) that subagents open with, as the main conversation does.
    pub context: Option<String>,
    /// The environment block of the main conversation, which subagents open with too: read once.
    pub environment: Environment,
    /// Takes out, for the main conversation and the subagents, the tools the model is not shown.
    pub selection: ToolSelection,
    /// The agent of `--agent`: the main conversation keeps only its tools.
    pub main_agent: Option<MainAgent>,
    /// `--max-turns`: the model calls of the main conversation, and of each subagent.
    pub max_turns: Option<u32>,
    /// The model of the `advisor` tool, offered where the provider runs it.
    pub advisor: Option<String>,
    /// `router.mode`: subagents are routed when it is `on`.
    pub router: tmrw_core::RouterMode,
    /// What judges the `agent` hooks: it runs them as subagents of the session.
    pub judge: Arc<super::judge::HookJudge>,
    /// The tool the main conversation gives its answer through (`--json-schema`); subagents
    /// answer in text.
    pub output: Option<Arc<dyn Tool>>,
    /// Tools this client does not offer, which a call names as disabled rather than unknown
    /// (`claude -p` has no plan tools), in the main conversation and the subagents alike.
    pub disabled: Vec<&'static str>,
    /// The task list the model keeps: Claude Code's `TaskCreate` tools, or `TodoWrite` when
    /// `CLAUDE_CODE_ENABLE_TASKS` turns them off.
    pub tasks: TaskTools,
    /// The boards of the task tools, one per conversation, which a resumed session refills.
    pub boards: TaskBoards,
    /// What shows each teammate as it joins (a tmux pane in `--teammate-mode tmux`).
    pub teammates: Option<Arc<dyn tmrw_tools::TeammateWatcher>>,
    /// The scheduled prompts of the session, which `CronCreate` and its siblings act on.
    pub schedule: Schedule,
    /// The session's `Glob`: the subagents' globs share the folders it keeps.
    pub glob: Glob,
    /// The user's configuration folder, where an agent of `memory: user` keeps its memory.
    pub config_dir: Option<PathBuf>,
    /// `LSP` over the language servers of the plugins; `None` when they declare none.
    pub lsp: Option<Lsp>,
    /// Code Mode: the main conversation's one tool is `REPL`, whose scripts call the others.
    pub code_mode: bool,
    /// Routes `PushNotification`, and `SendUserFile` when `remote` says a device is paired.
    pub notifier: Option<(Arc<dyn tmrw_tools::Notifier>, bool)>,
    /// `Artifact`, over the shelf of the journal and the directory its files are read from.
    pub artifacts: Option<(Arc<dyn tmrw_tools::ArtifactShelf>, PathBuf)>,
    /// The one service that makes the worktrees of the session and of its subagents.
    pub worktrees: tmrw_worktree::Worktrees,
}

/// What Claude Code's variables give the subagents whose call and definition name no model or
/// effort: `CLAUDE_CODE_SUBAGENT_MODEL` and `CLAUDE_CODE_SUBAGENT_EFFORT`, where `inherit` (and
/// `default` for the model) leaves them to the session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SubagentDefaults {
    model: Option<String>,
    effort: Option<Effort>,
}

impl SubagentDefaults {
    pub fn from_vars(vars: &HashMap<String, String>) -> Self {
        let set = |key: &str| {
            vars.get(key)
                .map(|value| value.trim().to_ascii_lowercase())
                .filter(|value| !matches!(value.as_str(), "" | "inherit" | "default"))
        };
        Self {
            model: set("CLAUDE_CODE_SUBAGENT_MODEL")
                .and_then(|_| Some(vars.get("CLAUDE_CODE_SUBAGENT_MODEL")?.trim().to_owned())),
            effort: set("CLAUDE_CODE_SUBAGENT_EFFORT").and_then(|effort| effort.parse().ok()),
        }
    }
}

/// The skills, commands and agents of the session: those of its extension roots, read once.
#[derive(Debug, Default)]
pub struct Extensions {
    pub skills: Skills,
    pub agents: Vec<AgentDef>,
}

impl Extensions {
    pub fn load(roots: &ExtensionRoots) -> Self {
        Self {
            skills: Skills::load(roots),
            agents: load_agents(roots),
        }
    }

    /// Adds the agents of `--agents`, which take the place of any of the same name, as in Claude
    /// Code: the inline JSON, or with `-p` a file that holds it. Returns what could not be read.
    pub fn add_cli_agents(&mut self, value: &str, cwd: &Path, print: bool) -> Vec<String> {
        let value = value.trim();
        let text = match print && !value.starts_with('{') {
            true => match std::fs::read_to_string(cwd.join(value)) {
                Ok(text) => text,
                Err(err) => return vec![format!("Error reading --agents file {value}: {err}")],
            },
            false => value.to_owned(),
        };
        let (agents, errors) = agents_of_json(&text);
        for agent in agents {
            match self
                .agents
                .iter_mut()
                .find(|known| known.name == agent.name)
            {
                Some(known) => *known = agent,
                None => self.agents.push(agent),
            }
        }
        errors
    }

    /// Takes out of the frontmatter hooks of the skills and agents whose file lies under `cwd`
    /// those `sift` takes (it says whether it took any): a cloned repository brings them, so they
    /// wait for the folder's trust, as the project's settings do. Returns the files it took some
    /// from, for the warning.
    pub fn hold_back_project_hooks(
        &mut self,
        cwd: &Path,
        sift: &dyn Fn(&mut serde_json::Value) -> bool,
    ) -> Vec<PathBuf> {
        let mut held = self.skills.hold_back_hooks(cwd, sift);
        for agent in &mut self.agents {
            let Some(file) = agent.file.clone().filter(|file| file.starts_with(cwd)) else {
                continue;
            };
            let Some(hooks) = agent.hooks.as_mut() else {
                continue;
            };
            if sift(hooks) {
                if hooks.as_object().is_none_or(serde_json::Map::is_empty) {
                    agent.hooks = None;
                }
                held.push(file);
            }
        }
        held
    }
}

/// Which tools hold the session's task list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskTools {
    /// `TaskCreate`, `TaskGet`, `TaskList` and `TaskUpdate`, deferred behind `ToolSearch` as
    /// Claude Code 2.1.330 sends them.
    Board,
    /// `TodoWrite`, which rewrites the whole list at each call.
    TodoWrite,
    /// None: `claude -p` 2.1.332 offers no task tool, and names a call to one as disabled.
    Off,
}

impl TaskTools {
    /// Claude Code's default: the board, but none in `-p` (`headless`) unless
    /// `CLAUDE_CODE_ENABLE_TASKS` is true; `TodoWrite` when it is false.
    pub fn from_vars(vars: &std::collections::HashMap<String, String>, headless: bool) -> Self {
        match vars
            .get("CLAUDE_CODE_ENABLE_TASKS")
            .map(|value| value.trim().to_ascii_lowercase())
            .as_deref()
        {
            Some("0" | "false" | "no" | "off") => Self::TodoWrite,
            Some("1" | "true" | "yes" | "on") => Self::Board,
            _ if headless => Self::Off,
            _ => Self::Board,
        }
    }
}

/// What the session keeps of its work: the journal that records its messages, and the snapshots
/// of the files that its tools change.
pub struct Recording {
    pub journal: Option<Arc<dyn Journal>>,
    /// What the subagents are shown of their tool results before the journal keeps the rest.
    pub tool_output: ToolOutputBudget,
    /// When the subagents rewrite their own context; they never wait for a person.
    pub context: ContextPolicy,
    pub checkpoints: Option<Arc<Checkpoints>>,
}

/// The tools of the sessions, and what runs the skills of `context: fork` the person types.
pub struct SessionTools {
    pub factory: ToolFactory,
    /// Weak: the factory keeps it as long as the sessions live.
    pub forker: Weak<dyn Forker>,
}

/// The tools of the main conversation (a small local model gets only the core ones), `Task` then `ToolSearch` last, and the deferred `mcp` tools
/// after them. Subagents get the same tools, in the same order, from [`Host::tools`], so that one
/// with all of them reads the parent's cached prefix; the `mcp` tools they inherit are deferred too,
/// and read from the same set as the main conversation: one that joins it later is theirs too.
/// `extensions` holds the skills and agents. The commands that Bash starts in the background
/// run in the `services`' shells. The tools that change files take the session's snapshot before
/// their first call of a turn, the subagents' too: they work within the turn of their parent.
pub fn registry(
    cwd: &Path,
    extensions: Extensions,
    recording: Recording,
    target: Target,
    guard: &Guard,
    bash: Bash,
    services: &Services,
) -> SessionTools {
    let background = services.background();
    let shells = services.shells();
    let skill_shell: Arc<dyn Injector> = Arc::new(
        super::shell::SkillShell::new(bash.clone(), guard.permissions().clone())
            .with_hooks(guard.hooks().clone(), cwd.to_path_buf()),
    );
    let host = Arc::new(Host {
        cwd: cwd.to_path_buf(),
        provider: target.provider,
        active: target.active,
        effort: target.effort,
        defaults: target.defaults,
        framing: Some(target.framing),
        context: target.context,
        environment: target.environment,
        advisor: target.advisor,
        guard: guard.clone(),
        bash: match background.allows_background() {
            true => bash.with_shells(shells.clone()),
            false => bash,
        },
        shells: shells.clone(),
        background: background.clone(),
        skills: extensions.skills,
        skill_shell,
        forker: Arc::default(),
        deferred: services.deferred(),
        waiting: services.waiting(),
        checkpoints: recording.checkpoints,
        selection: target.selection,
        disabled: target.disabled,
        tasks: target.tasks,
        boards: target.boards.clone(),
        schedule: target.schedule,
        glob: target.glob,
        config_dir: target.config_dir,
        servers: AgentServers::default(),
        worktrees: AgentWorktrees::new(target.worktrees),
        lsp: target.lsp.as_ref().map(Lsp::diagnostics),
    });
    // Deferred as in Claude Code: a monitor runs its script as Bash runs a command, in the same
    // sandbox and shells, and changes files as Bash may.
    services.deferred().add([Arc::new(
        host.changing(Monitor::new(host.bash.clone(), shells.clone())),
    ) as Arc<dyn Tool>]);
    // Deferred as in Claude Code: a code review reports its findings to the host through it.
    services
        .deferred()
        .add([Arc::new(Guarded::new(ReportFindings::new(), guard)) as Arc<dyn Tool>]);
    if let Some((notifier, remote)) = target.notifier {
        let mut tools: Vec<Arc<dyn Tool>> = vec![Arc::new(Guarded::new(
            tmrw_tools::PushNotification::new(notifier.clone()),
            guard,
        ))];
        if remote {
            tools.push(Arc::new(Guarded::new(
                tmrw_tools::SendUserFile::new(notifier),
                guard,
            )));
        }
        services.deferred().add(tools);
    }
    if let Some((shelf, cwd)) = target.artifacts {
        services.deferred().add([Arc::new(Guarded::new(
            tmrw_tools::Artifact::new(shelf, cwd),
            guard,
        )) as Arc<dyn Tool>]);
    }
    // Deferred too, and offered only when a plugin declares a language server, as in Claude
    // Code; the main conversation and the subagents share the servers.
    if let Some(lsp) = target.lsp {
        services
            .deferred()
            .add([Arc::new(Guarded::new(lsp, guard)) as Arc<dyn Tool>]);
    }
    // The subagents of `agent` hooks fire no hook themselves: one could start another without
    // end. They get the permissions, and no `Task`.
    // Nor do they read the project's instructions, and 50 calls bound each, as in Claude Code.
    let quiet = Arc::new(Host {
        guard: Guard::new(guard.permissions(), ToolHooks::default()),
        defaults: SubagentDefaults::default(),
        context: None,
        framing: None,
        ..(*host).clone()
    });
    target.judge.install(Subagents::new(
        quiet,
        background.clone(),
        recording.journal.clone(),
        recording.tool_output.clone(),
        recording.context.clone(),
        Inherited {
            allowed_tools: None,
            max_turns: Some(HOOK_AGENT_TURNS),
            hooks: tmrw_hooks::Hooks::default(),
            skill_turns: None,
            router: tmrw_core::RouterMode::Off,
            reminders: None,
        },
    ));
    if target.tasks == TaskTools::Board {
        // Deferred, after the cache breakpoint, as in Claude Code; the tools find the board of
        // each call's conversation, so the main conversation and the subagents share them.
        let boards = target.boards;
        let (mut create, mut update) = (
            TaskCreate::new(boards.clone()),
            TaskUpdate::new(boards.clone()),
        );
        if let Some(gate) = TaskEvents::creation(guard.hooks()) {
            create = create.gated(gate);
        }
        if let Some(gate) = TaskEvents::completion(guard.hooks()) {
            update = update.gated(gate);
        }
        services.deferred().add([
            Arc::new(Guarded::new(create, guard)) as Arc<dyn Tool>,
            Arc::new(Guarded::new(TaskGet::new(boards.clone()), guard)),
            Arc::new(Guarded::new(TaskList::new(boards), guard)),
            Arc::new(Guarded::new(update, guard)),
        ]);
    }
    let runner = Subagents::new(
        host.clone(),
        background.clone(),
        recording.journal,
        recording.tool_output,
        recording.context,
        Inherited {
            allowed_tools: None,
            max_turns: target.max_turns,
            hooks: guard.hooks().clone(),
            skill_turns: Some(guard.permissions().skill_turns()),
            router: target.router,
            reminders: {
                let permissions = guard.permissions().clone();
                Some(Arc::new(move || {
                    Some(Box::new(super::planning::SubagentPlanReminders::new(
                        permissions.clone(),
                    )) as _)
                }))
            },
        },
    );
    let agents = extensions.agents;
    // The `context: fork` skills run their agent as a call of `Task` would, without its hooks.
    let forker: Arc<dyn Forker> = Arc::new(Task::new(
        background.clone(),
        runner.clone(),
        agents.clone(),
    ));
    let weak_forker = Arc::downgrade(&forker);
    let _ = host.forker.set(weak_forker.clone());
    let teams = tmrw_tools::Teams::open().map(Arc::new);
    services.deferred().add([Arc::new(Guarded::new(
        tmrw_tools::Workflow::new(background.clone(), runner.clone(), agents.clone()),
        guard,
    )) as Arc<dyn Tool>]);
    let mut task_tool = Task::new(background.clone(), runner.clone(), agents);
    if let Some(teams) = &teams {
        task_tool = task_tool.with_teams(teams.clone());
        if let Some(watcher) = target.teammates.clone() {
            task_tool = task_tool.with_watcher(watcher);
        }
    }
    let task: Arc<dyn Tool> = Arc::new(Guarded::new(task_tool, guard));
    runner.install(&task);
    if let Some(gate) = TeammateIdle::listening(guard.hooks()) {
        background.on_idle(gate);
    }
    if let Some(teams) = teams {
        services.deferred().add([
            Arc::new(Guarded::new(
                tmrw_tools::TeamCreate::new(teams.clone()),
                guard,
            )) as Arc<dyn Tool>,
            Arc::new(Guarded::new(tmrw_tools::TeamDelete::new(teams), guard)),
        ]);
    }
    let resumer: Arc<dyn SubagentRunner> = runner.clone();
    background.serve(&resumer);
    // The sessions of this factory on one model get the same tools: the specs are built for the
    // first one. The model is the key, as what it can do changes the specs (the text of
    // `ToolSearch`), not only their names, which are all `adopt_specs` checks.
    let specs: Mutex<HashMap<String, ToolSpecs>> = Mutex::default();
    let output = target.output;
    let main_agent = target.main_agent;
    let code_mode = target.code_mode;
    let factory: ToolFactory = Arc::new(move || {
        // The factory lives as long as the session: it keeps the forker its skills reach.
        let _ = &forker;
        let active = host.active.current();
        let mut tools = host.registry(&active);
        if let Some(output) = &output {
            tools.register_shared(output.clone());
        }
        if active.profile.tools() == ToolSet::Full {
            tools.register_shared(task.clone());
        }
        if let Some(agent) = &main_agent {
            agent.restrict(&mut tools);
        }
        let capabilities = host.provider.capabilities(&active.model);
        tools.enable_tool_search(capabilities.deferred_tools);
        host.selection.apply(&mut tools);
        tools.set_background(background.clone());
        if code_mode {
            return host.code_mode(tools, background.clone());
        }
        let shared = specs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(active.model.clone())
            .or_insert_with(|| tools.shared_specs())
            .clone();
        tools.adopt_specs(shared);
        tools
    });
    SessionTools {
        factory,
        forker: weak_forker,
    }
}

#[derive(Clone)]
struct Host {
    cwd: PathBuf,
    provider: Arc<dyn Provider>,
    /// The model of the session on the screen, read each time the tools are built.
    active: ActiveModel,
    effort: Option<Effort>,
    defaults: SubagentDefaults,
    /// The system prompt of the main conversation, `None` for the judges of `agent` hooks: their
    /// instructions stay their system prompt, and their three tools share no prefix anyway.
    framing: Option<Arc<Framing>>,
    context: Option<String>,
    environment: Environment,
    advisor: Option<String>,
    /// The permissions and the hooks every call goes through.
    guard: Guard,
    /// Built once from the permissions, so that subagents run in the parent's sandbox.
    bash: Bash,
    shells: Arc<Shells>,
    /// Where the background subagents run, which `TaskStop` stops too.
    background: Arc<Background>,
    skills: Skills,
    /// Runs the `!` commands of the skills' bodies.
    skill_shell: Arc<dyn Injector>,
    deferred: DeferredTools,
    /// Offered to the registries built while a server is connecting.
    waiting: WaitForMcpServers,
    checkpoints: Option<Arc<Checkpoints>>,
    selection: ToolSelection,
    disabled: Vec<&'static str>,
    tasks: TaskTools,
    /// A subagent is put on the board of the conversation that launches it.
    boards: TaskBoards,
    schedule: Schedule,
    glob: Glob,
    /// What runs the `context: fork` skills, once `Task` is built; weak, as `Task` holds the host.
    forker: Arc<OnceLock<Weak<dyn Forker>>>,
    /// Where an agent of `memory: user` keeps its memory.
    config_dir: Option<PathBuf>,
    /// The servers of their own that the running subagents brought.
    servers: AgentServers,
    /// The worktrees of the running subagents that work in one.
    worktrees: AgentWorktrees,
    /// The language servers the edits are shown to.
    lsp: Option<LspDiagnostics>,
}

impl Host {
    /// `tool` changes files: it is guarded by the permissions and, when the session keeps
    /// snapshots, takes one before its first call of a turn. The permissions come first, so that
    /// a refused call takes none.
    fn changing(&self, tool: impl Tool + 'static) -> Guarded {
        match &self.checkpoints {
            Some(checkpoints) => {
                Guarded::new(Checkpointed::new(tool, checkpoints.clone()), &self.guard)
            }
            None => Guarded::new(tool, &self.guard),
        }
    }

    /// `tool` edits files: a [`Self::changing`] tool whose edits are shown to the language
    /// servers.
    fn editing(&self, tool: impl Tool + 'static) -> Guarded {
        self.changing(LspShown::new(tool, self.lsp.clone()))
    }

    /// The registry of Code Mode: `REPL` alone, whose scripts call the tools of `tools`.
    fn code_mode(&self, tools: ToolRegistry, background: Arc<Background>) -> ToolRegistry {
        let callable = ReplTools::default();
        callable.serve(tools);
        // The async lane is open in the modes that do not ask, as in Claude Code.
        let permissions = self.guard.permissions().clone();
        let repl = Repl::new(callable)
            .with_async_lane(
                self.shells.clone(),
                Arc::new(move || {
                    matches!(
                        permissions.mode(),
                        PermissionMode::Auto | PermissionMode::BypassPermissions
                    )
                }),
            )
            .with_late_output(Arc::new(self.guard.clone()));
        let mut only = ToolRegistry::new();
        only.register(repl.poll());
        only.register(Guarded::new(repl, &self.guard));
        only.set_background(background);
        only
    }

    /// The tools of the model `active` names: the edit format and the tool set of its profile.
    fn registry(&self, active: &Active) -> ToolRegistry {
        let profile = &active.profile;
        let capabilities = self.provider.capabilities(&active.model);
        let mut tools = ToolRegistry::new();
        for name in &self.disabled {
            tools.disable(name);
        }
        let files = FileState::default();
        tools.track_files(files.clone());
        let mut read = Read::new(files.clone());
        if !(capabilities.images && capabilities.tool_result_media) {
            read = read.without_media();
        }
        if self.guard.permissions().sandboxed() {
            read = read.confining_pdf_tools();
        }
        tools.register(Guarded::new(read, &self.guard));
        let dirs = self.guard.permissions().working_dirs();
        let grep = Grep::new(self.cwd.clone()).with_dirs(dirs.clone());
        tools.register(Guarded::new(grep, &self.guard));
        tools.register(Guarded::new(self.glob.clone(), &self.guard));
        tools.register(self.changing(self.bash.clone()));
        match profile.edit_format() {
            EditFormat::EditWrite => {
                tools.register(self.editing(Edit::new(files.clone())));
                tools.register(self.editing(tmrw_tools::Write::new(files.clone())));
            }
            EditFormat::ApplyPatch => {
                let patch = ApplyPatch::new(files.clone(), self.cwd.clone()).with_dirs(dirs);
                tools.register(self.changing(patch));
            }
        }
        // A small model picks the wrong tool among many: it gets these six and nothing else, no
        // subagents and no MCP tools.
        if profile.tools() == ToolSet::Core {
            return tools;
        }
        // The task tools are deferred (see `registry`); `TodoWrite` stays in the core.
        if self.tasks == TaskTools::TodoWrite {
            tools.register(Guarded::new(
                TodoWrite::new(TodoList::default()),
                &self.guard,
            ));
        }
        // Like `claude -p`, a session nobody watches does not offer it.
        if self.guard.permissions().offers_questions() {
            let attended = self.guard.permissions().can_ask();
            match profile.edit_format() {
                EditFormat::ApplyPatch => {
                    let asking = RequestUserInput::new();
                    let asking = if attended {
                        asking
                    } else {
                        asking.unattended()
                    };
                    tools.register(Guarded::new(asking, &self.guard));
                }
                EditFormat::EditWrite => {
                    let asking = AskUserQuestion::for_model(&active.model);
                    let asking = if attended {
                        asking
                    } else {
                        asking.unattended()
                    };
                    tools.register(Guarded::new(asking, &self.guard));
                }
            }
        }
        // The page reader calls the raw provider: its tokens stay out of the run's turn statistics.
        tools.register(Guarded::new(
            WebFetch::new(
                self.provider.clone(),
                profile.fetch_model().unwrap_or(&active.model),
            ),
            &self.guard,
        ));
        // WebSearch runs on the API side: the policy decides here whether the request carries it,
        // as nobody could answer a prompt later. It sits before `Task` and `ToolSearch`, which
        // carry the cache breakpoint, so that the position of every tool is the same all session.
        if capabilities.server_tools
            && self
                .guard
                .permissions()
                .check("WebSearch", &json!({}))
                .is_ok()
        {
            tools.register(WebSearch::new(
                self.guard.permissions().blocked_search_domains(),
            ));
        }
        if capabilities.advisor
            && let Some(model) = &self.advisor
        {
            tools.register(Advisor::new(model));
        }
        tools.register(self.editing(NotebookEdit::new(files)));
        tools.register(Guarded::new(
            TaskStop::new(self.shells.clone()).with_agents(self.background.clone()),
            &self.guard,
        ));
        tools.register(Guarded::new(
            CronCreate::new(self.schedule.clone()),
            &self.guard,
        ));
        tools.register(Guarded::new(
            CronDelete::new(self.schedule.clone()),
            &self.guard,
        ));
        tools.register(Guarded::new(
            CronList::new(self.schedule.clone()),
            &self.guard,
        ));
        let mut send = SendMessage::new(self.background.clone());
        let roster = crate::peers::PeerRoster::open();
        if let Some(roster) = &roster {
            send = send.with_peers(roster.clone());
        }
        tools.register(Guarded::new(send, &self.guard));
        if let Some(roster) = roster {
            tools.register(Guarded::new(
                ListAgents::new(self.background.clone(), roster),
                &self.guard,
            ));
        }
        if self.skills.offers_tool() && self.guard.permissions().offers("Skill") {
            let mut skill = Skill::new(
                self.skills.clone(),
                self.skill_shell.clone(),
                self.guard.permissions().skill_turns(),
            );
            if let Some(forker) = self.forker.get() {
                skill = skill.with_forker(forker.clone());
            }
            let skill = ScopedSkill::new(skill, &self.skills, self.guard.hooks());
            tools.register(Guarded::new(skill, &self.guard));
        }
        // Not deferred, as in Claude Code, which offers it while a server is connecting; a
        // conversation keeps it once its tools are built, so that its cached prefix holds.
        if self.waiting.is_needed() {
            tools.register(Guarded::new(self.waiting.clone(), &self.guard));
        }
        tools.share_deferred(&self.deferred);
        tools
    }
}

impl SubagentHost for Host {
    fn tools(&self) -> ToolRegistry {
        let mut tools = self.registry(&self.active.current());
        self.selection.apply(&mut tools);
        tools
    }

    fn effort(&self) -> Option<Effort> {
        self.defaults.effort.or(self.effort)
    }

    fn model(&self) -> Option<String> {
        self.defaults.model.clone()
    }

    fn provider(&self) -> Arc<dyn Provider> {
        self.provider.clone()
    }

    fn context(&self) -> Option<String> {
        self.context.clone()
    }

    fn environment(&self, child: &str) -> Option<String> {
        Some(match self.worktrees.path_of(child) {
            Some(path) => self.environment.in_worktree(&path).render().to_owned(),
            None => self.environment.render().to_owned(),
        })
    }

    fn system(&self, model: &str) -> Option<String> {
        // The working directory is in the environment block the child opens with.
        let framing = self.framing.as_ref()?;
        Some(framing.subagent_system(model, Opening::Environment))
    }

    fn memory(&self, agent: &AgentDef) -> Option<String> {
        let scope = agent.memory?;
        let dir = scope.dir(&agent.name, self.config_dir.as_deref(), &self.cwd)?;
        Some(AgentMemory::new(dir, scope.guideline()).prompt())
    }

    fn open<'a>(&'a self, run: &'a SubagentRun) -> BoxFuture<'a, Result<Child, String>> {
        Box::pin(async move {
            let id = super::uuid();
            let permissions = self.guard.permissions();
            // Before anything else: a worktree that cannot be made fails the call.
            if run.agent.isolation == Some(Isolation::Worktree) {
                self.worktrees
                    .open(&id, &run.parent.session, permissions)
                    .await?;
            }
            // Opened within the call of its parent: it shares the parent's task board.
            if let Ok(parent) = CALLER.try_with(|caller| caller.session.clone()) {
                self.boards.adopt(&id, &parent);
            }
            let declared = run.agent.permission_mode.as_deref();
            permissions.spawn(&id, &run.parent.session, declared);
            Ok(Child { id })
        })
    }

    fn reopen<'a>(
        &'a self,
        run: &'a SubagentRun,
        child: &'a str,
    ) -> BoxFuture<'a, Result<Child, String>> {
        Box::pin(async move {
            if let Ok(parent) = CALLER.try_with(|caller| caller.session.clone()) {
                self.boards.adopt(child, &parent);
            }
            let declared = run.agent.permission_mode.as_deref();
            self.guard
                .permissions()
                .spawn(child, &run.parent.session, declared);
            Ok(Child {
                id: child.to_owned(),
            })
        })
    }

    fn finish<'a>(&'a self, child: &'a str) -> BoxFuture<'a, Option<KeptWorktree>> {
        Box::pin(async move {
            // The turn of a subagent ends with its task: files that another agent of the
            // repository changed too are told, once per file and per pair, to both.
            let hooks = self.guard.hooks();
            for overlap in self.worktrees.overlaps(child).await {
                let told = format!(
                    "Both this agent and another changed {} in separate worktrees of the same \
                     repository: expect a merge conflict, and coordinate the change.",
                    overlap.file
                );
                hooks.hold(&overlap.first, told.clone());
                hooks.hold(&overlap.second, told);
                tmrw_core::report_worktree_conflict(&overlap.file, &overlap.first, &overlap.second)
                    .await;
            }
            self.worktrees.finish(child).await
        })
    }

    fn preload<'a>(&'a self, agent: &'a AgentDef, child: &'a str) -> BoxFuture<'a, Vec<Preloaded>> {
        Box::pin(async move {
            if agent.skills.is_empty() {
                return Vec::new();
            }
            let preloads = self
                .skills
                .preload(&agent.name, &agent.skills, child, self.skill_shell.as_ref())
                .await;
            for warning in &preloads.warnings {
                tracing::warn!("{warning}");
            }
            preloads.loaded
        })
    }

    fn connect<'a>(
        &'a self,
        agent: &'a AgentDef,
        child: &'a str,
    ) -> BoxFuture<'a, Vec<Arc<dyn Tool>>> {
        Box::pin(async move {
            let Some(config) = agent.own_servers() else {
                return Vec::new();
            };
            let mut settings = Settings::new(
                self.cwd.clone(),
                tmrw_config::Env::from_process().into_vars(),
            );
            settings.config = vec![config.to_string()];
            settings.strict = true;
            let manager = match Manager::start(settings).await {
                Ok(manager) => manager,
                Err(error) => {
                    tracing::warn!("[Agent: {}] MCP servers skipped: {error}", agent.name);
                    return Vec::new();
                }
            };
            for server in manager.servers() {
                if let Status::Failed(why) = server.status {
                    tracing::warn!(
                        "[Agent: {}] Failed to connect to MCP server '{}': {why}",
                        agent.name,
                        server.name
                    );
                }
            }
            let tools = manager
                .tools()
                .into_iter()
                .map(|tool| Arc::new(Guarded::new(tool, &self.guard)) as Arc<dyn Tool>)
                .collect();
            self.servers.hold(child, manager);
            tools
        })
    }

    fn close(&self, child: &str) {
        let permissions = self.guard.permissions();
        permissions.forget(child);
        permissions.leave_worktree(child);
        self.servers.stop(child);
        self.worktrees.release(child);
    }
}

/// The MCP servers the subagents brought (`mcpServers` of their definitions), by subagent, until
/// it ends.
#[derive(Clone, Default)]
struct AgentServers(Arc<Mutex<HashMap<String, Manager>>>);

impl AgentServers {
    fn hold(&self, child: &str, manager: Manager) {
        self.lock().insert(child.to_owned(), manager);
    }

    /// Stops the servers of `child`, in the background: its run is over.
    fn stop(&self, child: &str) {
        let Some(manager) = self.lock().remove(child) else {
            return;
        };
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                runtime.spawn(manager.shutdown());
            }
            Err(_) => drop(manager),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Manager>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_variables_of_claude_code_name_the_default_model_and_effort_of_subagents() {
        let vars = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect::<HashMap<_, _>>()
        };
        let set = SubagentDefaults::from_vars(&vars(&[
            ("CLAUDE_CODE_SUBAGENT_MODEL", " claude-sonnet-5-5 "),
            ("CLAUDE_CODE_SUBAGENT_EFFORT", "LOW"),
        ]));
        assert_eq!(set.model.as_deref(), Some("claude-sonnet-5-5"));
        assert_eq!(set.effort, Some(Effort::Low));
        let inherit = SubagentDefaults::from_vars(&vars(&[
            ("CLAUDE_CODE_SUBAGENT_MODEL", "inherit"),
            ("CLAUDE_CODE_SUBAGENT_EFFORT", "inherit"),
        ]));
        assert_eq!(inherit, SubagentDefaults::default());
        assert_eq!(
            SubagentDefaults::from_vars(&vars(&[("CLAUDE_CODE_SUBAGENT_MODEL", "default")])),
            SubagentDefaults::default()
        );
    }
}
