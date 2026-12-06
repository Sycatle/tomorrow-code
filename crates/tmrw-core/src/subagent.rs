//! Subagent sessions: the child sessions that the `Task` tool launches (ADR 0005, 0008).
//!
//! A subagent is an ordinary session with a history of its own (its prompt and nothing else), run
//! for one turn by the same loop as the main conversation, journaled under the session that
//! launched it.

use std::collections::HashMap;
use std::convert::Infallible;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::Duration;

use futures::future::BoxFuture;
use tmrw_context::{AgentRole, ContextPolicy};
use tmrw_provider::{
    ANTHROPIC, CacheMode, ClaudeModel, ContentBlock, Effort, ErrorKind, Message, Provider, Role,
    Usage, route,
};
use tmrw_tools::{
    AgentDef, Background, DeferredTools, FORK, KeptWorktree, OnBehalfOf, Preloaded, Report,
    SkillTurns, Started, StopCause, StoppedBy, SubagentEnd, SubagentRun, SubagentRunner, Tool,
    ToolRegistry, current_approver,
};
use tokio::sync::mpsc;

use crate::agent::Session;
use crate::allowed::AllowedTools;
use crate::context::ContextBudget;
use crate::cost::CostCounter;
use crate::effort::EffortState;
use crate::fork::ForkBase;
use crate::history::History;
use crate::hooked::{HookAgent, SessionHooks};
use crate::outputs::ToolOutputs;
use crate::queue::PromptQueue;
use crate::relay::Relay;
use crate::route::StepKind;
use crate::router::{Router, RouterMode, Situation};
use crate::stagger::{PrefixKey, Stagger};
use crate::steering::TurnSteering;
use crate::telemetry::CacheLedger;
use crate::{Event, Journal, MAX_TURNS, SessionId, StepEnd, ToolOutputBudget};

tokio::task_local! {
    static SPENDING: Spending;
}

/// The session that counts what the subagents started in its task cost: the main conversation,
/// told through its events, whatever the depth of the subagent.
#[derive(Clone)]
pub(crate) struct Spending {
    session: SessionId,
    events: mpsc::Sender<Event>,
    /// What the tree of that session spent, against its budget.
    cost: CostCounter,
}

impl Spending {
    pub(crate) fn new(session: SessionId, events: mpsc::Sender<Event>, cost: CostCounter) -> Self {
        Self {
            session,
            events,
            cost,
        }
    }

    /// The counter of the tree.
    pub(crate) fn cost(&self) -> &CostCounter {
        &self.cost
    }

    /// Runs `task`, in which the subagents that start report to this session. Not an `async fn`:
    /// that would hold `task` twice, as its argument and inside the scope it awaits, and a
    /// session's task is the size of its whole loop.
    pub(crate) fn around<F: Future>(self, task: F) -> impl Future<Output = F::Output> {
        SPENDING.scope(self, task)
    }

    /// Where the subagents that start now report; `None` outside the task of a session.
    fn current() -> Option<Self> {
        SPENDING.try_with(Clone::clone).ok()
    }

    /// Tells the session that two agents changed `file` in separate worktrees.
    async fn conflict(&self, file: &str, first: &str, second: &str) {
        let event = Event::WorktreeConflict {
            session_id: self.session.clone(),
            file: file.to_owned(),
            first: first.to_owned(),
            second: second.to_owned(),
        };
        let _ = self.events.send(event).await;
    }

    /// Tells the session what its subagent `child` is doing, from an event of its run: the call
    /// it makes, then again when its result comes, so that a quiet agent is told from a busy one.
    async fn follow(&self, child: &str, event: &Event, doing: &mut Option<Activity>) {
        match event {
            Event::ToolCall { name, input, .. } => *doing = Some(Activity::of(name, input)),
            Event::ToolResult { .. } => {}
            _ => return,
        }
        let Some(activity) = doing.clone() else {
            return;
        };
        let event = Event::SubagentActivity {
            session_id: self.session.clone(),
            id: child.to_owned(),
            title: activity.title,
            tool: activity.tool,
        };
        let _ = self.events.send(event).await;
    }

    /// Tells the session that a call of a subagent to `model` cost `usage`, and counts it in
    /// what the tree spent. A session nobody listens to any more has nobody to tell.
    pub(crate) async fn report(&self, model: &str, usage: Usage) {
        let event = Event::SubagentUsage {
            session_id: self.session.clone(),
            model: model.to_owned(),
            usage,
        };
        let _ = self.events.send(event).await;
        if let Some(cost) = self.cost.add(model, usage) {
            let event = Event::Cost {
                session_id: self.session.clone(),
                cost,
            };
            let _ = self.events.send(event).await;
        }
    }
}

