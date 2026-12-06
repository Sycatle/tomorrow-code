use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use futures::{StreamExt, stream};
use serde_json::{Value, json};
use tmrw_context::ContextPolicy;
use tmrw_provider::{
    AccountSwitch, ClearAt, Compaction, ContentBlock, Effort, ErrorKind, ImageSource, Message,
    ModelFallback, Provider, Role, StopReason, StreamEvent, SystemNotice, Thinking, ToolContent,
    ToolSpec, ToolSpecs, Usage,
};
use tmrw_tools::{
    APPROVER, Approver, Background, CALLER, Caller, Checkpoints, EffortRequest, Failure, Findings,
    Finished, ForkedSkill, Forker, OutputLimit, PROGRESS, SHELF, SecurityEvent, SkillTurns,
    ToolRegistry, Working,
};
use tokio::sync::mpsc;

use crate::allowed::AllowedTools;
use crate::aside::Asides;
use crate::checkout::{CheckoutWatch, Repository};
use crate::context::{CachedTail, ContextBudget};
use crate::cost::{BudgetStage, CostCounter, NOT_RUN, TicketBudget};
use crate::desk::Desk;
use crate::effort::EffortState;
use crate::escalation::{Escalating, Escalation, Rung};
use crate::executor::{self, Delegation, ExecutorFactory};
use crate::fork::ForkBase;
use crate::history::History;
use crate::hooked::{
    ModelSwitch, Opening, SessionHooks, SessionStart, StopVerdict, reminder_block, text_blocks,
};
use crate::narrative::PlanClock;
use crate::outputs::{OutputRoom, ToolOutputs};
use crate::pace::{Pacer, Wrap};
use crate::parking::Parking;
use crate::planb::PlanB;
use crate::postmortem::{Failure as StepFailure, Postmortem};
use crate::queue::{Delivery, PromptQueue, Sent};
use crate::relay::{Relay, Waited};
use crate::reminders::{ReminderFactory, Reminders, Step};
use crate::route::{RouteCell, RouteDecision, StepEnd, StepLog};
use crate::router::{Cooldown, Occupation, Router, RouterMode, Situation};
use crate::signals::{self, DeferredBrief, RouterSignals};
use crate::snapshots::Snapshots;
use crate::stagger::{PrefixKey, Warmer};
use crate::stagnation::{Stagnation, StagnationThresholds, Stuck};
use crate::steering::TurnSteering;
use crate::subagent::Spending;
use crate::telemetry::CacheLedger;
use crate::{AgentLine, FastLoss};
use crate::{
    Autocompact, Command, CommandCatalog, CompactTrigger, ContextChange, Event, Gesture, Inbox,
    InsightsReport, Interruption, Journal, MissionBoard, Recall, ResumedHistory, SessionId,
    SettledBy, ToolOutputBudget, WindowPace, WorktreePool, ansi, interruption, masking,
};
use std::sync::atomic::{AtomicBool, Ordering};

const CHANNEL_CAPACITY: usize = 256;
pub(crate) const MAX_TOKENS: u32 = 32_000;
/// How many calls of one turn run at once, among those whose tools allow it.
const MAX_PARALLEL_TOOLS: usize = 10;

/// What the model reads when a call of its message asked to end the turn and another failed:
/// Claude Code's words.
const NOT_ENDED: &str = "The turn did not end: a tool call in your last message asked to end it, \
    but another call in that message failed. Deal with the failure, then finish the turn. The \
    calls that succeeded took effect, so do not repeat them.";

/// Message of the error that ends a turn in place of a model call past
/// [`AgentConfig::max_turns`]. The history stays valid.
pub const MAX_TURNS: &str = "Reached the maximum number of turns";

/// Builds the tools of one session: each gets its own state (files read, todo list). A session
/// announces the specs of the registry it got.
pub type ToolFactory = Arc<dyn Fn() -> ToolRegistry + Send + Sync>;

pub struct AgentConfig {
    pub provider: Arc<dyn Provider>,
    pub tools: ToolFactory,
    pub model: String,
    pub system: Arc<str>,
    /// The project context (`CLAUDE.md`), already framed: the first message of every new
    /// conversation, ahead of its first prompt and journaled with it. A resumed conversation keeps
    /// the one its journal holds, so the bytes of its prefix do not change (ADR 0015).
    pub context: Option<String>,
    /// Tool names the model may use; `None` allows every registered tool. The registry of each
    /// session is cut down to them when it opens, `ToolSearch` and the deferred tools of MCP
    /// servers included, and so is that of its subagents ([`crate::Subagents::new`]): the others
    /// are not announced to the model, and a call to one is an unknown tool.
    pub allowed_tools: Option<Vec<String>>,
    /// The reasoning effort of every request; the adapter maps it to what the model accepts.
    pub effort: Option<Effort>,
    /// Where each message is written as it appears; `None` keeps the conversation in memory.
    pub journal: Option<Arc<dyn Journal>>,
    /// The model calls a session may make; the next one ends the turn with [`MAX_TURNS`].
    pub max_turns: Option<u32>,
}

/// Opens sessions that share a configuration and nothing else.
#[derive(Clone)]
pub struct Core {
    config: Arc<AgentConfig>,
    allowed: AllowedTools,
    tool_output: Arc<ToolOutputBudget>,
    context: Arc<ContextPolicy>,
    environment: Option<Arc<str>>,
    /// The version of the system prompt, which the journal records for each session this opens.
    prompt_version: Option<Arc<str>>,
    reminders: Option<ReminderFactory>,
    /// What reads the working copy of the sessions this opens.
    repository: Option<Arc<dyn Repository>>,
    /// The snapshots of the files the turns of the sessions this opens change.
    checkpoints: Option<Arc<Checkpoints>>,
    /// Where the skills invoked in a turn of the sessions this opens ask for an effort or a
    /// model until the next prompt.
    skill_turns: Option<SkillTurns>,
    hooks: tmrw_hooks::Hooks,
    /// How the sessions this opens start, for `SessionStart` or `PostModelSwitch` hooks; `None`
    /// fires neither.
    start: Option<Opening>,
    /// Runs the skills of `context: fork` the person types ([`Command::Fork`]); weak, as it
    /// belongs to the tools of the sessions.
    forker: Option<Weak<dyn Forker>>,
    /// Where [`Command::Decide`] settles the decisions of the sessions this opens; `None`
    /// ignores it.
    inbox: Option<Inbox>,
    /// The task graph the mission commands drive; `None` ignores them.
    missions: Option<Arc<dyn MissionBoard>>,
    /// The worktree pool [`Command::CleanWorktrees`] shrinks; `None` ignores it.
    worktrees: Option<Arc<dyn WorktreePool>>,
    /// The report [`Command::Insights`] writes; `None` ignores it.
    insights: Option<Arc<dyn InsightsReport>>,
    /// The titles and the prompt history [`Command::Title`] and [`Command::History`] read.
    recall: Option<Arc<dyn Recall>>,
    /// The commands [`Command::Commands`] lists; `None` lists none.
    catalog: Option<Arc<dyn CommandCatalog>>,
    /// The project of the sessions this opens without a client: their questions go to the inbox.
    unattended: Option<String>,
    /// What parks the sessions when the OAuth credit of their provider is refused.
    plan_b: Option<PlanB>,
    /// The budget, in dollars, of each session this opens with its subagents; `None` sets none.
    budget_usd: Option<f64>,
    /// The budget of the ticket the sessions this opens work on; it replaces `budget_usd`.
    ticket_budget: Option<TicketBudget>,
    /// No level is chosen: the table of the kinds of step decides the effort of each call
    /// (decision L12-1, #81).
    effort_table: bool,
    /// When the main conversations this opens are told they are stuck.
    stagnation: StagnationThresholds,
    /// The auto memory folder and the small model the post-mortem of the work of each session
    /// this opens is written with; `None` writes none.
    postmortem: Option<(std::path::PathBuf, Arc<dyn tmrw_hooks::Judge>)>,
    /// What the Router does with its decisions.
    router: RouterMode,
    /// What the Router asks at the frontiers.
    signals: Option<Arc<dyn RouterSignals>>,
    /// What the settings say of the reasoning of the sessions this opens.
    thinking: Thinking,
    /// The sessions this opens start in the fast tier of the provider (`fastMode`).
    fast: bool,
    /// Opens the executors that models named `claude-code/…` or `codex/…` go to.
    executors: Option<Arc<dyn ExecutorFactory>>,
    /// How often the autonomous work of a session pushes its state (`progress.interval`).
    progress: Duration,
    /// Where each pushed state goes besides the events.
    progress_listeners: Vec<Arc<dyn crate::ProgressListener>>,
}

impl Core {
    pub fn new(config: AgentConfig) -> Self {
        Self {
            allowed: AllowedTools::new(config.allowed_tools.clone()),
            config: Arc::new(config),
            tool_output: Arc::default(),
            context: Arc::default(),
            environment: None,
            prompt_version: None,
            hooks: tmrw_hooks::Hooks::default(),
            start: None,
            reminders: None,
            repository: None,
            checkpoints: None,
            skill_turns: None,
            forker: None,
            inbox: None,
            missions: None,
            worktrees: None,
            insights: None,
            recall: None,
            catalog: None,
            plan_b: None,
            unattended: None,
            budget_usd: None,
            ticket_budget: None,
            effort_table: false,
            stagnation: StagnationThresholds::default(),
            postmortem: None,
            router: RouterMode::default(),
            signals: None,
            thinking: Thinking::default(),
            fast: false,
            executors: None,
            progress: crate::progress::PROGRESS_INTERVAL,
            progress_listeners: Vec::new(),
        }
    }

    /// With `on`, no level is chosen for the sessions this opens: the effort of each call comes
    /// from the table of the kinds of step until a level is asked for (decision L12-1).
    /// The sessions this opens write their post-mortem in the auto memory `dir` when they end,
    /// worded by `judge` (the small model).
    pub fn with_postmortem(
        mut self,
        dir: std::path::PathBuf,
        judge: Arc<dyn tmrw_hooks::Judge>,
    ) -> Self {
        self.postmortem = Some((dir, judge));
        self
    }

    pub fn with_effort_table(mut self, on: bool) -> Self {
        self.effort_table = on;
        self
    }

    /// The reasoning the settings ask for (`alwaysThinkingEnabled`, `MAX_THINKING_TOKENS`).
    pub fn with_thinking(mut self, thinking: Thinking) -> Self {
        self.thinking = thinking;
        self
    }

    /// The sessions this opens run the turns of the models that name an executor on it.
    pub fn with_executors(mut self, factory: Arc<dyn ExecutorFactory>) -> Self {
        self.executors = Some(factory);
        self
    }

    /// The sessions this opens start in the fast tier of the provider when `on` (`fastMode`).
    pub fn with_fast(mut self, on: bool) -> Self {
        self.fast = on;
        self
    }

    /// How often the sessions this opens push their state while they work alone, when nothing
    /// else made them push it (`progress.interval`).
    pub fn with_progress_interval(mut self, every: Duration) -> Self {
        self.progress = every;
        self
    }

    /// Also tells `listener` each state the sessions this opens push: the hook of the channels
    /// that are not a host (Web Push).
    pub fn with_progress_listener(mut self, listener: Arc<dyn crate::ProgressListener>) -> Self {
        self.progress_listeners.push(listener);
        self
    }

    /// The commands the sessions this opens list on [`Command::Commands`].
    pub fn with_catalog(mut self, catalog: Arc<dyn CommandCatalog>) -> Self {
        self.catalog = Some(catalog);
        self
    }

    /// The report the sessions this opens write on [`Command::Insights`].
    pub fn with_insights(mut self, report: Arc<dyn InsightsReport>) -> Self {
        self.insights = Some(report);
        self
    }

    /// The titles and prompts the sessions this opens read on [`Command::Title`] and
    /// [`Command::History`].
    pub fn with_recall(mut self, recall: Arc<dyn Recall>) -> Self {
        self.recall = Some(recall);
        self
    }

    /// The worktree pool the sessions this opens clean on [`Command::CleanWorktrees`].
    pub fn with_worktrees(mut self, pool: Arc<dyn WorktreePool>) -> Self {
        self.worktrees = Some(pool);
        self
    }

    /// The task graph the mission commands of the sessions this opens read and drive.
    pub fn with_missions(mut self, board: Arc<dyn MissionBoard>) -> Self {
        self.missions = Some(board);
        self
    }

    /// The inbox the decisions of the sessions this opens wait in.
    pub fn with_inbox(mut self, inbox: Inbox) -> Self {
        self.inbox = Some(inbox);
        self
    }

    /// The sessions this opens park at a refused OAuth credit and share one decision of the
    /// inbox ([`PlanB`]).
    pub fn with_plan_b(mut self, plan_b: PlanB) -> Self {
        self.plan_b = Some(plan_b);
        self
    }

    /// The sessions this opens work in `project` without a client: their questions park in the
    /// inbox, whose delay applies the recommendation, and the answers come back as messages.
    /// Needs [`Self::with_inbox`].
    pub fn with_unattended(mut self, project: impl Into<String>) -> Self {
        self.unattended = Some(project.into());
        self
    }

    /// The budget, in dollars at list prices, of each session this opens, subagents and the
    /// calls made for it included: at 100 % the session concludes in a turn without tools, at
    /// 120 % it stops.
    pub fn with_budget(mut self, usd: Option<f64>) -> Self {
        self.budget_usd = usd;
        self
    }

    /// The budget of a ticket for the sessions this opens: its other sessions already spent
    /// `prior_usd` of it. At 80 % the model is told and the inbox gets an entry of kind budget;
    /// at 100 % the session concludes, at 120 % it stops.
    pub fn with_ticket_budget(mut self, budget: Option<TicketBudget>) -> Self {
        self.ticket_budget = budget;
        self
    }

    /// What runs the skills of `context: fork` the person types in the sessions this opens;
    /// without it, they fail as Claude Code does with no agent to fork to.
    pub fn with_forker(mut self, forker: Weak<dyn Forker>) -> Self {
        self.forker = Some(forker);
        self
    }

    /// What reads the working copy: each session this opens tells where it stands
    /// ([`Event::Checkout`]) when it opens and after each turn. Subagents tell nothing.
    pub fn with_repository(mut self, repository: Arc<dyn Repository>) -> Self {
        self.repository = Some(repository);
        self
    }