/// What a subagent is doing: the call it makes, in human words.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Activity {
    title: String,
    tool: String,
}

impl Activity {
    /// The `description` the model wrote on the call, or a label of the tool.
    fn of(tool: &str, input: &serde_json::Value) -> Self {
        let title = input
            .get("description")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map_or_else(|| Self::label(tool), str::to_owned);
        Self {
            title,
            tool: tool.to_owned(),
        }
    }

    fn label(tool: &str) -> String {
        match tool {
            "Read" | "NotebookRead" => "Reading a file",
            "Write" => "Writing a file",
            "Edit" | "MultiEdit" | "NotebookEdit" => "Editing a file",
            "Bash" | "BashOutput" | "PowerShell" => "Running a command",
            "Grep" | "Glob" | "LS" => "Searching the code",
            "WebFetch" => "Reading a web page",
            "WebSearch" => "Searching the web",
            "Task" | "Agent" => "Starting an agent",
            "TodoWrite" => "Updating the plan",
            "AskUserQuestion" => "Asking you questions",
            "Skill" => "Using a skill",
            _ => return format!("Using {tool}"),
        }
        .to_owned()
    }
}

/// Counts a call the host made for the session outside its loop (a `prompt` hook's model) in
/// what the session spent, as a subagent's call: nothing outside the task of a session.
pub async fn bill_side_call(model: &str, usage: tmrw_provider::Usage) {
    if let Some(spending) = Spending::current() {
        spending.report(model, usage).await;
    }
}

/// Tells the session whose task this is that the agents `first` and `second` both changed `file`
/// in separate worktrees; nothing outside the task of a session.
pub async fn report_worktree_conflict(file: &str, first: &str, second: &str) {
    if let Some(spending) = Spending::current() {
        spending.conflict(file, first, second).await;
    }
}

/// What the core needs from its host to run a subagent.
pub trait SubagentHost: Send + Sync {
    /// A new registry of the tools every session has, without `Task` and `ToolSearch` (the
    /// registry adds them), with the deferred tools of MCP servers. It is built for each
    /// subagent so that its state (todo list, files read) is its own, and it must list the tools
    /// in the same order as the main conversation's.
    fn tools(&self) -> ToolRegistry;

    /// What subagents call.
    fn provider(&self) -> Arc<dyn Provider>;

    /// The effort of the subagents whose call and definition name none: the user's, or the
    /// one set for subagents; without it, the default of their model's family.
    fn effort(&self) -> Option<Effort> {
        None
    }

    /// The model of the subagents whose call and definition name none
    /// (`CLAUDE_CODE_SUBAGENT_MODEL`); `None` inherits the spawner's.
    fn model(&self) -> Option<String> {
        None
    }

    /// The project context every subagent opens with, as the main conversation does
    /// ([`crate::AgentConfig::context`]); none by default.
    fn context(&self) -> Option<String> {
        None
    }

    /// The environment block the subagent `child` opens with after the context
    /// ([`crate::Core::with_environment`]): the session's, or that of the worktree it works in;
    /// none by default.
    fn environment(&self, _child: &str) -> Option<String> {
        None
    }

    /// The system prompt of the main conversation on `model`. A subagent sends it, so that the
    /// prefix the main conversation wrote (tools, system prompt, project context) is read from the
    /// cache by agents of every role, and its agent's prompt opens its conversation after the
    /// environment, as its role (ADR 0015). `None` by default: the agent's prompt is the system
    /// prompt, as in Claude Code.
    fn system(&self, _model: &str) -> Option<String> {
        None
    }

    /// What ends the prompt of `agent`: the memory it keeps from one run to the next
    /// (`memory:` of its definition), read as it starts; none by default.
    fn memory(&self, _agent: &AgentDef) -> Option<String> {
        None
    }

    /// The skills `agent` names (`skills:` of its definition), loaded for its conversation
    /// `child` before its task; none by default.
    fn preload<'a>(
        &'a self,
        _agent: &'a AgentDef,
        _child: &'a str,
    ) -> BoxFuture<'a, Vec<Preloaded>> {
        Box::pin(async { Vec::new() })
    }

    /// The tools of the servers of its own that `agent` names (`mcpServers` of its definition),
    /// started for its conversation `child` until [`Self::close`]; none by default.
    fn connect<'a>(
        &'a self,
        _agent: &'a AgentDef,
        _child: &'a str,
    ) -> BoxFuture<'a, Vec<Arc<dyn Tool>>> {
        Box::pin(async { Vec::new() })
    }

    /// Names the session of a subagent, and makes the worktree it works in when its definition
    /// asks for one (`isolation`). An error is the result of the call that launched it.
    fn open<'a>(&'a self, run: &'a SubagentRun) -> BoxFuture<'a, Result<Child, String>>;

    /// Opens again the session of the subagent `child`, whose run ended, for `run`: a resume
    /// works where its parent does, without a worktree of its own.
    fn reopen<'a>(
        &'a self,
        _run: &'a SubagentRun,
        child: &'a str,
    ) -> BoxFuture<'a, Result<Child, String>> {
        Box::pin(async move {
            Ok(Child {
                id: child.to_owned(),
            })
        })
    }

    /// The subagent `child` finished its task: the worktree it works in, if any, is removed when
    /// it changed nothing, else kept and returned. Nothing by default.
    fn finish<'a>(&'a self, _child: &'a str) -> BoxFuture<'a, Option<KeptWorktree>> {
        Box::pin(async { None })
    }

    /// The run of the subagent `child` that [`Self::open`] named is over, finished or dropped:
    /// what the host keeps for it can go, the worktree [`Self::finish`] did not take among it.
    /// Nothing by default.
    fn close(&self, _child: &str) {}
}

pub struct Child {
    pub id: String,
}

pub struct Subagents {
    host: Arc<dyn SubagentHost>,
    background: Arc<Background>,
    journal: Option<Arc<dyn Journal>>,
    tool_output: Arc<ToolOutputBudget>,
    context: ContextPolicy,
    /// The prefixes the subagents open with: siblings wait for one of them to write it.
    stagger: Arc<Stagger>,
    /// What the registry of every subagent is cut down to, besides its own agent definition.
    allowed: AllowedTools,
    /// Held weakly: the main registry owns `Task`, which owns this runner.
    task: OnceLock<Weak<dyn Tool>>,
    /// The hooks of the settings: `SubagentStart`, `SubagentStop` and the loop's own.
    hooks: tmrw_hooks::Hooks,
    /// The model calls a subagent may make, the parent's limit: a `SubagentStop` hook that
    /// always sends it back cannot run it without end.
    max_turns: Option<u32>,
    /// Where a skill a subagent loads asks for an effort or a model for the rest of its turn.
    skill_turns: Option<SkillTurns>,
    /// With `On`, subagents take the effort of their role and the pair of the Router.
    router: RouterMode,
    /// What the host tells each subagent as its turns go on, besides its critical reminder.
    reminders: Option<crate::SubagentReminders>,
}

/// What subagents take from the sessions that launch them, beyond their host.
#[derive(Default)]
pub struct Inherited {
    /// [`crate::AgentConfig::allowed_tools`]: a subagent has none of the tools it leaves out
    /// either.
    pub allowed_tools: Option<Vec<String>>,
    /// [`crate::AgentConfig::max_turns`]: the model calls each subagent may make.
    pub max_turns: Option<u32>,
    /// The hooks of the settings, which subagents fire too.
    pub hooks: tmrw_hooks::Hooks,
    /// [`crate::Core::with_skill_turns`]: a skill a subagent loads steers its turn as it would
    /// the main conversation's.
    pub skill_turns: Option<SkillTurns>,
    /// [`crate::AgentConfig::with_router`]: subagents are routed only when it is `On`.
    pub router: RouterMode,
    /// What the host tells each subagent as its turns go on (plan mode).
    pub reminders: Option<crate::SubagentReminders>,
}

impl Subagents {
    /// `journal` is the one of the sessions that launch them, `tool_output` their budget for the
    /// results of their tools, `context` the settings of their context. Nobody waits for a
    /// subagent: whatever `context` says, it is not interactive.
    pub fn new(
        host: Arc<dyn SubagentHost>,
        background: Arc<Background>,
        journal: Option<Arc<dyn Journal>>,
        tool_output: ToolOutputBudget,
        context: ContextPolicy,
        inherited: Inherited,
    ) -> Arc<Self> {
        let Inherited {
            allowed_tools,
            max_turns,
            hooks,
            skill_turns,
            router,
            reminders,
        } = inherited;
        Arc::new(Self {
            host,
            background,
            journal,
            tool_output: Arc::new(tool_output),
            stagger: Stagger::new(context.stagger, context.relay.margin),
            context: ContextPolicy {
                interactive: false,
                ..context
            },
            allowed: AllowedTools::new(allowed_tools),
            task: OnceLock::new(),
            hooks,
            max_turns,
            skill_turns,
            router,
            reminders,
        })
    }

    /// The `Task` tool that subagents get as well, down to the depth of the session's limits.
    pub fn install(&self, task: &Arc<dyn Tool>) {
        // Installing twice keeps the first tool.
        let _ = self.task.set(Arc::downgrade(task));
    }