    /// The snapshots of the files: each session this opens marks its turns in them, so that the
    /// first change of a turn takes one, and answers [`Command::Undo`] and [`Command::Diff`] over
    /// them. They follow the session last opened. The tools that change files take the snapshot
    /// ([`tmrw_tools::Checkpointed`]); subagents mark no turn of their own.
    pub fn with_checkpoints(mut self, checkpoints: Arc<Checkpoints>) -> Self {
        self.checkpoints = Some(checkpoints);
        self
    }

    /// Where the skills invoked in a turn of each session this opens ask for an effort or a
    /// model, for the requests of that turn. Subagents keep theirs.
    pub fn with_skill_turns(mut self, turns: SkillTurns) -> Self {
        self.skill_turns = Some(turns);
        self
    }

    /// What the host tells the model of each session this opens as its turns go on (plan mode),
    /// in system messages at the end of the context. Subagents get none.
    pub fn with_reminders(mut self, reminders: ReminderFactory) -> Self {
        self.reminders = Some(reminders);
        self
    }

    /// How the sessions this opens start, which their `SessionStart` hooks read; without it
    /// none fires.
    pub fn with_session_start(mut self, start: SessionStart) -> Self {
        self.start = Some(Opening::Start(start));
        self
    }

    /// The sessions this opens go on with the conversation of another model, which their
    /// `PostModelSwitch` hooks read.
    pub fn with_model_switch(mut self, switch: ModelSwitch) -> Self {
        self.start = Some(Opening::Switched(switch));
        self
    }

    /// The hooks of the settings files (ADR 0005), fired by the sessions this opens around their
    /// prompts and turns. Subagents have theirs ([`crate::Subagents::new`]).
    pub fn with_hooks(mut self, hooks: tmrw_hooks::Hooks) -> Self {
        self.hooks = hooks;
        self
    }

    /// The version of the system prompt (its core, the layer of its family), which the journal
    /// records each time this opens a session: what a comparison of two prompts reads.
    pub fn with_prompt_version(mut self, version: &str) -> Self {
        self.prompt_version = Some(version.into());
        self
    }

    /// The environment block ([`tmrw_context::Environment`]) a new conversation opens with,
    /// after the project context and out of its frozen entry: it differs from one worktree to
    /// the next (ADR 0015). A resumed conversation keeps what its journal holds.
    pub fn with_environment(mut self, environment: &str) -> Self {
        self.environment = Some(environment.into());
        self
    }

    /// How the sessions this opens keep their context: when the cost model rewrites it, where the
    /// quality zone starts, what the margins are. Subagents have their own
    /// ([`crate::Subagents::new`]).
    pub fn with_context(mut self, policy: ContextPolicy) -> Self {
        self.context = Arc::new(policy);
        self
    }

    /// When the main conversations this opens are told they are stuck and must replan.
    pub fn with_stagnation(mut self, thresholds: StagnationThresholds) -> Self {
        self.stagnation = thresholds;
        self
    }

    /// The classifier the Router asks for its signals at the frontiers of the sessions this opens.
    pub fn with_signals(mut self, signals: Option<Arc<dyn RouterSignals>>) -> Self {
        self.signals = signals;
        self
    }

    /// What the Router does in the sessions this opens (`router.mode`).
    pub fn with_router(mut self, mode: RouterMode) -> Self {
        self.router = mode;
        self
    }

    /// The budget of a tool result in the sessions this opens: what is over it reaches the model
    /// as a preview and a reference to the full output, which the journal keeps. Subagents have
    /// their own ([`crate::Subagents::new`]).
    pub fn with_tool_output(mut self, budget: ToolOutputBudget) -> Self {
        self.tool_output = Arc::new(budget);
        self
    }

    /// Starts session `id` on the current tokio runtime, from `history`, read from the journal
    /// beforehand ([`ResumedHistory::replay`]). Its channels are its own: a client slow to read
    /// its events holds back no other session. The session stops once the command sender is
    /// dropped and its turns are over, or once nobody receives its events.
    pub fn open(
        &self,
        id: SessionId,
        history: ResumedHistory,
    ) -> (mpsc::Sender<Command>, mpsc::Receiver<Event>) {
        let (history, cache_turns) = history.into_parts();
        let (command_tx, command_rx) = mpsc::channel(CHANNEL_CAPACITY);
        let (event_tx, event_rx) = mpsc::channel(CHANNEL_CAPACITY);
        let (pushed_tx, pushed_rx) = mpsc::channel(CHANNEL_CAPACITY);
        let mut listeners = self.progress_listeners.clone();
        // An unattended session tells the daemon's channels through the inbox.
        if let (Some(project), Some(inbox)) = (&self.unattended, &self.inbox) {
            listeners.push(Arc::new(crate::progress::InboxProgress {
                inbox: inbox.clone(),
                project: project.clone(),
            }));
        }
        tokio::spawn(crate::progress::relay(
            id.clone(),
            event_rx,
            pushed_tx,
            self.progress,
            listeners,
        ));
        let config = &self.config;
        let capabilities = config.provider.capabilities(&config.model);
        let mut tools = (config.tools)();
        self.allowed.restrict(&mut tools);
        // Before the specs: a tool that joins in between is read at the first request.
        let specs_version = tools.deferred_version();
        let parking = self
            .inbox
            .clone()
            .zip(self.unattended.clone())
            .map(|(inbox, project)| {
                Parking::new(
                    inbox,
                    project,
                    id.clone(),
                    event_tx.clone(),
                    command_tx.downgrade(),
                )
            });
        let mut desk = Desk::new(id.clone(), event_tx.clone());
        if let Some(parking) = &parking {
            parking.resume();
            desk = desk.unattended(parking.clone());
        }
        let snapshots = Snapshots::new(self.checkpoints.clone(), id.clone(), event_tx.clone());
        let mut effort = EffortState::new(config.effort, history.noticed());
        if self.effort_table {
            effort.automatic();
        }
        let frozen_bytes = history.frozen_bytes();
        let caller = (id.0.as_str().into(), config.model.as_str().into());
        let specs = tools.shared_specs();
        let cache_key = PrefixKey::of(
            &config.model,
            &config.system,
            &specs,
            config.context.as_deref(),
        )
        .cache_key();
        let cost = match &self.ticket_budget {
            Some(ticket) => {
                CostCounter::new(Some(ticket.limit_usd())).starting_at(ticket.prior_usd())
            }
            None => CostCounter::new(self.budget_usd),
        };
        let asides = Asides::new(
            config.provider.clone(),
            event_tx.clone(),
            id.clone(),
            cost.clone(),
        );
        let session =
            Session {
                spending: None,
                cost: cost.clone(),
                ticket: self.ticket_budget.clone().map(|budget| TicketWatch {
                    budget,
                    inbox: self.inbox.clone(),
                    warned: AtomicBool::new(false),
                }),
                asides: Some(asides.clone()),
                reminders: self
                    .reminders
                    .as_ref()
                    .map(|make| make(&id, &history.recalled())),
                outputs: ToolOutputs::new(
                    id.clone(),
                    self.tool_output.clone(),
                    config.journal.clone(),
                    Some(asides.clone()),
                ),
                hooks: SessionHooks::new(self.hooks.clone(), id.0.clone(), None, None),
                prompts: PromptQueue::new(id.clone(), event_tx.clone()),
                plan: PlanClock::default(),
                told: Vec::new(),
                steps: StepLog::default(),
                router: self.router,
                signals: self.signals.clone(),
                prompt_text: String::new(),
                preloaded: Vec::new(),
                plan_hinted: false,
                occupation: None,
                cooldown: Cooldown::default(),
                wrap: Wrap::Open,
                wrap_told: Wrap::Open,
                decision: None,
                id,
                events: event_tx,
                approver: Some(Arc::new(desk.clone())),
                forker: self.forker.clone(),
                reviews: 0,
                todo_required: self.unattended.is_some(),
                frozen_head: history.opens_with_context(),
                cache: CacheLedger::resumed(
                    &config.model,
                    &capabilities,
                    &cache_turns,
                    !history.is_empty(),
                ),
                history,
                depth: 0,
                specs,
                specs_version,
                tools,
                provider: config.provider.clone(),
                model: config.model.clone(),
                system: config.system.clone(),
                context: config.context.clone(),
                environment: self.environment.clone(),
                role: None,
                cache_key,
                effort,
                journal: config.journal.clone(),
                max_turns: config.max_turns,
                calls: 0,
                budget: ContextBudget::new(
                    &config.model,
                    capabilities.max_context,
                    (*self.context).clone(),
                )
                .with_provider(&capabilities)
                .with_frozen(frozen_bytes),
                reads_images: capabilities.images,
                relay: Relay::new(&self.context.relay),
                warmer: None,
                caller,
                reported: 0,
                turn_results: 0,
                steering: TurnSteering::new(self.skill_turns.clone()),
                delegation: Delegation::new(self.executors.clone(), Arc::new(desk.clone())),
                pacer: Pacer::new(&config.model),
                stagnation: Some(Stagnation::new(self.stagnation)),
                postmortem: self.postmortem.as_ref().and_then(|(dir, judge)| {
                    let memory = tmrw_context::AutoMemory::open(dir.clone()).ok()?;
                    Some((Postmortem::new(memory), judge.clone()))
                }),
                escalation: Some(Escalation::new(
                    self.inbox
                        .clone()
                        .zip(self.unattended.clone().or_else(|| {
                            self.ticket_budget.as_ref().map(|t| t.project().to_owned())
                        }))
                        .map(|(inbox, project)| Escalating { inbox, project }),
                    self.ticket_budget
                        .as_ref()
                        .map(|t| t.reference().to_owned()),
                )),
                thinking: self.thinking,
                fast: self.fast && config.provider.fast_mode(&config.model),
            };
        if let (Some(journal), Some(version)) = (&session.journal, &self.prompt_version) {
            tokio::spawn(journal.prompt_version(&session.id, version));
        }
        let spending = Spending::new(session.id.clone(), session.events.clone(), cost);
        let session_prompts = session.prompts.clone();
        let background = session.tools.background().cloned();
        let session_id = session.id.clone();
        let events = session.events.clone();
        let checkout = self.repository.clone().map(|repository| {
            CheckoutWatch::new(repository, session.id.clone(), session.events.clone())
        });
        tokio::spawn(spending.around(run_session(
            session,
            command_rx,
            Routes {
                desk,
                prompts: session_prompts,
                snapshots,
                background,
                inbox: self.inbox.clone(),
                missions: self.missions.clone(),
                worktrees: self.worktrees.clone(),
                insights: self.insights.clone(),
                recall: self.recall.clone(),
                catalog: self.catalog.clone(),
                parking,
                plan_b: self.plan_b.clone().map(|plan| Seat {
                    plan,
                    project: self.unattended.clone().unwrap_or_default(),
                    commands: command_tx.downgrade(),
                }),
                journal: config.journal.clone(),
                events,
                session: session_id,
                asides,
            },
            self.start.clone(),
            checkout,
        )));
        (command_tx, pushed_rx)
    }
}

/// The 80 % warning of a ticket's budget, given once per session.
pub(crate) struct TicketWatch {
    budget: TicketBudget,
    inbox: Option<Inbox>,
    warned: AtomicBool,
}

pub(crate) struct Session {
    pub(crate) id: SessionId,
    pub(crate) events: mpsc::Sender<Event>,
    /// Where a subagent counts what its calls cost; `None` for the main conversation, whose
    /// calls are in its own events.
    pub(crate) spending: Option<Spending>,
    /// What the tree of the session spent, against its budget.
    pub(crate) cost: CostCounter,
    /// The budget of the ticket the session works on; `None` for a subagent.
    pub(crate) ticket: Option<TicketWatch>,
    /// Who answers the questions of the tool calls; `None` when the session has nobody to ask.
    pub(crate) approver: Option<Arc<dyn Approver>>,
    /// Runs the skills of `context: fork` the person types; `None` for a subagent.
    pub(crate) forker: Option<Weak<dyn Forker>>,
    /// How many times in a row the cold reviewers sent the model back to work.
    pub(crate) reviews: u32,
    /// An unattended session must keep a todo list: told once when a turn that did work ends without one.
    pub(crate) todo_required: bool,
    /// The conversation the requests send; the journal keeps the messages as they were produced.
    pub(crate) history: History,
    /// 0 for the main conversation, 1 for a subagent of it, and so on.
    pub(crate) depth: u32,
    pub(crate) tools: ToolRegistry,
    /// The specs of `tools`, as the requests send them.
    pub(crate) specs: ToolSpecs,
    /// The version of the deferred tools `specs` were read at: MCP tools that arrive later change
    /// it, and the next request reads the specs again.
    pub(crate) specs_version: u64,
    pub(crate) provider: Arc<dyn Provider>,
    pub(crate) model: String,
    pub(crate) system: Arc<str>,
    /// What a conversation that is still empty opens with: the project context, frozen in the
    /// cache, then the environment.
    pub(crate) context: Option<String>,
    pub(crate) environment: Option<Arc<str>>,
    /// The role of a subagent that shares the main conversation's system prompt: its agent's
    /// prompt, after the environment ([`tmrw_context::AgentRole`]).
    pub(crate) role: Option<Arc<str>>,
    /// What routes the requests to the cache of every session that opens with the same prefix
    /// ([`PrefixKey::cache_key`]).
    pub(crate) cache_key: String,
    /// The conversation opens with its context message.
    pub(crate) frozen_head: bool,
    pub(crate) effort: EffortState,
    pub(crate) journal: Option<Arc<dyn Journal>>,
    pub(crate) max_turns: Option<u32>,
    /// The model calls made so far.
    pub(crate) calls: u32,
    /// The size of the conversation against the window of the model.
    pub(crate) budget: ContextBudget,
    /// Bounds the results of the tools, and keeps what it cuts.
    pub(crate) outputs: ToolOutputs,
    /// What the prompt cache did on each call.
    pub(crate) cache: CacheLedger,
    /// The model of the session reads images: a prompt that carries some is refused otherwise.
    pub(crate) reads_images: bool,
    /// What the session does while its person is away, and when they come back.
    pub(crate) relay: Relay,
    /// The subagent whose first call writes the prefix its siblings wait for.
    pub(crate) warmer: Option<Warmer>,
    /// What the host tells the model as the turns go on; `None` for a subagent.
    pub(crate) reminders: Option<Box<dyn Reminders>>,
    /// The session id and the model as each tool call is told them, shared.
    pub(crate) caller: (Arc<str>, Arc<str>),
    /// The hooks of its prompts and turns.
    pub(crate) hooks: SessionHooks,
    /// The turns that reports of monitors started since the last prompt.
    pub(crate) reported: u32,
    /// The results of tool calls the turn in progress recorded: what an interrupt keeps.
    pub(crate) turn_results: u32,
    /// Watches the steps for a loop or a lack of progress; `None` for a subagent.
    pub(crate) stagnation: Option<Stagnation>,
    /// The failures of the work, written to the memory when the session ends; `None` for a
    /// subagent.
    pub(crate) postmortem: Option<(Postmortem, Arc<dyn tmrw_hooks::Judge>)>,
    /// The ladder a stuck session climbs; `None` for a subagent.
    pub(crate) escalation: Option<Escalation>,
    /// The effort and the model the skills invoked in the turn ask for.
    pub(crate) steering: TurnSteering,
    /// The kind of each step, whose effort the table gives when no level is chosen.
    pub(crate) pacer: Pacer,
    /// What the settings say of the reasoning of the requests.
    pub(crate) thinking: Thinking,
    /// The requests go to the fast tier of the provider (`/fast`).
    pub(crate) fast: bool,
    /// The executor that runs the turns of a model that names one.
    pub(crate) delegation: Delegation,
    /// The prompts sent while a turn runs, until they reach the model.
    pub(crate) prompts: PromptQueue,
    /// Times the steps of the plan, for the host.
    pub(crate) plan: PlanClock,
    /// What the commands of the host changed that the model learns with the next prompt: a
    /// hunk the person took back.
    pub(crate) told: Vec<String>,
    /// What `/btw` and `/recap` read: the conversation as the model last read it; `None` for a
    /// subagent.
    pub(crate) asides: Option<Asides>,
    /// How its steps end, for the Router.
    pub(crate) steps: StepLog,
    /// What the Router does with its decisions.
    pub(crate) router: RouterMode,
    /// What the Router asks at the frontiers; `None` for a subagent.
    pub(crate) signals: Option<Arc<dyn RouterSignals>>,
    /// The last prompt of the person, which the signals read.
    pub(crate) prompt_text: String,
    /// The deferred tools the Router listed up front.
    pub(crate) preloaded: Vec<String>,
    /// The model was told once that the plan is worth it.
    pub(crate) plan_hinted: bool,
    /// How full the windows of the subscription were at the last quota the provider sent.
    pub(crate) occupation: Option<Occupation>,
    /// The models that gave way, left out of the Router's candidates for a while.
    pub(crate) cooldown: Cooldown,
    /// The wrap-up the usage windows call for.
    pub(crate) wrap: Wrap,
    /// The highest wrap-up the model was told of.
    pub(crate) wrap_told: Wrap,
    /// The decision of the Router the step in progress follows, by its number in the journal.
    pub(crate) decision: Option<u64>,
}