    /// The registry of a subagent, and when its agent has servers of its own, the deferred set
    /// of its own their tools join, which expects them.
    fn registry(
        &self,
        run: &SubagentRun,
        depth: u32,
        deferred_tools: bool,
    ) -> (ToolRegistry, Option<DeferredTools>) {
        let mut tools = self.host.tools();
        if self.background.may_launch(depth)
            && let Some(task) = self.task.get().and_then(Weak::upgrade)
        {
            tools.register_shared(task);
        }
        let agent = run.agent.clone();
        tools.retain(move |name| agent.allows(name));
        self.allowed.restrict(&mut tools);
        let own = run.agent.own_servers().map(|_| {
            let own = tools.own_deferred();
            own.expect(1);
            own
        });
        // After the filter: a subagent that keeps an MCP tool can always search for it.
        tools.enable_tool_search(deferred_tools);
        tools.set_background(self.background.clone());
        (tools, own)
    }
}

impl SubagentRunner for Subagents {
    fn start(&self, run: SubagentRun) -> BoxFuture<'_, Result<Started, String>> {
        Box::pin(async move {
            // Read within the call of `Task`, before anything is opened for it.
            let opening = match run.agent.name == FORK {
                true => Opening::Fork(ForkBase::current()?),
                false => Opening::Fresh,
            };
            let routed = match opening {
                Opening::Fresh => self.routed(&run).await,
                _ => Routed::default(),
            };
            let child = self.host.open(&run).await?;
            Ok(self.started(run, child, opening, routed))
        })
    }

    fn resume(&self, run: SubagentRun, id: String) -> BoxFuture<'_, Result<Started, String>> {
        Box::pin(async move {
            let session = SessionId(id);
            let journal = self
                .journal
                .as_ref()
                .ok_or("This agent cannot be resumed: the session keeps no journal.")?;
            let (messages, edits) = journal
                .read_history(&session)
                .await?
                .ok_or_else(|| format!("No transcript of agent {} was found.", session.0))?;
            let history = History::open(&session, messages, edits).map_err(|error| {
                format!(
                    "The transcript of agent {} cannot be read: {error}",
                    session.0
                )
            })?;
            let child = self.host.reopen(&run, &session.0).await?;
            Ok(self.started(
                run,
                child,
                Opening::Resumed(Box::new(history)),
                Routed::default(),
            ))
        })
    }
}

/// How the conversation of a subagent opens.
enum Opening {
    /// Its task is its first prompt.
    Fresh,
    /// It forks the conversation that launched it.
    Fork(ForkBase),
    /// It goes on with the conversation it had when it ended, from its journal: its task is the
    /// next prompt.
    Resumed(Box<History>),
}

/// What the Router settles for a subagent that names no model or effort: the call, the agent
/// and the settings come first.
#[derive(Default)]
struct Routed {
    model: Option<String>,
    effort: Option<Effort>,
}

/// The effort of the role of a built-in or named agent: exploration low, review high.
fn role_effort(name: &str) -> Option<Effort> {
    let name = name.to_ascii_lowercase();
    if name == "explore" {
        Some(Effort::Low)
    } else if name.contains("review") {
        Some(Effort::High)
    } else {
        None
    }
}

impl Subagents {
    /// With the Router `On`, the role's effort without inheriting the parent's, and for an agent
    /// without a model the small model when it explores, else the pair the Router picks between
    /// the parent's model and the small one.
    async fn routed(&self, run: &SubagentRun) -> Routed {
        if self.router != RouterMode::On {
            return Routed::default();
        }
        let role = role_effort(&run.agent.name);
        let effort = run.agent.effort.or_else(|| self.host.effort()).or(role);
        if run.agent.model.is_some() || self.host.model().is_some() {
            return Routed {
                model: None,
                effort: role,
            };
        }
        let small = resolve_model(Some("haiku"), &run.parent.model);
        if run.agent.name.eq_ignore_ascii_case("explore") {
            return Routed {
                model: Some(small),
                effort: role,
            };
        }
        let Some(journal) = &self.journal else {
            return Routed {
                model: None,
                effort: role,
            };
        };
        let provider = self.host.provider();
        let parent = run.parent.model.to_string();
        let mut candidates = Vec::new();
        for model in [parent.clone(), small] {
            let efforts = provider.efforts(&model);
            match (efforts.is_empty(), effort) {
                (true, _) => candidates.push((model, None)),
                (false, Some(wanted)) if efforts.contains(&wanted) => {
                    candidates.push((model, Some(wanted)))
                }
                (false, _) => {
                    candidates.extend(efforts.into_iter().map(|e| (model.clone(), Some(e))))
                }
            }
        }
        candidates.dedup();
        let situation = Situation {
            step: StepKind::ToolLoop,
            model: parent,
            context_tokens: 0,
            cache_warm: true,
            long_ttl: false,
            quota: None,
        };
        let tallies = journal.route_cells().await;
        match Router::default().decide(&situation, &candidates, &tallies, &[]) {
            Some(decision) => Routed {
                model: Some(decision.chosen.model),
                effort: effort.or(decision.chosen.effort),
            },
            None => Routed {
                model: None,
                effort: role,
            },
        }
    }

    /// The run of the subagent `child` that the host opened for `run`. A fork opens with the
    /// history of its parent, on its model, at its effort.
    fn started(&self, run: SubagentRun, child: Child, opening: Opening, routed: Routed) -> Started {
        let depth = run.parent.depth + 1;
        let forks = matches!(opening, Opening::Fork(_));
        let named = match forks {
            true => None,
            false => run
                .agent
                .model
                .clone()
                .or_else(|| self.host.model())
                .or(routed.model),
        };
        let model = resolve_model(named.as_deref(), &run.parent.model);
        let policy = ContextPolicy {
            cache_ttl: self.context.cache_ttl.of_subagent(run.agent.cache_ttl),
            ..self.context.clone()
        }
        .compacting_within(run.agent.auto_compact_window);
        let provider = self.host.provider();
        let capabilities = provider.capabilities(&model);
        let id = child.id;
        let (events, mut sink) = mpsc::channel(1);
        let (tools, own) = self.registry(&run, depth, capabilities.deferred_tools);
        let specs_version = tools.deferred_version();
        // `start` runs inside the call of `Task`: the approver in scope is the parent's, and a
        // background subagent keeps it after that call is over.
        let approver = current_approver()
            .map(|parent| Arc::new(OnBehalfOf::new(parent, run.agent.name.clone())) as _);
        let effort = match forks {
            true => run.parent.effort,
            false => run
                .agent
                .effort
                .or_else(|| self.host.effort())
                .or(routed.effort),
        }
        .or(tmrw_context::Profile::of(&model).effort());
        let caller = (id.as_str().into(), model.as_str().into());
        let context = if run.agent.omit_claude_md {
            None
        } else {
            self.host.context()
        };
        let prompt = run
            .agent
            .instructions(self.host.memory(&run.agent).as_deref());
        let (system, role) = match self.host.system(&model) {
            Some(shared) => (shared, Some(AgentRole::new(&prompt).render().into())),
            None => (prompt, None),
        };
        // The hooks of the agent's frontmatter run while it does, on its own events.
        let scoped = run.agent.hooks.as_ref().map(|hooks| {
            let mut set = tmrw_hooks::HookSet::default();
            // The host told of what cannot be used when it read the agent.
            let _ = set.add_frontmatter(
                tmrw_hooks::Origin::Agent(run.agent.name.as_str().into()),
                hooks,
            );
            self.hooks.scope(&id, set);
            Scoped {
                hooks: self.hooks.clone(),
                scope: id.clone(),
            }
        });
        let agent = HookAgent {
            id: id.clone(),
            kind: run.agent.name.clone(),
        };
        let spending = Spending::current();
        let specs = tools.shared_specs();
        let prefix = PrefixKey::of(&model, &system, &specs, context.as_deref());
        let pacer = crate::pace::Pacer::new(&model);
        let mut session = Session {
            ticket: None,
            cost: spending
                .as_ref()
                .map(|spending| spending.cost().clone())
                .unwrap_or_default(),
            pacer,
            thinking: tmrw_provider::Thinking::default(),
            fast: false,
            spending: spending.clone(),
            reminders: {
                let critical = run.agent.critical_reminder.clone().map(|text| {
                    Box::new(crate::reminders::Critical(text)) as Box<dyn crate::Reminders>
                });
                match (critical, self.reminders.as_ref().and_then(|make| make())) {
                    (Some(first), Some(second)) => {
                        Some(Box::new(crate::reminders::Joined(first, second)) as _)
                    }
                    (first, second) => first.or(second),
                }
            },
            hooks: SessionHooks::new(
                self.hooks.clone(),
                run.parent.session.to_string(),
                Some(agent),
                run.parent.prompt_id.clone(),
            ),
            prompts: PromptQueue::new(SessionId(id.clone()), events.clone()),
            plan: crate::narrative::PlanClock::default(),
            told: Vec::new(),
            steps: crate::route::StepLog::default(),
            router: crate::router::RouterMode::Off,
            signals: None,
            prompt_text: String::new(),
            preloaded: Vec::new(),
            plan_hinted: false,
            occupation: None,
            cooldown: Default::default(),
            wrap: crate::pace::Wrap::Open,
            wrap_told: crate::pace::Wrap::Open,
            decision: None,
            asides: None,
            id: SessionId(id.clone()),
            events,
            approver,
            forker: None,
            reviews: 0,
            todo_required: false,
            history: History::default(),
            depth,
            specs,
            specs_version,
            tools,
            provider,
            effort: EffortState::new(effort, None),
            budget: ContextBudget::new(&model, capabilities.max_context, policy)
                .with_provider(&capabilities),
            outputs: ToolOutputs::new(
                SessionId(id.clone()),
                self.tool_output.clone(),
                self.journal.clone(),
                None,
            ),
            cache: CacheLedger::new(&model, &capabilities),
            system: system.into(),
            context,
            cache_key: prefix.cache_key(),
            environment: self.host.environment(&id).map(Into::into),
            role,
            model,
            frozen_head: false,
            journal: self.journal.clone(),
            max_turns: run.agent.max_turns.or(self.max_turns),
            calls: 0,
            reads_images: capabilities.images,
            relay: Relay::new(&self.context.relay),
            warmer: None,
            steering: TurnSteering::new(self.skill_turns.clone()),
            delegation: Default::default(),
            caller,
            reported: 0,
            turn_results: 0,
            stagnation: None,
            postmortem: None,
            escalation: None,
        };
        let parent = SessionId(run.parent.session.to_string());
        let prompt = run.prompt;
        let call = run.parent.call.clone();
        if let Opening::Fork(fork) = &opening {
            fork.shape(&mut session);
        }
        // A prefix that a cache keeps for a known time is written once for the siblings; a fork's
        // is its parent's, which the parent just read or wrote, and a resumed agent's was written.
        let caches = capabilities.cache != CacheMode::None
            && session.budget.cache_expires()
            && matches!(opening, Opening::Fresh);
        let stagger = caches.then(|| (self.stagger.clone(), prefix));
        let cause = StopCause::default();
        let closing = Closing {
            host: self.host.clone(),
            child: id.clone(),
            live: None,
            cause: cause.clone(),
        };
        let definition = run.agent.clone();
        let run = async move {
            let _scoped = scoped;
            // Dropped with the run, which tells the host it is over and journals a stop.
            let mut closing = closing;
            if let Some(journal) = &session.journal {
                journal.open_child(&session.id, &parent).await;
                closing.opened_in(journal.clone());
            }
            if let Some((stagger, key)) = stagger {
                session.warmer = stagger.enter(key).await;
            }
            session.hooks.subagent_start().await;
            // Its servers have answered, or failed, before it starts, as in Claude Code.
            if let Some(own) = own {
                own.add(closing.host.connect(&definition, &session.id.0).await);
                own.answered();
            }
            let preloaded = match opening {
                Opening::Fresh => closing.host.preload(&definition, &session.id.0).await,
                _ => Vec::new(),
            };
            match opening {
                Opening::Fork(fork) => {
                    fork.inherit(&mut session).await;
                    let directive = fork.directive(&call, &prompt);
                    session.record_directive(directive).await;
                }
                Opening::Resumed(history) => {
                    session.adopt(*history);
                    session.record_prompt(prompt, Vec::new()).await;
                }
                Opening::Fresh => session.record_prompt(prompt, Vec::new()).await,
            }
            // As in Claude Code, its skills follow its task, each in a message of its own.
            for skill in preloaded {
                let content = skill.blocks().into_iter().map(ContentBlock::text).collect();
                session
                    .record(Message {
                        role: Role::User,
                        content,
                    })
                    .await;
            }
            let outcome = session.run_turn().await;
            let step = match &outcome {
                Ok(Event::TurnEnd { .. }) => StepEnd::Done,
                Ok(_) => StepEnd::Error,
                Err(_) => StepEnd::Cancelled,
            };
            session.step_ended(step).await;
            // Its one turn is over: what the skills it loaded asked for ends with it.
            session.steering.prompted(&session.id.0);
            let text = session.history.last_text();
            let (end, report) = match outcome {
                Ok(Event::TurnEnd { .. }) => {
                    let kept = closing.host.finish(&session.id.0).await;
                    (SubagentEnd::Completed, Ok(Report { text, kept }))
                }
                Ok(Event::Error { kind, message, .. }) => {
                    let end = match message == MAX_TURNS {
                        true => SubagentEnd::MaxTurns,
                        false => SubagentEnd::Error {
                            message: message.clone(),
                        },
                    };
                    (end, Err(api_error(kind, &message, &text)))
                }
                _ => {
                    let error = "The agent stopped before it finished its task.";
                    let end = SubagentEnd::Error {
                        message: error.into(),
                    };
                    (end, Err(error.into()))
                }
            };
            closing.ended(&end).await;
            report
        };
        // The parent gets the report; of the events of the run, only what the agent is doing
        // reaches the session, as `SubagentActivity`. They are read while it runs, and no longer.
        let followed = spending.clone().map(|spending| (spending, id.clone()));
        let run = async move {
            let drain = async move {
                let mut doing = None;
                while let Some(event) = sink.recv().await {
                    if let Some((spending, child)) = &followed {
                        spending.follow(child, &event, &mut doing).await;
                    }
                }
                std::future::pending::<Infallible>().await
            };
            tokio::select! {
                report = run => report,
                never = drain => match never {},
            }
        };
        // The subagents it starts report where it does.
        let report = Box::pin(async move {
            match spending {
                Some(spending) => spending.around(run).await,
                None => run.await,
            }
        });
        Started { id, report, cause }
    }
}