/// The turns that reports of monitors may start with no prompt in between; past them the
/// reports wait for the next prompt.
pub(crate) const REPORTED_TURNS: u32 = 50;

/// The event receiver was dropped: nobody listens, so the session stops.
pub(crate) struct Closed;

/// What a session was told to do and has not started.
enum Queued {
    Prompt(Prompt),
    Compact(Option<String>),
    Context,
    Autocompact(Autocompact),
    Pin(String),
    CompactPreview,
    Effort(Effort),
    /// No level is chosen any more: the table decides.
    AutoEffort,
    /// `/fast on|off`.
    Fast(bool),
    /// `cut`: it interrupted the turn that ran, whose prompt it asks again.
    Full {
        cut: bool,
    },
    Undo,
    Redo,
    /// Goes on with the turn an interrupt cut.
    Resume,
    /// Runs the call a hook deferred, then goes on with the turn.
    Deferred(String, Vec<ContentBlock>),
    /// Runs a skill the person typed in its agent; `.1`: it was sent while a turn ran.
    Fork(ForkedSkill, bool),
    /// Sends a task off to a fork of the conversation, in the background (`/subtask`).
    Subtask(String),
    /// Takes the conversation and the files back to before a prompt.
    Rewind {
        back: usize,
        conversation: bool,
        code_since: Option<i64>,
    },
    /// Takes a hunk of a file back, or the whole file.
    Revert(String, Option<u32>, Option<String>),
    /// An `asyncRewake` hook woke the idle session: a turn on what it said.
    Woken,
    /// A monitor reported to the idle session: a turn on what it said.
    Reported,
}

impl Queued {
    /// What a command queues. `Interrupt` and `Permission` are the business of the turn in
    /// progress and queue nothing; `Enqueue` and `Unqueue` go to the [`PromptQueue`], `Diff`,
    /// `Review` and `StopBackground` are answered at once.
    fn of(command: Command) -> Option<Self> {
        match command {
            Command::Prompt { text, images } => Some(Queued::Prompt(Prompt::Sent(text, images))),
            Command::Compact { instructions } => Some(Queued::Compact(instructions)),
            Command::Context => Some(Queued::Context),
            Command::Autocompact { setting } => Some(Queued::Autocompact(setting)),
            Command::Pin { text } => Some(Queued::Pin(text)),
            Command::CompactPreview => Some(Queued::CompactPreview),
            Command::Effort { effort } => Some(Queued::Effort(effort)),
            Command::AutoEffort => Some(Queued::AutoEffort),
            Command::Fast { on } => Some(Queued::Fast(on)),
            Command::Full => Some(Queued::Full { cut: false }),
            Command::Undo => Some(Queued::Undo),
            Command::Redo => Some(Queued::Redo),
            Command::Rewind {
                back,
                conversation,
                code_since,
            } => Some(Queued::Rewind {
                back,
                conversation,
                code_since,
            }),
            Command::Resume => Some(Queued::Resume),
            Command::RunDeferred { id, answered } => Some(Queued::Deferred(id, answered)),
            Command::Fork { skill, queued } => Some(Queued::Fork(skill, queued)),
            Command::Subtask { task } => Some(Queued::Subtask(task)),
            Command::Revert {
                path,
                hunk,
                snapshot,
            } => Some(Queued::Revert(path, hunk, snapshot)),
            Command::Interrupt
            | Command::StopBackground
            | Command::CleanWorktrees
            | Command::Insights { .. }
            | Command::Title
            | Command::History { .. }
            | Command::Commands
            | Command::SkillShown { .. }
            | Command::AgentView { .. }
            | Command::AgentWrite { .. }
            | Command::AgentStop { .. }
            | Command::Aside { .. }
            | Command::Recap { .. }
            | Command::Permission { .. }
            | Command::Decide { .. }
            | Command::MissionView
            | Command::TaskPause { .. }
            | Command::TaskResume { .. }
            | Command::TaskStop { .. }
            | Command::Enqueue { .. }
            | Command::Unqueue { .. }
            | Command::Diff { .. }
            | Command::Review { .. } => None,
        }
    }

    /// What `command` queues, the prompts it sends to the queue of `routes` included.
    async fn taking(command: Command, routes: &Routes) -> Result<Option<Self>, Closed> {
        let prompts = &routes.prompts;
        match command {
            Command::Enqueue {
                text,
                images,
                after_turn,
                prepared,
                now: _,
            } => {
                let sent = Sent {
                    text,
                    images,
                    after_turn,
                    prepared,
                };
                let id = prompts.push(sent).await?;
                Ok(Some(Queued::Prompt(Prompt::Waiting(id))))
            }
            Command::Unqueue { id, to: None } => prompts.remove(id).await.map(|()| None),
            Command::Unqueue { id, to: Some(to) } => prompts.reorder(id, to).await.map(|()| None),
            Command::Diff { scope } => {
                routes.snapshots.diff(scope);
                Ok(None)
            }
            Command::Review { snapshot } => {
                routes.snapshots.review(snapshot);
                Ok(None)
            }
            Command::StopBackground => {
                routes.stop_background().await?;
                Ok(None)
            }
            Command::CleanWorktrees => {
                routes.clean_worktrees().await?;
                Ok(None)
            }
            Command::Commands => {
                routes.commands(None).await?;
                Ok(None)
            }
            Command::SkillShown { name, shown } => {
                let saved = match &routes.catalog {
                    Some(catalog) => catalog.show(&name, shown).err(),
                    None => Some("no commands in this session".to_owned()),
                };
                routes.commands(saved).await?;
                Ok(None)
            }
            Command::Title => {
                routes.title().await?;
                Ok(None)
            }
            Command::History { everywhere } => {
                routes.history(everywhere).await?;
                Ok(None)
            }
            Command::Insights { days } => {
                routes.insights(days).await?;
                Ok(None)
            }
            Command::AgentView { id } => {
                routes.agent_view(id).await?;
                Ok(None)
            }
            Command::AgentWrite { id, text } => {
                routes.agent_write(id, text).await?;
                Ok(None)
            }
            Command::AgentStop { id } => {
                routes.agent_stop(&id).await?;
                Ok(None)
            }
            Command::Aside { question } => {
                routes.asides.ask(question);
                Ok(None)
            }
            Command::Recap { away } => {
                routes.asides.recap(away);
                Ok(None)
            }
            Command::Permission { id, answer } => {
                routes.desk.answer(&id, answer);
                Ok(None)
            }
            Command::MissionView => {
                routes.mission(None).await?;
                Ok(None)
            }
            Command::TaskPause { node } => {
                routes.mission(Some((node, Gesture::Pause))).await?;
                Ok(None)
            }
            Command::TaskResume { node } => {
                routes.mission(Some((node, Gesture::Resume))).await?;
                Ok(None)
            }
            Command::TaskStop { node } => {
                routes.mission(Some((node, Gesture::Stop))).await?;
                Ok(None)
            }
            Command::Decide { id, answer } => {
                routes.decide(&id, answer).await?;
                Ok(None)
            }
            command => Ok(Queued::of(command)),
        }
    }
}

/// The prompt of a turn to come.
enum Prompt {
    /// Sent while the session waited, or before its first turn: the host showed it.
    Sent(String, Vec<ImageSource>),
    /// The prompt `.0` of the [`PromptQueue`].
    Waiting(u64),
}

impl Prompt {
    /// Its text and images; `None` for a queued one that already steered a turn, opened one
    /// merged with another, or was taken out.
    async fn take(
        self,
        prompts: &PromptQueue,
    ) -> Result<Option<(String, Vec<ImageSource>)>, Closed> {
        match self {
            Prompt::Sent(text, images) => Ok(Some((text, images))),
            Prompt::Waiting(id) => Ok(prompts
                .start(id)
                .await?
                .map(|merged| (merged.read, merged.images))),
        }
    }
}

/// Where the commands that are not queued go: the answers to permission questions, the prompts
/// sent while a turn runs, the diffs.
struct Routes {
    desk: Desk,
    prompts: PromptQueue,
    snapshots: Snapshots,
    /// The tasks of the session tree that run in the background; `None` when it starts none.
    background: Option<Arc<Background>>,
    /// Where the decisions that wait for a person are settled.
    inbox: Option<Inbox>,
    /// The task graph the mission commands drive.
    missions: Option<Arc<dyn MissionBoard>>,
    /// The worktree pool of the repository.
    worktrees: Option<Arc<dyn WorktreePool>>,
    /// The report of the recent sessions.
    insights: Option<Arc<dyn InsightsReport>>,
    /// The titles and the prompt history.
    recall: Option<Arc<dyn Recall>>,
    /// The commands [`Command::Commands`] lists; `None` lists none.
    catalog: Option<Arc<dyn CommandCatalog>>,
    /// Where the answer of a decision of an unattended session goes back to it.
    parking: Option<Parking>,
    /// Where the session parks when its OAuth credit is refused.
    plan_b: Option<Seat>,
    /// Where the transcripts of the subagents are read.
    journal: Option<Arc<dyn Journal>>,
    events: mpsc::Sender<Event>,
    session: SessionId,
    /// Where `/btw` and `/recap` go.
    asides: Asides,
}

/// A session's place in the decision of a refused OAuth credit.
struct Seat {
    plan: PlanB,
    project: String,
    commands: mpsc::WeakSender<Command>,
}

impl Routes {
    /// The decision this error parks, when it is the refusal of the subscription: the turn is
    /// over, so the session is at a safe point.
    async fn parked_by(&self, event: &Event) -> Option<Event> {
        let (Event::Error { kind, message, .. }, Some(seat)) = (event, &self.plan_b) else {
            return None;
        };
        if *kind != ErrorKind::UnauthorizedClient {
            return None;
        }
        let decision = seat
            .plan
            .refuse(&self.session, &seat.project, seat.commands.clone(), message)
            .await?;
        Some(Event::DecisionParked {
            session_id: self.session.clone(),
            decision,
        })
    }

    /// Settles the decision `id` with what a person answered, and says so. One that does not
    /// wait changes nothing; a journal that cannot write is the host's to report, as for every row.
    async fn decide(&self, id: &str, answer: Value) -> Result<(), Closed> {
        let Some(inbox) = &self.inbox else {
            return Ok(());
        };
        let Ok(Some(settled)) = inbox.settle(id, answer, SettledBy::Person).await else {
            return Ok(());
        };
        let event = Event::DecisionSettled {
            session_id: self.session.clone(),
            decision: settled.clone(),
        };
        if let Some(parking) = &self.parking {
            parking.deliver(settled.clone());
        }
        if let Some(seat) = &self.plan_b {
            seat.plan.deliver(settled);
        }
        self.events.send(event).await.map_err(|_| Closed)
    }

    /// Shrinks the worktree pool, then says how many places it purged.
    async fn clean_worktrees(&self) -> Result<(), Closed> {
        let count = match &self.worktrees {
            Some(pool) => pool.clean().await,
            None => 0,
        };
        let cleaned = Event::WorktreesCleaned {
            session_id: self.session.clone(),
            count,
        };
        self.events.send(cleaned).await.map_err(|_| Closed)
    }

    /// Lists the commands of the session.
    async fn commands(&self, error: Option<String>) -> Result<(), Closed> {
        let entries = self.catalog.as_ref().map_or_else(Vec::new, |c| c.entries());
        let listed = Event::Commands {
            session_id: self.session.clone(),
            entries,
            error,
        };
        self.events.send(listed).await.map_err(|_| Closed)
    }

    /// Says the title of the session.
    async fn title(&self) -> Result<(), Closed> {
        let title = self.recall.as_ref().and_then(|r| r.title(&self.session.0));
        let named = Event::Title {
            session_id: self.session.clone(),
            title,
        };
        self.events.send(named).await.map_err(|_| Closed)
    }

    /// Lists the prompts typed before.
    async fn history(&self, everywhere: bool) -> Result<(), Closed> {
        let prompts = self
            .recall
            .as_ref()
            .map_or_else(Vec::new, |r| r.prompts(everywhere));
        let listed = Event::History {
            session_id: self.session.clone(),
            prompts,
        };
        self.events.send(listed).await.map_err(|_| Closed)
    }