/// The hooks an agent brought, which end with it, even when its run is dropped.
struct Scoped {
    hooks: tmrw_hooks::Hooks,
    scope: String,
}

impl Drop for Scoped {
    fn drop(&mut self) {
        self.hooks.unscope(&self.scope);
    }
}

/// A live subagent: its session id and the journal it is open in.
type LiveRun = (String, Arc<dyn Journal>);

/// The subagents whose session is open in a journal and whose end is not recorded yet: whoever
/// takes one out records its end, once.
#[derive(Default)]
struct LiveRuns {
    next: AtomicU64,
    runs: Mutex<HashMap<u64, LiveRun>>,
}

/// Those of the process, which it ends as it exits.
static LIVE: LazyLock<LiveRuns> = LazyLock::new(LiveRuns::default);

impl LiveRuns {
    fn runs(&self) -> MutexGuard<'_, HashMap<u64, LiveRun>> {
        self.runs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `child` runs with its session open in `journal`; the key takes it out.
    fn enlist(&self, child: &str, journal: Arc<dyn Journal>) -> u64 {
        let key = self.next.fetch_add(1, Ordering::Relaxed);
        self.runs().insert(key, (child.to_owned(), journal));
        key
    }

    /// The journal of the run, unless its end is recorded already.
    fn take(&self, key: u64) -> Option<Arc<dyn Journal>> {
        self.runs().remove(&key).map(|(_, journal)| journal)
    }