    /// Writes the report of the recent sessions, then says where.
    async fn insights(&self, days: u32) -> Result<(), Closed> {
        let (path, error) = match &self.insights {
            Some(report) => match report.write(days).await {
                Ok(path) => (path, None),
                Err(message) => (None, Some(message)),
            },
            None => (None, Some("the journal is not available".to_owned())),
        };
        let written = Event::Insights {
            session_id: self.session.clone(),
            path,
            error,
        };
        self.events.send(written).await.map_err(|_| Closed)
    }

    /// Applies `gesture` to the graph of the mission, then says how it stands.
    async fn mission(&self, gesture: Option<(Option<i64>, Gesture)>) -> Result<(), Closed> {
        let Some(board) = &self.missions else {
            return Ok(());
        };
        let error = match gesture {
            Some((node, gesture)) => board.apply(node, gesture).await.err(),
            None => None,
        };
        let (nodes, viewed) = match board.view().await {
            Ok(nodes) => (nodes, None),
            Err(message) => (Vec::new(), Some(message)),
        };
        let event = Event::MissionView {
            session_id: self.session.clone(),
            nodes,
            error: error.or(viewed),
        };
        self.events.send(event).await.map_err(|_| Closed)
    }

    /// Stops every task of the tree that runs in the background, and says how many ran.
    /// Answers [`Command::AgentView`] from the journal.
    async fn agent_view(&self, id: String) -> Result<(), Closed> {
        let running = self.background.as_ref().is_some_and(|b| b.runs(&id));
        let history = match &self.journal {
            Some(journal) => journal.read_history(&SessionId(id.clone())).await,
            None => Ok(None),
        };
        let event = match history {
            Ok(history) => Event::AgentTranscript {
                session_id: self.session.clone(),
                id,
                lines: history
                    .map(|(messages, _)| agent_lines(&messages))
                    .unwrap_or_default(),
                running,
            },
            Err(message) => Event::Error {
                session_id: self.session.clone(),
                kind: ErrorKind::Server,
                message,
            },
        };
        self.events.send(event).await.map_err(|_| Closed)
    }

    /// Answers [`Command::AgentWrite`].
    async fn agent_write(&self, id: String, text: String) -> Result<(), Closed> {
        let sent = match &self.background {
            Some(background) => background.write_to_agent(&self.session.0, &id, &text).await,
            None => Err("This session starts no subagents.".to_owned()),
        };
        let written = Event::AgentWritten {
            session_id: self.session.clone(),
            id,
            error: sent.err(),
        };
        self.events.send(written).await.map_err(|_| Closed)
    }

    /// Answers [`Command::AgentStop`].
    async fn agent_stop(&self, id: &str) -> Result<(), Closed> {
        let stopped = self
            .background
            .as_ref()
            .and_then(|background| background.stop_agent(id))
            .is_some_and(|result| result.is_ok());
        let event = Event::BackgroundStopped {
            session_id: self.session.clone(),
            count: usize::from(stopped),
        };
        self.events.send(event).await.map_err(|_| Closed)
    }

    async fn stop_background(&self) -> Result<(), Closed> {
        let count = self
            .background
            .as_ref()
            .map_or(0, |background| background.stop_all());
        let stopped = Event::BackgroundStopped {
            session_id: self.session.clone(),
            count,
        };
        self.events.send(stopped).await.map_err(|_| Closed)
    }
}

/// The lines a subagent's journaled messages read as: what it was asked, what it said, the calls
/// it made and what they returned, cut to a line each for the calls and results.
pub fn agent_lines(messages: &[crate::history::JournaledMessage]) -> Vec<AgentLine> {
    let cut = |text: &str| {
        text.lines()
            .next()
            .unwrap_or("")
            .chars()
            .take(200)
            .collect()
    };
    let mut lines = Vec::new();
    for journaled in messages {
        let Ok(message) = serde_json::from_str::<Message>(&journaled.json) else {
            continue;
        };
        let role = if message.role == Role::Assistant {
            "assistant"
        } else {
            "user"
        };
        for block in &message.content {
            let (role, text) = match block {
                ContentBlock::Text { text, .. } => (role, text.clone()),
                ContentBlock::ToolUse { name, input, .. } => {
                    ("tool", cut(&format!("{name} {input}")))
                }
                ContentBlock::ToolResult { content, .. } => ("tool", cut(&content.text())),
                _ => continue,
            };
            lines.push(AgentLine {
                role: role.to_owned(),
                text,
            });
        }
    }
    lines
}

/// Runs `work` until it ends, or until an `Interrupt` cancels it (`None`): dropping it cancels
/// what it runs. What else arrives meanwhile is queued; the answers to permission questions go
/// to the `desk`.
///
/// `work` (a turn, a compaction, a hook) waits on the heap for as long as it runs: inline, the
/// largest of them would set the size of the session's task, which an idle session holds too.
fn until_interrupted<'a, T>(
    work: impl Future<Output = T> + 'a,
    commands: &'a mut mpsc::Receiver<Command>,
    queued: &'a mut VecDeque<Queued>,
    commands_open: &'a mut bool,
    routes: &'a Routes,
) -> impl Future<Output = Option<T>> + 'a {
    let mut work = Box::pin(work);
    async move {
        loop {
            tokio::select! {
                outcome = &mut work => break Some(outcome),
                command = commands.recv(), if *commands_open => match command {
                    Some(Command::Interrupt) => break None,
                    // The turn that runs is the one of the chapter: it stops, and the full history
                    // answers in its place, before whatever else is queued.
                    Some(Command::Full) => {
                        queued.push_front(Queued::Full { cut: true });
                        break None;
                    }
                    Some(command) => {
                        let now = matches!(command, Command::Enqueue { now: true, .. });
                        match Queued::taking(command, routes).await {
                            Ok(next) => queued.extend(next),
                            Err(Closed) => *commands_open = false,
                        }
                        // Sent now: the turn stops and the queue opens the next one.
                        if now {
                            break None;
                        }
                    }
                    None => *commands_open = false,
                },
            }
        }
    }
}

/// The next command, or the wake of an `asyncRewake` hook, whichever comes first: the wake cuts
/// the work of the wait short as a prompt does.
/// Also ends on a report of a monitor, for a session that takes them between turns: `Ok` tells a
/// wake of hooks from one of the background.
async fn idle_or_woken(
    session: &mut Session,
    commands: &mut mpsc::Receiver<Command>,
) -> Result<Waited, Reported> {
    let hooks = session.hooks.woken();
    // Past the cap, what the monitors say waits for the next prompt.
    let background = session
        .tools
        .background()
        .filter(|_| session.depth == 0 && session.reported < REPORTED_TURNS)
        .cloned();
    let id = session.id.0.clone();
    let reported = std::sync::atomic::AtomicBool::new(false);
    let woken = async {
        let reports = async {
            match &background {
                Some(background) => background.posted(&id).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            () = hooks => {}
            () = reports => reported.store(true, std::sync::atomic::Ordering::Relaxed),
        }
    };
    tokio::pin!(woken);
    let waited = session.idle(commands, woken).await;
    match (&waited, reported.load(std::sync::atomic::Ordering::Relaxed)) {
        (Waited::Woken, true) => Err(Reported),
        _ => Ok(waited),
    }
}

/// A monitor reported to a session between its turns.
struct Reported;

/// [`idle_or_woken`], the session not at work meanwhile.
async fn rest(
    session: &mut Session,
    commands: &mut mpsc::Receiver<Command>,
    working: &mut Option<Working>,
) -> Result<Waited, Reported> {
    drop(working.take());
    let waited = idle_or_woken(session, commands).await;
    *working = session.tools.background().map(Background::working);
    waited
}

async fn run_session(
    mut session: Session,
    commands: mpsc::Receiver<Command>,
    routes: Routes,
    start: Option<Opening>,
    checkout: Option<CheckoutWatch>,
) {
    drive_session(&mut session, commands, routes, start, checkout).await;
    session.conclude_postmortem().await;
}

async fn drive_session(
    session: &mut Session,
    mut commands: mpsc::Receiver<Command>,
    routes: Routes,
    start: Option<Opening>,
    checkout: Option<CheckoutWatch>,
) {
    if let Some(checkout) = &checkout {
        checkout.refresh();
    }
    let mut queued = VecDeque::new();
    let mut commands_open = true;
    let prompts = routes.prompts.clone();
    // At work but while it waits for a prompt: the background reaped under memory pressure only
    // once every session of the tree has been idle long enough.
    let mut working = session.tools.background().map(Background::working);
    // Before the first prompt, which waits in the queue; an interrupt cancels the hooks.
    if let Some(start) = start {
        let model = session.model.clone();
        let hooks = &mut session.hooks;
        let opened = async move {
            match start {
                Opening::Start(start) => hooks.session_start(start, &model).await,
                Opening::Switched(switch) => {
                    hooks.post_model_switch(&switch).await;
                    None
                }
            }
        };
        let initial = until_interrupted(
            opened,
            &mut commands,
            &mut queued,
            &mut commands_open,
            &routes,
        )
        .await;
        // A hook's `initialUserMessage` opens the session, before the prompts already queued.
        if let Some(Some(text)) = initial {
            queued.push_front(Queued::Prompt(Prompt::Sent(text, Vec::new())));
        }
    }
    loop {
        let next = match queued.pop_front() {
            Some(next) => next,
            None if !commands_open => return,
            None => {
                session.show_asides();
                match rest(session, &mut commands, &mut working).await {
                    Err(Reported) => Queued::Reported,
                    Ok(Waited::Woken) => Queued::Woken,
                    Ok(Waited::Command(None)) => return,
                    Ok(Waited::Command(Some(command))) => match command {
                        Command::Interrupt => continue,
                        command => match Queued::taking(command, &routes).await {
                            Ok(Some(next)) => next,
                            Ok(None) => continue,
                            Err(Closed) => return,
                        },
                    },
                }
            }
        };

        // Dropping a turn cancels what it runs: the model call, the tools, the subagents in the
        // foreground and the commands they started.
        // A turn ends the way it ends (answered, failed, interrupted): the wait starts after it.
        let mut turn = false;
        let outcome = match next {
            Queued::Prompt(prompt) => {
                let (text, images) = match prompt.take(&prompts).await {
                    Ok(Some(prompt)) => prompt,
                    Ok(None) => continue,
                    Err(Closed) => return,
                };
                routes.snapshots.begin_turn();
                match session.check_images(&images) {
                    Err(message) => Some(Ok(session.error(ErrorKind::InvalidRequest, message))),
                    Ok(()) => {
                        // An interrupt cancels a slow hook, and the prompt with it.
                        let checked = until_interrupted(
                            session.hooks.user_prompt_submit(&text),
                            &mut commands,
                            &mut queued,
                            &mut commands_open,
                            &routes,
                        )
                        .await;
                        if session.tell_hook_notices().await.is_err() {
                            return;
                        }
                        match checked {
                            None => None,
                            Some(Err((message, stop))) => Some(Ok(Event::PromptStopped {
                                session_id: session.id.clone(),
                                message,
                                stop,
                            })),
                            Some(Ok(())) => {
                                if session.on_prompt().await.is_err() {
                                    return;
                                }
                                turn = true;
                                session.reported = 0;
                                session.record_prompt(text, images).await;
                                until_interrupted(
                                    session.run_turn(),
                                    &mut commands,
                                    &mut queued,
                                    &mut commands_open,
                                    &routes,
                                )
                                .await
                            }
                        }
                    }
                }
            }
            Queued::Woken => {
                // A hook that keeps waking the session with nobody prompting is let be.
                if let Err(warning) = session.hooks.woke() {
                    let event = Event::HookWarning {
                        session_id: session.id.clone(),
                        message: warning,
                    };
                    if session.emit(event).await.is_err() {
                        return;
                    }
                    continue;
                }
                if session.on_prompt().await.is_err() {
                    return;
                }
                turn = true;
                session.woken().await;
                until_interrupted(
                    session.run_turn(),
                    &mut commands,
                    &mut queued,
                    &mut commands_open,
                    &routes,
                )
                .await
            }
            Queued::Reported => {
                if session.on_prompt().await.is_err() {
                    return;
                }
                match session.reports().await {
                    Err(Closed) => return,
                    Ok(false) => continue,
                    Ok(true) => {}
                }
                session.reported += 1;
                turn = true;
                until_interrupted(
                    session.run_turn(),
                    &mut commands,
                    &mut queued,
                    &mut commands_open,
                    &routes,
                )
                .await
            }
            Queued::Compact(instructions) => {
                session.relay_invalidated();
                until_interrupted(
                    session.compact(CompactTrigger::Manual, instructions, None),
                    &mut commands,
                    &mut queued,
                    &mut commands_open,
                    &routes,
                )
                .await
            }
            Queued::Context => Some(Ok(session.context_event())),
            Queued::Undo => Some(Ok(routes.snapshots.undo().await)),
            Queued::Redo => Some(Ok(routes.snapshots.redo().await)),
            Queued::Rewind {
                back,
                conversation,
                code_since,
            } => {
                let (code, head_moved) = match code_since {
                    Some(since) => {
                        let (code, moved) = routes.snapshots.restore_since(since).await;
                        (Some(code), moved)
                    }
                    None => (None, None),
                };
                let conversation = match conversation {
                    true => {
                        session.step_judged(StepEnd::Rewound).await;
                        session.relay_invalidated();
                        session.rewind(back).await.map(Some)
                    }
                    false => Ok(None),
                };
                Some(Ok(Event::Rewound {
                    session_id: session.id.clone(),
                    conversation,
                    code,
                    head_moved,
                }))
            }
            // The turn goes on where it was cut: its snapshot stays the one it took.
            Queued::Resume => {
                if session.on_prompt().await.is_err() {
                    return;
                }
                turn = true;
                session.reported = 0;
                session
                    .record_prompt(interruption::RESUME.to_owned(), Vec::new())
                    .await;
                until_interrupted(
                    session.run_turn(),
                    &mut commands,
                    &mut queued,
                    &mut commands_open,
                    &routes,
                )
                .await
            }
            Queued::Deferred(id, answered) => {
                if session.on_prompt().await.is_err() {
                    return;
                }
                turn = true;
                session.reported = 0;
                until_interrupted(
                    session.run_deferred(&id, answered),
                    &mut commands,
                    &mut queued,
                    &mut commands_open,
                    &routes,
                )
                .await
            }
            Queued::Fork(skill, waited) => {
                if waited {
                    let delivered = Event::Delivered {
                        session_id: session.id.clone(),
                        text: skill.typed.clone(),
                        delivery: Delivery::Turn,
                    };
                    if session.emit(delivered).await.is_err() {
                        return;
                    }
                }
                routes.snapshots.begin_turn();
                // As for a prompt, an interrupt cancels a slow hook, and the command with it.
                let checked = until_interrupted(
                    session.hooks.user_prompt_submit(&skill.typed),
                    &mut commands,
                    &mut queued,
                    &mut commands_open,
                    &routes,
                )
                .await;
                match checked {
                    None => None,
                    Some(Err((message, stop))) => Some(Ok(Event::PromptStopped {
                        session_id: session.id.clone(),
                        message,
                        stop,
                    })),
                    Some(Ok(())) => {
                        if session.on_prompt().await.is_err() {
                            return;
                        }
                        turn = true;
                        session.reported = 0;
                        session.record_prompt(skill.typed.clone(), Vec::new()).await;
                        until_interrupted(
                            session.run_forked(skill),
                            &mut commands,
                            &mut queued,
                            &mut commands_open,
                            &routes,
                        )
                        .await
                    }
                }
            }
            Queued::Subtask(task) => Some(Ok(session.subtask(task).await)),
            Queued::Revert(path, hunk, snapshot) => {
                let (event, note) = routes.snapshots.revert(snapshot, path, hunk).await;
                if let Some(note) = note {
                    session.tell(note);
                }
                Some(Ok(event))
            }
            Queued::Autocompact(setting) => {
                session.set_autocompact(setting);
                Some(Ok(Event::ContextChanged {
                    session_id: session.id.clone(),
                    change: ContextChange::Autocompact {
                        setting,
                        quality: session.budget.window().quality(),
                    },
                }))
            }
            Queued::CompactPreview => Some(Ok(session.compact_preview())),
            Queued::Pin(text) => {
                session.relay_invalidated();
                session.pin(text.clone()).await;
                Some(Ok(Event::ContextChanged {
                    session_id: session.id.clone(),
                    change: ContextChange::Pinned { text },
                }))
            }
            // The effort travels after the prefix: the summary of the wait still holds.
            Queued::Effort(effort) => {
                session.set_effort(effort).await;
                continue;
            }
            Queued::AutoEffort => {
                session.effort.automatic();
                continue;
            }
            // The fast tier has its own cache: the next call writes the prefix again.
            Queued::Fast(on) => {
                session.fast = on && session.provider.fast_mode(&session.model);
                let event = Event::FastModeChanged {
                    session_id: session.id.clone(),
                    on: session.fast,
                    loss: None,
                };
                if session.emit(event).await.is_err() {
                    return;
                }
                continue;
            }
            Queued::Full { cut } => match session.go_full().await {
                Err(Closed) => return,
                Ok(Some(error)) => Some(Ok(error)),
                Ok(None) => {
                    // A turn cut to be asked again keeps the snapshot it took.
                    if !cut {
                        routes.snapshots.begin_turn();
                    }
                    turn = true;
                    until_interrupted(
                        session.run_turn(),
                        &mut commands,
                        &mut queued,
                        &mut commands_open,
                        &routes,
                    )
                    .await
                }
            },
        };

        if turn {
            let end = match &outcome {
                Some(Ok(Event::TurnEnd { .. })) => StepEnd::Done,
                Some(Ok(_)) => StepEnd::Error,
                Some(Err(Closed)) => StepEnd::Cancelled,
                None => StepEnd::Interrupted,
            };
            session.step_ended(end).await;
            session.turn_ended();
            // The turn may have changed files, committed or switched branches.
            if let Some(checkout) = &checkout {
                checkout.refresh();
            }
        }
        let sent = match outcome {
            // The summary `/compact` asked for counts in what the tree spent.
            Some(Ok(event @ Event::Compacted { usage, .. })) => {
                let sent = session.emit(event).await.is_ok();
                session.spent(usage).await;
                sent
            }
            Some(Ok(event)) => {
                let parked = routes.parked_by(&event).await;
                let sent = session.emit(event).await.is_ok();
                match (sent, parked) {
                    (true, Some(parked)) => session.emit(parked).await.is_ok(),
                    _ => sent,
                }
            }
            Some(Err(Closed)) => false,
            // Nothing is truncated: the next request answers the calls that never finished, as a
            // resume of the journal would.
            None => {
                let interruption = match turn {
                    true => session.interruption(&routes.snapshots).await,
                    false => Interruption::default(),
                };
                session
                    .emit(Event::Interrupted {
                        session_id: session.id.clone(),
                        interruption,
                    })
                    .await
                    .is_ok()
            }
        };
        if !sent {
            return;
        }
        // After the event that closes the turn, ended or interrupted.
        let snapshot = match turn {
            true => routes.snapshots.turn_snapshot(),
            false => None,
        };
        if let Some(snapshot) = snapshot {
            let told = session
                .emit(Event::TurnSnapshot {
                    session_id: session.id.clone(),
                    snapshot,
                })
                .await;
            if told.is_err() {
                return;
            }
        }
    }
}

/// What an unattended session is told when it works with no todo list.
const NO_TODO: &str = "This session runs unattended: keep a todo list with the TodoWrite tool. Write the list of steps of the work and mark each one as it is done, then finish.";

impl Session {
    /// Reads the specs again when a deferred tool joined since they were read. They go after the
    /// cache breakpoint: the cached prefix does not change.
    fn refresh_specs(&mut self) {
        let version = self.tools.deferred_version();
        if version != self.specs_version {
            self.specs_version = version;
            self.specs = self.tools.shared_specs();
            self.budget.specs_changed();
            self.lift_preloaded();
        }
    }

    /// Lists up front the deferred tools the Router preloaded: after the cache breakpoint, like
    /// every change of the specs.
    fn lift_preloaded(&mut self) {
        let lifts = |spec: &ToolSpec| spec.defer_loading && self.preloaded.contains(&spec.name);
        if !self.specs.iter().any(lifts) {
            return;
        }
        let specs: Vec<ToolSpec> = self
            .specs
            .iter()
            .map(|spec| ToolSpec {
                defer_loading: spec.defer_loading && !lifts(spec),
                ..spec.clone()
            })
            .collect();
        self.specs = specs.into();
        self.budget.specs_changed();
    }

    /// The turn of a model that names an executor: the executor runs it, the conversation keeps
    /// its answer, and its usage and cost are the turn's.
    async fn run_delegated(&mut self) -> Result<Event, Closed> {
        let prompts = self.prompts.clone();
        let ran = self
            .delegation
            .turn(&self.id, &self.model, &self.events, &prompts)
            .await?;
        let (end, text) = match ran {
            Ok(ran) => ran,
            Err(line) => return Ok(self.error(ErrorKind::InvalidRequest, line)),
        };
        if let Some(message) = executor::answer(text) {
            self.record(message).await;
        }
        self.spent(end.usage).await;
        Ok(match end.error {
            Some(message) => self.error(ErrorKind::Server, message),
            None => Event::TurnEnd {
                session_id: self.id.clone(),
                stop_reason: end.stop_reason,
                usage: end.usage,
            },
        })
    }

    /// Runs provider calls and tools until the model stops asking for tools. Returns the event
    /// that closes the turn: `TurnEnd` or `Error`.
    pub(crate) async fn run_turn(&mut self) -> Result<Event, Closed> {
        let at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_secs());
        self.emit(Event::TurnStarted {
            session_id: self.id.clone(),
            at,
        })
        .await?;
        self.turn_results = 0;
        self.steps.begin(self.calls);
        self.route().await;
        if self.delegation.takes(&self.model) {
            return self.run_delegated().await;
        }
        if let Some(stagnation) = self.stagnation.as_mut() {
            stagnation.prompted();
        }
        let mut usage = Usage::default();
        // The model called tools since a `Stop` hook last sent it back.
        let mut tools_since_stop = false;
        // The budget of the tree is spent: this turn concludes, without tools.
        let mut concluding = false;
        loop {
            // What background hooks said since reaches the model with this call.
            for text in self.hooks.take_late() {
                self.notice(SystemNotice::text(text, ClearAt::Never)).await;
            }
            if self.max_turns.is_some_and(|max| self.calls >= max) {
                return Ok(self.error(ErrorKind::InvalidRequest, MAX_TURNS.into()));
            }
            // The summary a compaction asks for is billed to the turn that needed it.
            match self.make_room().await? {
                Ok(summary_usage) => {
                    self.spent(summary_usage).await;
                    usage = usage + summary_usage
                }
                Err(error) => return Ok(error),
            }
            let cost = self.cost.now();
            let warning = self
                .ticket
                .as_ref()
                .filter(|watch| {
                    TicketBudget::warns(&cost) && !watch.warned.swap(true, Ordering::Relaxed)
                })
                .map(|watch| {
                    (
                        watch.budget.warning(&cost),
                        watch.inbox.clone(),
                        watch.budget.parked(self.id.clone(), &cost),
                    )
                });
            if let Some((text, inbox, parked)) = warning {
                self.notice(SystemNotice::text(text, ClearAt::Never)).await;
                if let Some(inbox) = inbox {
                    let _ = inbox.park(parked).await;
                }
            }
            match cost.stage() {
                BudgetStage::Stop => {
                    return Ok(self.error(ErrorKind::InvalidRequest, cost.stopped()));
                }
                BudgetStage::Conclude if !concluding => {
                    concluding = true;
                    self.notice(SystemNotice::text(cost.conclusion(), ClearAt::Never))
                        .await;
                }
                _ => {}
            }
            self.calls += 1;
            self.refresh_specs();
            // The searches of the tree are used up: the tool leaves the request, and the model
            // learns why, once.
            let refusal = self
                .tools
                .background()
                .and_then(|background| background.search_refusal(&self.id.0));
            if let Some(refusal) = refusal {
                self.notice(SystemNotice::text(refusal, ClearAt::Never))
                    .await;
            }
            let started = Instant::now();
            // The provider's own compaction would skip `PreCompact` hooks: they keep the session's.
            let compaction = match self.hooks.hears_compaction() {
                true => Compaction::Off,
                false => self.budget.compaction(),
            };
            let mut request = self.request(self.history.request(), compaction);
            if let Some(model) = self.steering.model() {
                model.clone_into(&mut request.model);
            }
            if let Some(asides) = &self.asides {
                asides.saw(&request);
            }
            let sent = CachedTail {
                bytes: self.history.bytes(),
                long: request.long_turn,
            };
            let mut stream = self.provider.stream(request);
            let mut done = None;
            while let Some(item) = stream.next().await {
                if item.as_ref().is_ok_and(StreamEvent::answers) {
                    self.began();
                }
                match item {
                    Ok(StreamEvent::TextDelta { text }) => {
                        self.emit(Event::TextDelta {
                            session_id: self.id.clone(),
                            text,
                        })
                        .await?
                    }
                    Ok(StreamEvent::ThinkingDelta { text }) => {
                        self.emit(Event::ThinkingDelta {
                            session_id: self.id.clone(),
                            text,
                        })
                        .await?
                    }
                    Ok(StreamEvent::AccountSwitch(switch)) => self.switched(switch).await?,
                    Ok(StreamEvent::ModelFallback(fallback)) => self.fell_back(fallback).await?,
                    Ok(StreamEvent::CacheMiss(miss)) => self.cache.diagnosed(miss),
                    Ok(StreamEvent::Declined { feature }) => self.declined(feature),
                    Ok(StreamEvent::Quota(quota)) => {
                        let occupation = Occupation {
                            five_hour: quota.five_hour.as_ref().map_or(0.0, |w| w.utilization),
                            seven_day: quota.seven_day.as_ref().map_or(0.0, |w| w.utilization),
                        };
                        self.wrap = Wrap::of(occupation.five_hour.max(occupation.seven_day));
                        self.pacer.winding(self.wrap);
                        self.occupation = Some(occupation);
                        let now = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map_or(0, |since| since.as_secs());
                        self.emit(Event::Quota {
                            session_id: self.id.clone(),
                            windows: WindowPace::of(&quota, now),
                            quota,
                        })
                        .await?
                    }
                    Ok(StreamEvent::Started { usage }) => {
                        self.emit(Event::MessageStart {
                            session_id: self.id.clone(),
                            usage,
                        })
                        .await?
                    }
                    Ok(StreamEvent::BlockDone { block }) => {
                        self.emit(Event::BlockDone {
                            session_id: self.id.clone(),
                            block,
                        })
                        .await?
                    }
                    Ok(StreamEvent::MessageDone {
                        message,
                        usage,
                        stop_reason,
                    }) => done = Some((message, usage, stop_reason)),
                    Err(err) => {
                        self.lose_fast(err.kind).await?;
                        let history = &self.history;
                        self.hooks
                            .stop_failure(err.kind, &err.message, || history.last_text())
                            .await;
                        return Ok(self.error(err.kind, err.message));
                    }
                }
            }
            let Some((message, call_usage, stop_reason)) = done else {
                let incomplete = "the provider stream ended before the message was complete";
                let history = &self.history;
                self.hooks
                    .stop_failure(ErrorKind::Network, incomplete, || history.last_text())
                    .await;
                return Ok(self.error(ErrorKind::Network, incomplete.into()));
            };
            let api_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            usage = usage + call_usage;

            let tool_uses = message
                .content
                .iter()
                .filter_map(|block| match block {
                    ContentBlock::ToolUse { id, name, input } => {
                        Some((Arc::<str>::from(id.as_str()), name.clone(), input.clone()))
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            let compaction = message
                .content
                .iter()
                .filter(|block| block.is_compaction())
                .cloned()
                .collect::<Vec<_>>();
            let summarized = message
                .content
                .iter()
                .any(|block| matches!(block, ContentBlock::Compaction { content: Some(_) }));
            self.record(message.clone()).await;
            // The API ignores the system messages before its summary: the requests carry the
            // effort in force from now on.
            if summarized {
                self.effort.summarized();
            }
            self.budget.observe(&call_usage, self.history.bytes(), sent);
            if let Some(background) = self.tools.background() {
                background.spend_searches(call_usage.web_search_requests);
            }
            self.cache_call(&call_usage).await?;
            self.emit(Event::AssistantMessage {
                session_id: self.id.clone(),
                message,
                usage: call_usage,
                stop_reason: stop_reason.clone(),
                api_ms,
                effort: self.effort.in_force(),
            })
            .await?;
            self.spent(call_usage).await;
            // The provider compacted the conversation on its own side, within this call.
            if !compaction.is_empty() {
                let event = self.adopt_compaction(compaction).await?;
                self.emit(event).await?;
                // Its summary is items nobody can read.
                self.hooks.post_compact("auto", String::new).await;
                let model = self.model.clone();
                self.hooks
                    .session_start(crate::hooked::SessionStart::Compact, &model)
                    .await;
            }
            // A server tool (web search) that ran long: the API gives the turn back, and sending
            // the history as it is, assistant message last, resumes it.
            if stop_reason == StopReason::PauseTurn && tool_uses.is_empty() {
                continue;
            }
            // The concluding turn runs no tool: each call is answered unrun, and the turn ends.
            if concluding && !tool_uses.is_empty() {
                let content = tool_uses
                    .iter()
                    .map(|(id, _, _)| ContentBlock::ToolResult {
                        tool_use_id: id.to_string(),
                        content: NOT_RUN.into(),
                        is_error: true,
                    })
                    .collect();
                self.record(Message {
                    role: Role::User,
                    content,
                })
                .await;
                return Ok(Event::TurnEnd {
                    session_id: self.id.clone(),
                    stop_reason: StopReason::EndTurn,
                    usage,
                });
            }
            if stop_reason != StopReason::ToolUse || tool_uses.is_empty() {
                // What the user sent while the text streamed carries the turn on.
                let steered = match stop_reason {
                    StopReason::EndTurn => self.prompts.steer().await?,
                    _ => Vec::new(),
                };
                if !steered.is_empty() {
                    self.record(Message {
                        role: Role::User,
                        content: steered,
                    })
                    .await;
                    continue;
                }
                match self
                    .end_turn(stop_reason, usage, &mut tools_since_stop)
                    .await?
                {
                    Some(end) => return Ok(end),
                    None => continue,
                }
            }

            tools_since_stop = true;
            let batch = self.hooks.lists_batches().then(|| tool_uses.clone());
            // A call that answers in place of the model (`StructuredOutput`) ends the turn once
            // it succeeds, if every other call of the message succeeded too.
            let ending = match self.tools.ends_turn_any() {
                true => tool_uses
                    .iter()
                    .filter(|(_, name, _)| {
                        self.tools.get(name).is_some_and(|tool| tool.ends_turn())
                    })
                    .map(|(id, _, _)| id.clone())
                    .collect::<Vec<_>>(),
                false => Vec::new(),
            };
            if let Some(reminders) = self.reminders.as_mut() {
                for (id, name, input) in &tool_uses {
                    reminders.called(id, name, input);
                }
            }
            if let Some(stagnation) = self.stagnation.as_mut() {
                for (id, name, input) in &tool_uses {
                    stagnation.called(id, name, input);
                }
            }
            // The plan of the session; a subagent's own stays its own.
            if self.depth == 0 {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |since| since.as_secs());
                for (_, name, input) in &tool_uses {
                    if let Some(plan) = crate::narrative::Plan::of(name, input) {
                        self.budget.task_boundary(plan.is_none());
                    }
                    if let Some(steps) = self.plan.called(name, input, now) {
                        self.emit(Event::Plan {
                            session_id: self.id.clone(),
                            steps,
                        })
                        .await?;
                    }
                }
                for (_, name, input) in &tool_uses {
                    if let Some(findings) = Findings::of(name, input) {
                        self.emit(Event::Findings {
                            session_id: self.id.clone(),
                            findings,
                        })
                        .await?;
                    }
                }
            }
            let made = tool_uses
                .iter()
                .map(|(_, name, input)| (name.to_string(), input.clone()))
                .collect::<Vec<_>>();
            let room = self.output_room();
            let effort_requests = tool_uses
                .iter()
                .filter_map(|(id, name, input)| {
                    EffortRequest::of(name, input).map(|request| (id.clone(), request))
                })
                .collect::<Vec<_>>();
            // The calls that may prove work done, matched with their results below.
            let provers = match self.depth {
                0 => tool_uses
                    .iter()
                    .filter(|(_, name, _)| *name == "Bash" || name.contains("screenshot"))
                    .cloned()
                    .collect::<Vec<_>>(),
                _ => Vec::new(),
            };
            let (mut results, tool_stop, deferred) = self.run_tools(tool_uses, room).await?;
            self.collect_proofs(&provers, &results).await?;
            for (id, request) in effort_requests {
                let answer = self.answer_effort(&request).await;
                for block in &mut results {
                    if let ContentBlock::ToolResult {
                        tool_use_id,
                        content,
                        is_error: false,
                    } = block
                        && **tool_use_id == *id
                    {
                        *content = ToolContent::Text(answer.clone());
                    }
                }
            }
            // A hook deferred a call: the turn ends with it unanswered, for `-p --resume`.
            if deferred {
                return Ok(Event::TurnEnd {
                    session_id: self.id.clone(),
                    stop_reason: StopReason::EndTurn,
                    usage,
                });
            }
            let asked_to_end = results.iter().any(|block| {
                matches!(block, ContentBlock::ToolResult { tool_use_id, is_error: false, .. }
                    if ending.iter().any(|id| **id == **tool_use_id))
            });
            let failed = results
                .iter()
                .any(|block| matches!(block, ContentBlock::ToolResult { is_error: true, .. }));
            if let Some(reminders) = self.reminders.as_mut() {
                reminders.answered(&results);
            }
            let stuck = self
                .stagnation
                .as_mut()
                .and_then(|stagnation| stagnation.answered(&results));
            // A hook of a call said `continue: false`: the turn ends once the results are kept.
            let mut stops = tool_stop.is_some();
            if let Some(reason) = tool_stop.filter(|reason| !reason.is_empty()) {
                results.push(ContentBlock::text(format!(
                    "Operation stopped by hook: {reason}"
                )));
            }
            if let Some(calls) = batch {
                let (reminders, stop) = self.hooks.post_tool_batch(&calls, &results).await;
                results.extend(text_blocks(reminders));
                stops |= stop;
            }
            self.tell_hook_notices().await?;
            // Background results that arrived meanwhile follow the tool results in the same message.
            let finished = match self.tools.background() {
                Some(background) => background.drain(&self.id.0),
                None => Vec::new(),
            };
            results.extend(self.notify(finished).await?);
            // A step marked completed with nothing to prove it: the model is asked, once.
            if let Some(reminder) = self.plan.reminder() {
                results.push(reminder_block(&reminder));
            }
            // What the user sent meanwhile steers the turn from here.
            results.extend(self.prompts.steer().await?);
            if asked_to_end && failed {
                results.push(ContentBlock::text(NOT_ENDED));
            }
            let answered = results
                .iter()
                .filter(|block| matches!(block, ContentBlock::ToolResult { .. }))
                .count();
            self.turn_results += u32::try_from(answered).unwrap_or(u32::MAX);
            self.record(Message {
                role: Role::User,
                content: results,
            })
            .await;
            // A `PostToolBatch` hook stopped the loop before the next model call.
            if stops {
                return Ok(Event::TurnEnd {
                    session_id: self.id.clone(),
                    stop_reason: StopReason::EndTurn,
                    usage,
                });
            }
            if self.reminders.is_some() && self.provider.capabilities(&self.model).system_messages {
                self.remind(Step::Results).await;
            }
            self.tell_wrap().await;
            if let Some(stuck) = stuck {
                self.replan(stuck).await?;
            }
            // A skill loaded by these calls asks for its effort from the next call on.
            self.steer();
            self.pace(made, failed);
            self.sync_effort().await;
            if asked_to_end
                && !failed
                && let Some(end) = self
                    .end_turn(stop_reason, usage, &mut tools_since_stop)
                    .await?
            {
                return Ok(end);
            }
        }
    }

    /// Shows the person what hook runs told them since, as warnings.
    async fn tell_hook_notices(&self) -> Result<(), Closed> {
        for message in self.hooks.take_notices() {
            self.emit(Event::HookWarning {
                session_id: self.id.clone(),
                message,
            })
            .await?;
        }
        Ok(())
    }

    /// Ends the turn, unless subagents running in the background still belong to it: the model
    /// then gets their results and answers again before the turn ends (`None`).
    async fn end_turn(
        &mut self,
        stop_reason: StopReason,
        usage: Usage,
        tools_since_stop: &mut bool,
    ) -> Result<Option<Event>, Closed> {
        self.tell_hook_notices().await?;
        let finished = match self.tools.background() {
            // A main session that takes reports between turns does not wait for its monitors.
            Some(background) => {
                let monitors = self.depth > 0 || !background.wakes_between_turns();
                background.wait(&self.id.0, monitors).await
            }
            None => Vec::new(),
        };
        if finished.is_empty() {
            // A `Stop` hook may send the model back to work, with what it says.
            let effort = self.effort.in_force();
            let verdict = self
                .hooks
                .stop(&self.history, effort, *tools_since_stop)
                .await;
            match verdict {
                StopVerdict::End => {
                    if self.todo_required && *tools_since_stop && self.plan.is_empty() {
                        self.todo_required = false;
                        *tools_since_stop = false;
                        self.record(Message {
                            role: Role::User,
                            content: vec![reminder_block(NO_TODO)],
                        })
                        .await;
                        return Ok(None);
                    }
                    if let Some(report) = self.cold_review(*tools_since_stop).await {
                        *tools_since_stop = false;
                        self.record(Message {
                            role: Role::User,
                            content: vec![reminder_block(&report)],
                        })
                        .await;
                        return Ok(None);
                    }
                }
                StopVerdict::Continue(feedback) => {
                    *tools_since_stop = false;
                    self.record(Message {
                        role: Role::User,
                        content: vec![reminder_block(&feedback)],
                    })
                    .await;
                    return Ok(None);
                }
                StopVerdict::Capped(warning) => {
                    self.emit(Event::HookWarning {
                        session_id: self.id.clone(),
                        message: warning,
                    })
                    .await?;
                }
            }
            return Ok(Some(Event::TurnEnd {
                session_id: self.id.clone(),
                stop_reason,
                usage,
            }));
        }
        let content = self.notify(finished).await?;
        self.record(Message {
            role: Role::User,
            content,
        })
        .await;
        Ok(None)
    }

    /// What the turn an interrupt just cut leaves behind: the files it changed, the results it
    /// kept, the calls it cut and the tasks that still run.
    async fn interruption(&self, snapshots: &Snapshots) -> Interruption {
        let background = self
            .tools
            .background()
            .map_or(0, |background| background.running(&self.id.0));
        Interruption::new(
            snapshots.turn_edits().await,
            self.turn_results,
            self.history.pending(),
            u32::try_from(background).unwrap_or(u32::MAX),
        )
    }

    /// Whether the session can send `images`: the model reads them, each is a known format, valid
    /// and within the size limit.
    ///
    /// # Errors
    /// The message of the error that refuses the prompt.
    pub(crate) fn check_images(&self, images: &[ImageSource]) -> Result<(), String> {
        if images.is_empty() {
            return Ok(());
        }
        if !self.reads_images {
            return Err(format!(
                "the model {} does not read images: send the prompt without them, or switch to \
                 a model that does",
                self.model
            ));
        }
        images.iter().enumerate().try_for_each(|(at, image)| {
            image
                .check()
                .map_err(|reason| format!("image {} of the prompt: {reason}", at + 1))
        })
    }

    /// An `asyncRewake` hook woke the session: what the background hooks said opens the turn,
    /// as system reminders.
    /// Records what the background reported since the last turn, as the message a turn of its
    /// own answers. `Ok(false)` when there is nothing.
    pub(crate) async fn reports(&mut self) -> Result<bool, Closed> {
        let reports = match self.tools.background() {
            Some(background) => background.drain(&self.id.0),
            None => Vec::new(),
        };
        if reports.is_empty() {
            return Ok(false);
        }
        let content = self.notify(reports).await?;
        self.record(Message {
            role: Role::User,
            content,
        })
        .await;
        Ok(true)
    }

    pub(crate) async fn woken(&mut self) {
        let content = self
            .hooks
            .take_late()
            .iter()
            .map(|text| reminder_block(text))
            .collect::<Vec<_>>();
        if !content.is_empty() {
            self.record(Message {
                role: Role::User,
                content,
            })
            .await;
        }
    }

    /// Records the prompt of a turn: its images, then its text, in one user message. The first
    /// prompt of a new conversation follows the context message, which is written first, once;
    /// the history merges the two into one user message.
    pub(crate) async fn record_prompt(&mut self, text: String, images: Vec<ImageSource>) {
        // What the skills of the last turn asked for ends, and the skill the prompt invokes
        // asks for its own.
        self.steering.prompted(&self.id.0);
        self.steer();
        self.delegation.prompted(&text);
        // `ultrathink` typed in the prompt raises this turn to xhigh; the table, when no level
        // is chosen, gives the effort of its first call.
        let deeper = asks_deeper(&text);
        self.effort.deeper(deeper);
        let paced = self.pacer.prompted(&text);
        self.effort.paced(paced);
        // A resumed conversation comes back with the effort its journal ended on, and the
        // session starts from the one it is asked for.
        self.sync_effort().await;
        let opening = match self.history.is_empty() {
            true => self
                .context
                .iter()
                .cloned()
                .chain(self.environment.iter().map(|text| text.to_string()))
                .chain(self.role.iter().map(|text| text.to_string()))
                .map(ContentBlock::text)
                .collect::<Vec<_>>(),
            false => Vec::new(),
        };
        if !opening.is_empty() {
            self.record(Message {
                role: Role::User,
                content: opening,
            })
            .await;
            // The project context is the frozen head; the environment follows it, unfrozen.
            self.frozen_head = self.context.is_some();
            self.budget
                .frozen(self.context.as_ref().map_or(0, |text| text.len() as u64));
        }
        self.prompt_text.clone_from(&text);
        let reminder = self
            .reminders
            .as_mut()
            .and_then(|reminders| reminders.after(Step::Prompt(&text)));
        let content = images
            .into_iter()
            .map(|source| ContentBlock::Image { source })
            .chain(std::iter::once(ContentBlock::text(text)))
            .collect();
        self.record(Message {
            role: Role::User,
            content,
        })
        .await;
        if let Some(text) = reminder {
            self.notice(SystemNotice::text(text, ClearAt::Never)).await;
        }
        // Claude Code's `ultrathink_effort` message: the word raised this turn only.
        if deeper {
            self.notice(SystemNotice::text(
                String::from(
                    "The user has requested reasoning effort level: high. Apply this to the current turn.",
                ),
                ClearAt::Never,
            ))
            .await;
        }
        // What hooks say goes after the prompt: a system message where the provider takes one,
        // a system reminder where it does not.
        for context in self.hooks.take_pending() {
            self.notice(SystemNotice::text(context, ClearAt::Never))
                .await;
        }
        // The history is not rewritten when the person changes files: the model learns it here.
        for note in std::mem::take(&mut self.told) {
            self.notice(SystemNotice::text(note, ClearAt::Never)).await;
        }
    }

    /// Goes on from `history`, which opens with the context message when it has one.
    pub(crate) fn adopt(&mut self, history: History) {
        self.history = history;
        self.frozen_head = self.history.opens_with_context();
        self.budget.frozen(self.history.frozen_bytes());
    }

    /// Records the first message of a fork, after the history it inherits: its directive.
    pub(crate) async fn record_directive(&mut self, content: Vec<ContentBlock>) {
        self.steering.prompted(&self.id.0);
        self.steer();
        self.sync_effort().await;
        self.record(Message {
            role: Role::User,
            content,
        })
        .await;
        for context in self.hooks.take_pending() {
            self.notice(SystemNotice::text(context, ClearAt::Never))
                .await;
        }
    }

    /// The model learns `note` with the next prompt: a change the host made to the files.
    pub(crate) fn tell(&mut self, note: String) {
        self.told.push(note);
    }

    /// The table gives the effort of the next call, after calls `made` of which one `failed` or
    /// none. Within a turn it changes only where a message of the conversation can tell the
    /// model: elsewhere the requests would carry it and their prefix would change.
    fn pace(&mut self, made: Vec<(String, serde_json::Value)>, failed: bool) {
        let paced = self.pacer.stepped(made, failed);
        if self.effort.is_automatic()
            && !self.fast
            && (self.provider.effort_notice(&self.model, paced).is_some()
                || self.provider.effort_update(&self.model, paced).is_some())
        {
            self.effort.paced(paced);
        }
    }

    /// Reads what the skills of the turn ask for: their effort is due from the next call on.
    fn steer(&mut self) {
        if let Some(effort) = self.steering.read(&self.id.0, &self.model) {
            self.effort.for_turn(effort);
        }
    }

    /// The windows rose to a wrap-up the model was not told of: it is told once, after the
    /// results of the step, to finish, commit and write where the work stands.
    async fn tell_wrap(&mut self) {
        if self.wrap <= self.wrap_told {
            return;
        }
        if let Some(text) = self.wrap.notice()
            && self
                .notice(SystemNotice::text(text.to_owned(), ClearAt::Never))
                .await
        {
            self.wrap_told = self.wrap;
        }
    }

    /// Tells the model what the host has to say after `step`, if anything, after the message
    /// the step recorded.
    async fn remind(&mut self, step: Step<'_>) {
        let reminder = self
            .reminders
            .as_mut()
            .and_then(|reminders| reminders.after(step));
        if let Some(text) = reminder {
            self.notice(SystemNotice::text(text, ClearAt::Never)).await;
        }
    }

    /// The session is stuck: the journal keeps it, the host is told, and the model is asked to
    /// rewrite its plan in a system message cleared after one step. A model that takes no system
    /// message in the conversation is not told, so that nothing is stuck to a `tool_result`.
    async fn replan(&mut self, stuck: Stuck) -> Result<(), Closed> {
        let rung = self
            .escalation
            .as_mut()
            .and_then(|escalation| escalation.climb(&stuck));
        if rung.is_none_or(|rung| rung == Rung::Effort) {
            let raised = self.pacer.stuck();
            if self.effort.is_automatic()
                && !self.fast
                && (self.provider.effort_notice(&self.model, raised).is_some()
                    || self.provider.effort_update(&self.model, raised).is_some())
            {
                self.effort.paced(raised);
            }
        }
        if let Some(journal) = &self.journal {
            journal.stagnation(&self.id, &stuck).await;
            if let (Some(rung), Some(escalation)) = (rung, &self.escalation) {
                let decision = RouteDecision {
                    chosen: RouteCell {
                        step: self.steps.next_kind(),
                        model: self.model.clone(),
                        effort: None,
                    },
                    calculation: escalation.calculation(rung, &stuck),
                };
                journal.route_decision(&self.id, &decision).await;
            }
        }
        let text = match (rung, &self.escalation) {
            (Some(Rung::Brief), Some(escalation)) => Some(escalation.delegation()),
            (Some(Rung::Handoff), Some(escalation)) => {
                escalation.hand_off(&self.id).await;
                Some(format!(
                    "{} The person was asked in the inbox whether to go on in a new session on \
                     the strong model. Finish what is safe and wait.",
                    stuck.reminder()
                ))
            }
            _ => Some(stuck.reminder()),
        };
        if let Some(text) = text
            && self.provider.capabilities(&self.model).system_messages
        {
            self.notice(SystemNotice::text(text, ClearAt::NextUserMessage))
                .await;
        }
        self.emit(Event::Stagnation {
            session_id: self.id.clone(),
            stuck,
        })
        .await
    }

    /// Adds `message` to the history, writes its bytes to the journal as they are and waits until
    /// the journal holds it.
    pub(crate) async fn record(&mut self, message: Message) {
        let shared = self.history.record(message);
        if let Some(journal) = &self.journal {
            journal.append(&self.id, &shared).await;
        }
    }

    /// The Router answers a `RequestEffort`: granted when it is on, the effort is above the one in
    /// force, the budget of the tree and the ticket is below 80 % and no window of the account is
    /// at 85 %. Granted or not, the journal keeps it with its calculation; the effort asked for
    /// is told by a system message from the next call, for the turn.
    async fn answer_effort(&mut self, request: &EffortRequest) -> String {
        let share = self.cost.now().share();
        let fullest = self
            .occupation
            .map(|occupation| occupation.five_hour.max(occupation.seven_day));
        let refusal = match request.level() {
            _ if self.router != RouterMode::On => Some("the Router is not on".to_owned()),
            None => Some("unknown level: use low, medium, high, xhigh or max".to_owned()),
            Some(level) if self.effort.in_force().is_some_and(|now| level <= now) => {
                Some("the effort in force is already that one or higher".to_owned())
            }
            _ if share.is_some_and(|share| share >= 0.8) => {
                Some("the budget leaves no room for more effort".to_owned())
            }
            _ if fullest.is_some_and(|fullest| fullest >= 0.85) => {
                Some("the usage windows of the account leave no room".to_owned())
            }
            Some(_) => None,
        };
        let granted = refusal.is_none();
        if let Some(journal) = &self.journal {
            let decision = RouteDecision {
                chosen: RouteCell {
                    step: self.steps.next_kind(),
                    model: self.model.clone(),
                    effort: request.level(),
                },
                calculation: serde_json::json!({
                    "request_effort": {
                        "level": request.level(),
                        "reason": request.reason(),
                        "granted": granted,
                        "refused_because": refusal,
                        "budget_share": share,
                        "window_fullest": fullest,
                    }
                }),
            };
            journal.route_decision(&self.id, &decision).await;
        }
        match (refusal, request.level()) {
            (None, Some(level)) => {
                self.effort.for_turn(Some(level));
                format!(
                    "Granted: working at {} from your next message.",
                    level.as_str()
                )
            }
            (reason, _) => format!("Refused: {}.", reason.unwrap_or_default()),
        }
    }

    /// `Command::Effort`. A conversation that has begun and whose model has an item for it takes
    /// the new effort as a message of its history, where the provider reads it, and the effort of
    /// the requests stays the one the conversation began with: the prefix does not change, and
    /// the cache entries behind it live on. Otherwise the requests carry the new effort.
    pub(crate) async fn set_effort(&mut self, effort: Effort) {
        self.effort.ask(effort);
        match self.provider.effort_update(&self.model, effort) {
            Some(update) if !self.history.is_empty() => {
                self.record(Message {
                    role: Role::User,
                    content: vec![update],
                })
                .await;
                self.effort.told();
            }
            _ => self.sync_effort().await,
        }
    }

    /// Brings the effort in force to the one asked for. A conversation that has begun and whose
    /// provider takes a system message for it ([`Provider::effort_notice`]) gets the message, and
    /// the requests keep their effort; otherwise the requests carry the new one.
    async fn sync_effort(&mut self) {
        let Some(wanted) = self.effort.due() else {
            return;
        };
        let notice = match self.history.is_empty() {
            true => None,
            false => self.provider.effort_notice(&self.model, wanted),
        };
        let told = match notice {
            Some(notice) => self.notice(notice).await,
            None => false,
        };
        match told {
            true => self.effort.told(),
            false => self.effort.carried(),
        }
    }

    /// Tells the model `notice` from now on, in the middle of the conversation: as a system
    /// message where the provider takes one, as a reminder in a user message where it does not.
    /// Returns whether the model was told: a notice with neither form goes. A system message
    /// that has something to say is taken only after a user turn (see `History`).
    pub(crate) async fn notice(&mut self, notice: SystemNotice) -> bool {
        if self.provider.capabilities(&self.model).system_messages {
            self.record(notice.message()).await;
            return true;
        }
        let Some(text) = notice.reminder() else {
            return false;
        };
        let text = format!("<system-reminder>\n{text}\n</system-reminder>");
        self.record(Message {
            role: Role::User,
            content: vec![ContentBlock::text(text)],
        })
        .await;
        true
    }

    /// Runs the calls of one message and returns their results, in the order of the calls.
    /// Consecutive calls of tools that allow it run at the same time; any other runs alone. The
    /// budget of each result is the share `room` leaves (see [`ToolOutputs::bound`]).
    /// The proofs the calls `provers` gave by their `results`, for the plan and the hosts.
    async fn collect_proofs(
        &mut self,
        provers: &[(Arc<str>, String, Value)],
        results: &[ContentBlock],
    ) -> Result<(), Closed> {
        for block in results {
            let ContentBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
            } = block
            else {
                continue;
            };
            let Some((_, name, input)) = provers.iter().find(|(id, _, _)| **id == **tool_use_id)
            else {
                continue;
            };
            if let Some(proof) = crate::proof::Proof::of(name, input, &content.text(), *is_error) {
                self.plan.proved(proof.clone());
                self.emit(Event::Proof {
                    session_id: self.id.clone(),
                    proof,
                })
                .await?;
            }
        }
        Ok(())
    }

    async fn run_tools(
        &self,
        calls: Vec<(Arc<str>, String, Value)>,
        mut room: OutputRoom,
    ) -> Result<(Vec<ContentBlock>, Option<String>, bool), Closed> {
        let mut results = Vec::with_capacity(calls.len());
        let mut stop: Option<String> = None;
        let mut held: Vec<(Arc<str>, String)> = Vec::new();
        let steered = Mutex::new(Vec::new());
        // A name off by case becomes the registered one: the budgets and the events know that.
        let mut calls = calls
            .into_iter()
            .map(|(id, name, input)| {
                let name = self.tools.canonical(&name).unwrap_or(name);
                (id, name, input)
            })
            .peekable();
        while let Some(first) = calls.next() {
            let mut group = vec![first];
            if self.concurrent(&group[0].1) {
                while let Some(next) = calls.next_if(|(_, name, _)| self.concurrent(name)) {
                    group.push(next);
                }
            }
            // Calls of one group that ask for the room of the context share it.
            let limits = group
                .iter()
                .map(|(_, name, input)| self.output_limit(name, input))
                .collect::<Vec<_>>();
            let large = limits
                .iter()
                .filter(|limit| **limit == OutputLimit::Context)
                .count();
            let shared = room.shared(large);
            for (id, name, input) in &group {
                self.emit(Event::ToolCall {
                    session_id: self.id.clone(),
                    id: id.to_string(),
                    name: name.clone(),
                    input: input.clone(),
                })
                .await?;
            }
            // What the user sent meanwhile leaves the queue as soon as a call of the group ends,
            // and follows the results of the message.
            let steered = &steered;
            let mut outcomes = stream::iter(group.into_iter().zip(limits))
                .map(|((id, name, input), limit)| async move {
                    let result = self.run_tool(&id, &name, input).await;
                    if let Ok(blocks) = self.prompts.steer().await {
                        steered
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .extend(blocks);
                    }
                    (id, name, limit, result)
                })
                .buffered(MAX_PARALLEL_TOOLS);
            while let Some((id, name, limit, mut reported)) = outcomes.next().await {
                if stop.is_none() {
                    stop = reported.stop().map(str::to_owned);
                }
                if reported.is_deferred() {
                    held.push((id, name));
                    continue;
                }
                let mut decided = reported.take_security();
                let edits = reported.take_edits();
                let result = reported.into_result();
                // One place for every tool, the MCP ones included: escape sequences and secrets
                // never reach the model's context, the journal nor the events, and no result goes
                // over its budget.
                let (content, is_error, refusal) = match result {
                    Ok(content) => (ansi::strip_content(content), false, None),
                    Err(failure) => {
                        let (content, refusal) = failure.into_parts();
                        (ansi::strip_content(content), true, refusal)
                    }
                };
                let (content, masked) = masking::mask_content(content);
                let call = || tmrw_tools::security::CallSeen::new(&name, &id);
                if let Some(refusal) = &refusal {
                    decided.push(SecurityEvent::Refused(
                        tmrw_tools::security::CallRefused::new(call(), refusal.clone()),
                    ));
                }
                if masked > 0 {
                    decided.push(SecurityEvent::Masked(
                        tmrw_tools::security::SecretsMasked::new(call(), masked),
                    ));
                }
                let content = self.outputs.bound(&name, content, shared.of(limit)).await;
                // What this group takes, the groups after it in the message do not have.
                room = room.spent(content.text_len() as u64);
                self.emit(Event::ToolResult {
                    session_id: self.id.clone(),
                    id: id.to_string(),
                    content: content.clone(),
                    is_error,
                    refusal,
                    masked,
                })
                .await?;
                if let Some(diff) = edits {
                    self.emit(Event::BashEditDiff {
                        session_id: self.id.clone(),
                        id: id.to_string(),
                        diff,
                    })
                    .await?;
                }
                for event in decided {
                    // The judge journals its own opinions, the ones it gives beside the person
                    // after the call as well.
                    if let (Some(journal), false) =
                        (&self.journal, matches!(event, SecurityEvent::Judge(_)))
                    {
                        journal.security(&self.id, &event).await;
                    }
                    self.emit(Event::Security {
                        session_id: self.id.clone(),
                        id: id.to_string(),
                        event,
                    })
                    .await?;
                }
                results.push(ContentBlock::ToolResult {
                    tool_use_id: id.to_string(),
                    content,
                    is_error,
                });
            }
        }
        results.extend(steered.into_inner().unwrap_or_else(PoisonError::into_inner));
        let deferred = !held.is_empty();
        for (id, name) in &held {
            self.defer(id, name, &results).await?;
        }
        Ok((results, stop, deferred))
    }

    /// Journals call `id` of tool `name`, which a hook deferred, with the `answered` results of
    /// the other calls of its message, and tells the host.
    async fn defer(
        &self,
        id: &Arc<str>,
        name: &str,
        answered: &[ContentBlock],
    ) -> Result<(), Closed> {
        let input = self
            .history
            .transcript()
            .last()
            .and_then(|message| {
                message
                    .message()
                    .content
                    .iter()
                    .find_map(|block| match block {
                        ContentBlock::ToolUse {
                            id: call, input, ..
                        } if **call == **id => Some(input.clone()),
                        _ => None,
                    })
            })
            .unwrap_or_default();
        let event = crate::SecurityEvent::Deferred(tmrw_tools::DeferredCall {
            tool_use_id: id.to_string(),
            tool_name: name.to_owned(),
            tool_input: input,
            hook_name: format!("PreToolUse:{name}"),
            answered: answered.to_vec(),
        });
        if let Some(journal) = &self.journal {
            journal.security(&self.id, &event).await;
        }
        self.emit(Event::Security {
            session_id: self.id.clone(),
            id: id.to_string(),
            event,
        })
        .await
    }

    /// Runs call `id`, which a hook deferred and the conversation left unanswered, then goes on
    /// with the turn. A call that is no longer the last one waiting ends the turn at once.
    pub(crate) async fn run_deferred(
        &mut self,
        id: &str,
        answered: Vec<ContentBlock>,
    ) -> Result<Event, Closed> {
        let call = self
            .history
            .pending()
            .contains(&id.to_owned())
            .then(|| self.history.transcript().last().cloned())
            .flatten()
            .and_then(|message| {
                message
                    .message()
                    .content
                    .iter()
                    .find_map(|block| match block {
                        ContentBlock::ToolUse {
                            id: call,
                            name,
                            input,
                        } if call == id => {
                            Some((Arc::<str>::from(id), name.clone(), input.clone()))
                        }
                        _ => None,
                    })
            });
        let Some(call) = call else {
            return Ok(Event::TurnEnd {
                session_id: self.id.clone(),
                stop_reason: StopReason::EndTurn,
                usage: Usage::default(),
            });
        };
        let room = self.output_room();
        let (results, _, deferred) = self.run_tools(vec![call], room).await?;
        if deferred {
            return Ok(Event::TurnEnd {
                session_id: self.id.clone(),
                stop_reason: StopReason::EndTurn,
                usage: Usage::default(),
            });
        }
        let order = self
            .history
            .transcript()
            .last()
            .map(|message| {
                message
                    .tool_call_ids()
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let mut results = answered.into_iter().chain(results).collect::<Vec<_>>();
        results.sort_by_key(|block| match block {
            ContentBlock::ToolResult { tool_use_id, .. } => order
                .iter()
                .position(|id| id == tool_use_id)
                .unwrap_or(usize::MAX),
            _ => usize::MAX,
        });
        self.record(Message {
            role: Role::User,
            content: results,
        })
        .await;
        self.run_turn().await
    }

    fn concurrent(&self, name: &str) -> bool {
        self.tools.get(name).is_some_and(|tool| tool.concurrent())
    }

    fn output_limit(&self, name: &str, input: &Value) -> OutputLimit {
        self.tools
            .get(name)
            .map_or(OutputLimit::Budget, |tool| tool.output_limit(input))
    }

    /// Tells the host about background subagents that ended, and returns the text blocks that tell
    /// the model.
    async fn notify(&self, finished: Vec<Finished>) -> Result<Vec<ContentBlock>, Closed> {
        let mut blocks = Vec::new();
        for item in finished {
            // A background command or a monitor tells its output: masked like a tool result.
            let (mut outcome, is_error) = match item.outcome.clone() {
                Ok(text) => (text, false),
                Err(error) => (error, true),
            };
            masking::mask(&mut outcome);
            self.emit(Event::BackgroundResult {
                session_id: self.id.clone(),
                id: item.id.clone(),
                content: outcome.into(),
                is_error,
            })
            .await?;
            let mut text = item.notification().to_owned();
            masking::mask(&mut text);
            blocks.push(ContentBlock::text(text));
        }
        Ok(blocks)
    }

    async fn run_tool(&self, id: &Arc<str>, name: &str, input: Value) -> tmrw_tools::Reported {
        let Some(tool) = self.tools.get(name) else {
            return tmrw_tools::Reported::new(Err(Failure::error(self.tools.missing(name))));
        };
        if name == "Bash"
            && !self.wrap.allows_background()
            && input.get("run_in_background") == Some(&Value::Bool(true))
        {
            return tmrw_tools::Reported::new(Err(Failure::error(
                "The usage windows of the account are nearly full: no command runs in the background, run it in the foreground or wrap up."
                    .to_owned(),
            )));
        }
        let caller = Caller {
            session: self.caller.0.clone(),
            model: self.caller.1.clone(),
            depth: self.depth,
            call: id.clone(),
            prompt_id: self.hooks.prompt_id().cloned(),
            effort: self.effort.in_force(),
            agent_type: self.hooks.agent_type().map(Arc::from),
        };
        let fork = ForkBase::asked(name, &input).then(|| ForkBase::of(self));
        let progress: tmrw_tools::ProgressSink = {
            let (events, session_id, id) = (self.events.clone(), self.id.clone(), id.to_string());
            Arc::new(move |mut lines: Vec<String>| {
                for line in &mut lines {
                    masking::mask(line);
                }
                // A screen that lags loses a tail, never the turn.
                let _ = events.try_send(Event::ToolProgress {
                    session_id: session_id.clone(),
                    id: id.clone(),
                    lines,
                });
            })
        };
        let call = PROGRESS.scope(progress, CALLER.scope(caller, tool.call_reported(input)));
        let call = async {
            match fork {
                Some(base) => base.around(call).await,
                None => call.await,
            }
        };
        let call = async {
            match &self.approver {
                Some(approver) => APPROVER.scope(approver.clone(), call).await,
                None => call.await,
            }
        };
        match self.outputs.shelf() {
            Some(shelf) => SHELF.scope(shelf.clone(), call).await,
            None => call.await,
        }
    }

    /// The provider began to answer a call: it has read the request. The cache entry dates from
    /// now, and the siblings that wait for the prefix this subagent writes may go.
    pub(crate) fn began(&mut self) {
        let now = tokio::time::Instant::now();
        self.cache.began(now);
        if let Some(warmer) = self.warmer.take() {
            warmer.warmed(now + self.budget.ttl().unwrap_or_default());
        }
    }

    /// The request moved to another account: the journal and the host are told.
    pub(crate) async fn switched(&mut self, switch: AccountSwitch) -> Result<(), Closed> {
        self.cache.switched();
        if let Some(journal) = &self.journal {
            journal.account_switch(&self.id, &switch).await;
        }
        self.emit(Event::AccountSwitch {
            session_id: self.id.clone(),
            switch,
        })
        .await
    }

    /// Tells the host that a fallback model answers the request, so that the answer and its
    /// usage go to that model.
    /// A busy or spent fast tier: the next call goes at standard speed, and the host is told why.
    async fn lose_fast(&mut self, kind: ErrorKind) -> Result<(), Closed> {
        let loss = match kind {
            ErrorKind::Overloaded => FastLoss::Busy,
            ErrorKind::RateLimited | ErrorKind::QuotaExhausted => FastLoss::Limit,
            _ => return Ok(()),
        };
        if !self.fast {
            return Ok(());
        }
        self.fast = false;
        self.emit(Event::FastModeChanged {
            session_id: self.id.clone(),
            on: false,
            loss: Some(loss),
        })
        .await
    }

    pub(crate) async fn fell_back(&mut self, fallback: ModelFallback) -> Result<(), Closed> {
        self.cooldown.fail(&fallback.from);
        self.emit(Event::ModelFallback {
            session_id: self.id.clone(),
            fallback,
        })
        .await
    }

    /// The step that begins: the Router weighs every pair (model, effort) of the provider for it
    /// and journals its decision; in `on` it changes the effort of the turn only at a frontier, where
    /// the cache is cold and nothing is lost.
    async fn route(&mut self) {
        self.decision = None;
        let Some(journal) = self
            .journal
            .clone()
            .filter(|_| self.router != RouterMode::Off)
        else {
            return;
        };
        let efforts = self.provider.efforts(&self.model);
        let candidates: Vec<_> = if efforts.is_empty() {
            vec![(self.model.clone(), None)]
        } else {
            efforts
                .into_iter()
                .map(|effort| (self.model.clone(), Some(effort)))
                .collect()
        };
        let situation = Situation {
            step: self.steps.next_kind(),
            model: self.model.clone(),
            context_tokens: self.cache.context_tokens(),
            cache_warm: !self.cache.cold(std::time::Duration::from_secs(
                if self.cache.long_ttl() { 3600 } else { 300 },
            )),
            long_ttl: self.cache.long_ttl(),
            quota: self.occupation,
        };
        let tallies = journal.route_cells().await;
        let cooling = self.cooldown.cooling();
        if let Some(mut decision) =
            Router::default().decide(&situation, &candidates, &tallies, &cooling)
        {
            if let Some(signal) = self.first_step_signal().await {
                decision.calculation["signals"] = signal;
            }
            let frontier = !situation.cache_warm;
            let applied = frontier
                && self.router == RouterMode::On
                && self.effort.is_automatic()
                && decision.chosen.model == self.model
                && decision.chosen.effort.is_some()
                && decision.chosen.effort != self.effort.in_force();
            decision.calculation["frontier"] = json!(frontier);
            decision.calculation["applied"] = json!(applied);
            if applied {
                self.effort.for_turn(decision.chosen.effort);
            }
            self.decision = journal.route_decision(&self.id, &decision).await;
        }
    }

    /// The first step of a request is a frontier: the classifier says whether the request is
    /// ambiguous and which deferred tools it will need. In `on` the model is told once that the
    /// plan is worth it and the tools go up front; in `shadow` the answer is only journaled.
    async fn first_step_signal(&mut self) -> Option<Value> {
        let signals = self.signals.clone()?;
        if self.prompt_text.is_empty() {
            return None;
        }
        let deferred: Vec<DeferredBrief> = self
            .specs
            .iter()
            .filter(|spec| spec.defer_loading)
            .take(signals::MOST_LISTED)
            .map(|spec| DeferredBrief {
                name: spec.name.clone(),
                description: spec.description.chars().take(160).collect(),
            })
            .collect();
        let started = std::time::Instant::now();
        let answered = signals.first_step(&self.prompt_text, &deferred).await;
        let latency = started.elapsed();
        let signal = match answered {
            Ok(signal) => signal,
            Err(_) => return None,
        };
        let mut first = signal.value;
        first
            .preload
            .retain(|name| deferred.iter().any(|tool| &tool.name == name));
        first.preload.truncate(signals::MOST_PRELOADED);
        let applied = self.router == RouterMode::On;
        if applied {
            if !first.preload.is_empty() {
                self.preloaded.clone_from(&first.preload);
                self.lift_preloaded();
            }
            let plan_at_hand = self.specs.iter().any(|spec| spec.name == "EnterPlanMode");
            if first.ambiguous && !self.plan_hinted && plan_at_hand {
                self.plan_hinted = true;
                self.notice(SystemNotice::text(
                    signals::PLAN_HINT.to_owned(),
                    ClearAt::Never,
                ))
                .await;
            }
        }
        Some(signals::journaled(
            "first_step",
            json!({ "ambiguous": first.ambiguous, "preload": first.preload }),
            signal.cost_usd,
            latency,
            applied,
        ))
    }

    /// The step in progress ended as `end`: the journal counts it in its cell.
    pub(crate) async fn step_ended(&mut self, end: StepEnd) {
        let mut outcome = self
            .steps
            .end(end, &self.model, self.effort.in_force(), self.calls);
        outcome.decision = self.decision.take();
        self.record_failure(&outcome);
        if let Some(journal) = &self.journal {
            journal.step_outcome(&self.id, &outcome).await;
        }
    }

    /// A rewind or a failed proof judges the last step: the journal takes its success back.
    pub(crate) async fn step_judged(&mut self, end: StepEnd) {
        let Some(outcome) = self.steps.judged(end) else {
            return;
        };
        self.record_failure(&outcome);
        if let Some(journal) = &self.journal {
            journal.step_outcome(&self.id, &outcome).await;
        }
    }

    /// The issue of a step that failed goes to the post-mortem of the work.
    fn record_failure(&mut self, outcome: &crate::route::StepOutcome) {
        if let (Some(failure), Some((postmortem, _))) =
            (StepFailure::of_end(outcome.end), self.postmortem.as_mut())
        {
            postmortem.record(failure, &format!("{:?} step", outcome.cell.step));
        }
    }

    /// The work ended: the motifs that came back are worded by the small model and written to
    /// the memory, each one told to the journal.
    async fn conclude_postmortem(&mut self) {
        if let (Some((postmortem, judge)), Some(journal)) = (&self.postmortem, &self.journal) {
            postmortem
                .conclude(judge.as_ref(), &self.id, journal.as_ref())
                .await;
        }
    }

    /// Counts a call that cost `usage` in what the tree spent; a subagent tells it to the main
    /// conversation.
    async fn spent(&self, usage: Usage) {
        if usage == Usage::default() {
            return;
        }
        match &self.spending {
            Some(spending) => spending.report(&self.model, usage).await,
            None => {
                if let Some(cost) = self.cost.add(&self.model, usage) {
                    let _ = self
                        .emit(Event::Cost {
                            session_id: self.id.clone(),
                            cost,
                        })
                        .await;
                }
            }
        }
    }

    pub(crate) async fn emit(&self, event: Event) -> Result<(), Closed> {
        self.events.send(event).await.map_err(|_| Closed)
    }

    pub(crate) fn error(&self, kind: ErrorKind, message: String) -> Event {
        Event::Error {
            session_id: self.id.clone(),
            kind,
            message,
        }
    }
}

/// `ultrathink` stands as a word of `text` (`\bultrathink\b`, in any case), as Claude Code reads
/// it.
fn asks_deeper(text: &str) -> bool {
    text.split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .any(|word| word.eq_ignore_ascii_case("ultrathink"))
}