    fn holds(&self, child: &str) -> bool {
        self.runs().values().any(|(id, _)| id == child)
    }

    /// Records the end of every run as stopped by process exit, and waits at most `within` for
    /// the journals to commit it.
    fn end_all(&self, within: Duration) {
        let runs: Vec<_> = self.runs().drain().map(|(_, run)| run).collect();
        if runs.is_empty() {
            return;
        }
        let end = SubagentEnd::Stopped {
            by: StoppedBy::ProcessExit,
        };
        let rows: Vec<_> = runs
            .iter()
            .map(|(child, journal)| journal.subagent_end(&SessionId(child.clone()), &end))
            .collect();
        let (done, written) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("tmrw-exit-journal".into())
            .spawn(move || {
                futures::executor::block_on(futures::future::join_all(rows));
                let _ = done.send(());
            });
        if spawned.is_ok() {
            let _ = written.recv_timeout(within);
        }
    }
}

/// Records the end of every subagent of the process still running as stopped by process exit,
/// and waits at most `within` for the journal to commit it. Called as the process exits, from
/// any thread: the runs dropped afterwards do not record theirs again.
pub fn end_live_subagents(within: Duration) {
    LIVE.end_all(within);
}

/// Whether `child` runs in this process with its session open in a journal: its end is still to
/// come, and no resumed session is to be told it was lost.
pub fn subagent_runs(child: &str) -> bool {
    LIVE.holds(child)
}

/// A subagent's run, which tells its host when it ends, even when it is dropped, and journals
/// how it ended beside its transcript.
struct Closing {
    host: Arc<dyn SubagentHost>,
    child: String,
    /// Its entry among the live runs, once its session is open in a journal.
    live: Option<u64>,
    /// Who stopped it, when its run is dropped before its end.
    cause: StopCause,
}

impl Closing {
    /// Its session is open in `journal`, which records how it ends from now on.
    fn opened_in(&mut self, journal: Arc<dyn Journal>) {
        self.live = Some(LIVE.enlist(&self.child, journal));
    }

    /// Its journal, unless its end is recorded already.
    fn journal(&mut self) -> Option<Arc<dyn Journal>> {
        self.live.take().and_then(|key| LIVE.take(key))
    }

    /// Records how the run ended, once it is committed.
    async fn ended(&mut self, end: &SubagentEnd) {
        if let Some(journal) = self.journal() {
            journal
                .subagent_end(&SessionId(self.child.clone()), end)
                .await;
        }
    }
}

impl Drop for Closing {
    fn drop(&mut self) {
        // Dropped before its end: stopped. The journal queues the row as it is called.
        if let Some(journal) = self.journal() {
            let by = self.cause.stopped_by();
            drop(
                journal.subagent_end(&SessionId(self.child.clone()), &SubagentEnd::Stopped { by }),
            );
        }
        self.host.close(&self.child);
    }
}

/// `inherit` and no model use the model of the session that launched the subagent, which for a
/// nested one is the spawning subagent's. The Claude aliases name Claude models: under another
/// family they inherit too, as that family has no model of these names.
fn resolve_model(model: Option<&str>, parent: &str) -> String {
    let claude = route(parent) == ANTHROPIC;
    match model.map(str::trim) {
        None | Some("" | "inherit") => parent.into(),
        Some(named) => match ClaudeModel::alias(named) {
            Some(_) if !claude => parent.into(),
            Some(alias) => alias.into(),
            None => named.into(),
        },
    }
}

fn api_error(kind: ErrorKind, message: &str, partial: &str) -> String {
    let error = format!("Agent terminated early due to an API error ({kind:?}): {message}");
    if partial.trim().is_empty() {
        return error;
    }
    format!("{error}\n\nThe agent did not finish its task. What it had written:\n{partial}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tmrw_provider::{AccountSwitch, CacheTurn, SharedMessage};

    /// Keeps the ends it is told.
    #[derive(Default)]
    struct Ends(Mutex<Vec<(String, SubagentEnd)>>);

    impl Journal for Ends {
        fn append(&self, _: &SessionId, _: &SharedMessage) -> BoxFuture<'static, ()> {
            Box::pin(async {})
        }
        fn open_child(&self, _: &SessionId, _: &SessionId) -> BoxFuture<'static, ()> {
            Box::pin(async {})
        }
        fn subagent_end(&self, session: &SessionId, end: &SubagentEnd) -> BoxFuture<'static, ()> {
            self.0
                .lock()
                .unwrap()
                .push((session.0.clone(), end.clone()));
            Box::pin(async {})
        }
        fn account_switch(&self, _: &SessionId, _: &AccountSwitch) -> BoxFuture<'static, ()> {
            Box::pin(async {})
        }
        fn edit(&self, _: &SessionId, _: &crate::ContextEdit) -> BoxFuture<'static, ()> {
            Box::pin(async {})
        }
        fn cache_turn(&self, _: &SessionId, _: &CacheTurn) -> BoxFuture<'static, ()> {
            Box::pin(async {})
        }
    }

    #[test]
    fn an_orderly_exit_journals_each_live_subagent_once_as_stopped_by_process_exit() {
        let live = LiveRuns::default();
        let ends = Arc::new(Ends::default());
        let running = live.enlist("a1", ends.clone());
        let finished = live.enlist("a2", ends.clone());
        assert!(live.take(finished).is_some());

        live.end_all(Duration::from_secs(1));

        let stopped = SubagentEnd::Stopped {
            by: StoppedBy::ProcessExit,
        };
        assert_eq!(*ends.0.lock().unwrap(), [("a1".to_owned(), stopped)]);
        // The run dropped afterwards finds its end recorded.
        assert!(live.take(running).is_none());
    }

    #[test]
    fn claude_aliases_resolve_under_claude_and_inherit_under_gpt() {
        assert_eq!(
            resolve_model(Some("haiku"), "claude-opus-4-5"),
            "claude-haiku-5-5"
        );
        assert_eq!(
            resolve_model(Some("fable"), "claude-opus-5-5"),
            "claude-fable-5-2"
        );
        assert_eq!(resolve_model(Some("haiku"), "gpt-5.5"), "gpt-5.5");
        assert_eq!(
            resolve_model(Some("haiku"), "gemini-2.5-pro"),
            "gemini-2.5-pro"
        );
        // A Claude model behind an endpoint cannot reach the Anthropic alias.
        assert_eq!(
            resolve_model(Some("haiku"), "openrouter/anthropic/claude-sonnet-4.5"),
            "openrouter/anthropic/claude-sonnet-4.5"
        );
        assert_eq!(resolve_model(Some("inherit"), "gpt-5.5"), "gpt-5.5");
        assert_eq!(resolve_model(None, "gpt-5.5"), "gpt-5.5");
        assert_eq!(
            resolve_model(Some("gpt-5-mini"), "claude-opus-4-5"),
            "gpt-5-mini"
        );
    }
}
