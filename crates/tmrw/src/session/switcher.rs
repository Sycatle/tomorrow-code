//! What the terminal client asks of the session it runs: the models to choose from, the past
//! sessions of the project, and another session or model from the next turn on. Each opens a new
//! session on the core the harness built, so a resumed or model-switched conversation is read
//! from the journal as `--resume` reads it.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use futures::future::BoxFuture;
use tmrw_context::{Environment, Family, Instructions, Profile};
use tmrw_core::{
    AgentConfig, ContextPolicy, Core, Event, ModelSwitch, ReminderFactory, SessionId, SessionStart,
    SwitchCall, ToolFactory, ToolOutputBudget,
};
use tmrw_provider::{
    ANTHROPIC, COMPAT, ContentBlock, Effort, GEMINI, OPENAI, Provider, route, split_endpoint,
};
use tmrw_store::{Journal, SessionSummary, TitleKind};
use tmrw_tools::{Checkpoints, Shells, TaskBoards};
use tmrw_tui::{Header, Opened, SessionEntry, SessionHost, Switch};

use super::mode_record::ModeRecord;
use super::permissions::Permissions;
use super::plan::SessionPlan;
use crate::cli::PermissionMode;

/// What the Router decides at a frontier of a conversation on `model` whose last call was
/// `call` (none in a new session): its decision, and whether the conversation moves to the model
/// it chose. It moves only on odds the journal learned: with none, every model looks alike and
/// the cheapest would win.
fn frontier_route(
    model: &str,
    call: Option<SwitchCall>,
    candidates: &[(String, Option<Effort>)],
    tallies: &[tmrw_core::CellTally],
) -> Option<(tmrw_core::RouteDecision, bool)> {
    let situation = tmrw_core::Situation {
        step: tmrw_core::StepKind::FirstAttempt,
        model: model.to_owned(),
        context_tokens: call.map_or(0, |call| call.context_tokens),
        cache_warm: false,
        long_ttl: call.is_some_and(|call| call.long_ttl),
        quota: None,
    };
    let mut decision = tmrw_core::Router::default().decide(&situation, candidates, tallies, &[])?;
    let switch = decision.chosen.model != model && decision.calculation["target_met"] == true;
    decision.calculation["frontier"] = serde_json::json!(true);
    decision.calculation["model_switch"] = serde_json::json!(switch);
    decision.calculation["applied"] = serde_json::json!(switch);
    Some((decision, switch))
}

/// Sessions the selector lists.
const LISTED: usize = 50;
/// Characters of a title.
const TITLE: usize = 80;
/// The title of a session that has no prompt to show.
const NO_TEXT: &str = "(no text)";

/// How a model gets its [`Profile`] in this session. `--provider` decides the family of a model
/// whose name does not say; a model behind a local endpoint of the user's is a small local model,
/// whatever the endpoint is called.
#[derive(Debug, Clone, Copy)]
pub(super) struct ProfileRule {
    provider: Option<&'static str>,
    local: bool,
}

impl ProfileRule {
    pub fn new(provider: Option<&'static str>, local: bool) -> Self {
        Self { provider, local }
    }

    pub fn of(self, model: &str) -> Profile {
        match (self.provider, self.local) {
            (Some(provider), _) => Family::served_by(provider).profile(),
            (None, true) => Family::Local.profile().behind_endpoint(),
            (None, false) => Profile::of(model),
        }
    }
}

/// The model in use and its profile, as `/model` left them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Active {
    pub model: String,
    pub profile: Profile,
}

/// The model that answers the screen, shared by what depends on it beyond the core: the tools
/// that are built when a session opens, and so the subagents' and `WebFetch`'s. [`Switcher`]
/// changes it before it opens the session of the new model.
#[derive(Debug, Clone)]
pub(super) struct ActiveModel {
    shared: Arc<ActiveShared>,
}

#[derive(Debug)]
struct ActiveShared {
    rule: ProfileRule,
    model: Mutex<String>,
}

impl ActiveModel {
    pub fn new(rule: ProfileRule, model: String) -> Self {
        Self {
            shared: Arc::new(ActiveShared {
                rule,
                model: Mutex::new(model),
            }),
        }
    }

    pub fn use_model(&self, model: &str) {
        *self.model() = model.to_owned();
    }

    pub fn current(&self) -> Active {
        let model = self.model().clone();
        let profile = self.shared.rule.of(&model);
        Active { model, profile }
    }

    fn model(&self) -> std::sync::MutexGuard<'_, String> {
        self.shared
            .model
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// Where the working directory of a session is written (ADR 0015).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Opening {
    /// In the environment block that opens the conversation: a new session, or one that opened
    /// with it.
    Environment,
    /// At the end of the system prompt, as before the environment block: a session whose journal
    /// opens without one keeps the prefix it was cached with, byte for byte.
    SystemSuffix,
}

/// The system prompt of a session, but for the layer of the model's family: `--system-prompt`
/// replaces the base and the layer, `--append-system-prompt` and the note on MCP servers follow.
/// The project instructions and the working directory are not here: they open the conversation,
/// so that sessions in other worktrees share the prompt in the cache (ADR 0015).
#[derive(Debug)]
pub(super) struct SystemPrompt {
    replacement: Option<String>,
    cwd: String,
    /// `--append-system-prompt[-file]`: part of the prompt's version.
    addition: Option<String>,
    appended: Vec<String>,
    /// `--append-subagent-system-prompt[-file]`: after the prompt of every subagent.
    subagent_addition: Option<String>,
    /// What Code Mode adds after the prompt of the main conversation; it marks the version.
    code_mode: Option<String>,
}

impl SystemPrompt {
    /// `appended` goes after the prompt, in order: it only changes with the MCP servers, never
    /// within a session. `cwd` only goes in for [`Opening::SystemSuffix`].
    pub fn new(replacement: Option<String>, cwd: &str, appended: Vec<String>) -> Self {
        Self {
            replacement,
            cwd: cwd.to_owned(),
            addition: None,
            appended,
            subagent_addition: None,
            code_mode: None,
        }
    }

    /// The session is in Code Mode: `prompt` follows the prompt, and the version says so.
    pub fn with_code_mode(mut self, prompt: Option<String>) -> Self {
        self.code_mode = prompt;
        self
    }

    /// What the user adds after the prompt, before `appended`; a version of its own.
    pub fn with_addition(mut self, addition: Option<String>) -> Self {
        self.addition = addition;
        self
    }

    /// What the user adds after the prompt of every subagent.
    pub fn with_subagent_addition(mut self, addition: Option<String>) -> Self {
        self.subagent_addition = addition;
        self
    }

    /// `layer` is the family's addition to the default prompt.
    pub fn render(&self, layer: &str, opening: Opening) -> String {
        let mut system = self.replacement.clone().unwrap_or_else(|| {
            let layer = if layer.is_empty() {
                String::new()
            } else {
                format!("\n\n{layer}")
            };
            match opening {
                Opening::Environment => format!("{}{layer}", super::DEFAULT_SYSTEM),
                Opening::SystemSuffix => format!(
                    "{}{layer}\n\nWorking directory: {}",
                    super::DEFAULT_SYSTEM,
                    self.cwd
                ),
            }
        });
        for part in self.addition.iter().chain(&self.appended) {
            system.push_str("\n\n");
            system.push_str(part);
        }
        system
    }

    /// [`Self::render`] for the main conversation, with what Code Mode adds.
    pub fn render_main(&self, layer: &str, opening: Opening) -> String {
        let mut system = self.render(layer, opening);
        if let Some(code_mode) = &self.code_mode {
            system.push_str("\n\n");
            system.push_str(code_mode);
        }
        system
    }

    /// [`Self::render`] for a subagent, with what the user adds to every subagent's prompt.
    pub fn render_subagent(&self, layer: &str, opening: Opening) -> String {
        let mut system = self.render(layer, opening);
        if let Some(addition) = &self.subagent_addition {
            system.push_str("\n\n");
            system.push_str(addition);
        }
        system
    }

    /// The version of the prompt of a model of `family`, whose layer is `layer`: a fingerprint
    /// of the core and one of the layer, `core-1a2b3c4d/gemini-5e6f7a8b`, so that any change of
    /// either text is a new version. `--system-prompt` replaces both: `custom-<fingerprint>`.
    /// `--append-system-prompt` completes it: `+append-<fingerprint>` follows. The MCP note is
    /// the run's, not the prompt's.
    pub fn version(&self, family: Family, layer: &str) -> String {
        let base = match &self.replacement {
            Some(text) => format!("custom-{}", fingerprint(text)),
            None => format!(
                "core-{}/{}-{}",
                fingerprint(super::DEFAULT_SYSTEM),
                family.name(),
                fingerprint(layer)
            ),
        };
        let version = match &self.addition {
            Some(addition) => format!("{base}+append-{}", fingerprint(addition)),
            None => base,
        };
        match &self.code_mode {
            Some(_) => format!("{version}{}", super::code_mode::VERSION_MARK),
            None => version,
        }
    }
}

/// The 32-bit FNV-1a hash of `text`, in hexadecimal: stable from one build to the next.
fn fingerprint(text: &str) -> String {
    let hash = text.bytes().fold(0x811c_9dc5_u32, |hash, byte| {
        (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
    });
    format!("{hash:08x}")
}

/// What a model changes of the framing of a session: the layer of the system prompt and the
/// default effort come from its profile.
#[derive(Debug)]
pub(super) struct Framing {
    pub profiles: ProfileRule,
    pub system: SystemPrompt,
    /// What `--effort` asked for.
    pub effort: Option<Effort>,
    /// What the settings choose, and where `/effort` remembers a level.
    pub settings: Arc<super::effort_settings::EffortSettings>,
    /// What the settings say of the reasoning and of the fast tier.
    pub reasoning: super::reasoning_settings::ReasoningSettings,
}

impl Framing {
    pub fn system(&self, model: &str, opening: Opening) -> String {
        self.system
            .render_main(self.profiles.of(model).system_layer(), opening)
    }

    /// The system prompt of a subagent on `model`.
    pub fn subagent_system(&self, model: &str, opening: Opening) -> String {
        self.system
            .render_subagent(self.profiles.of(model).system_layer(), opening)
    }

    /// The version of the system prompt of `model` ([`SystemPrompt::version`]).
    pub fn prompt_version(&self, model: &str) -> String {
        let profile = self.profiles.of(model);
        self.system
            .version(profile.family(), profile.system_layer())
    }

    /// The effort of a session on `model`: `--effort`, else the settings' level, else the
    /// profile's; brought down to the ceiling of the settings.
    fn effort(&self, model: &str) -> Option<Effort> {
        self.chosen(model)
            .or(self.profiles.of(model).effort())
            .map(|effort| self.settings.capped(model, effort))
    }

    /// The level `--effort` or the settings choose for `model`: none hands the effort to the
    /// table of the core (decision L12-1).
    pub fn chosen(&self, model: &str) -> Option<Effort> {
        self.effort.or_else(|| self.settings.chosen(model))
    }
}

/// What every session of the harness is made of: only the model changes from one to the next.
pub(super) struct Template {
    pub provider: Arc<dyn Provider>,
    pub tools: ToolFactory,
    pub framing: Arc<Framing>,
    pub context: Option<String>,
    /// What a new conversation opens with after the context.
    pub environment: Environment,
    pub journal: Arc<dyn tmrw_core::Journal>,
    pub max_turns: Option<u32>,
    /// How much of a tool result the model is shown before it gets a preview and a reference.
    pub tool_output: ToolOutputBudget,
    /// When the session rewrites its own context, and what that costs.
    pub context_policy: ContextPolicy,
    /// When a session is told it is stuck.
    pub stagnation: tmrw_core::StagnationThresholds,
    /// How often autonomous work pushes its state (`progress.interval`).
    pub progress: std::time::Duration,
    /// What the Router does with its decisions.
    pub router: tmrw_core::RouterMode,
    /// What the Router asks at the frontiers of a session.
    pub signals: Option<Arc<dyn tmrw_core::RouterSignals>>,
    /// What each conversation is told as its turns go on: the reminders of plan mode.
    pub reminders: ReminderFactory,
    /// The hooks of the settings files.
    pub hooks: tmrw_hooks::Hooks,
    /// What the skills invoked in a turn change until the next prompt.
    pub skill_turns: tmrw_tools::SkillTurns,
    /// What reads the worktree and the branch the sessions work in.
    pub repository: Arc<dyn tmrw_core::Repository>,
    /// The snapshots of the files, for `/undo` and `/diff`: the terminal client's only.
    pub checkpoints: Option<Arc<Checkpoints>>,
    /// Runs the skills of `context: fork` the person types.
    pub forker: std::sync::Weak<dyn tmrw_tools::Forker>,
    /// The budget of each session with its subagents, in dollars; `None` sets none.
    pub budget_usd: Option<f64>,
    /// The budget of the ticket the session works on, with the inbox its 80 % entry goes to.
    pub ticket_budget: Option<(tmrw_core::TicketBudget, tmrw_core::Inbox)>,
    /// The project and inbox of a session nobody attends: its questions park there.
    pub unattended: Option<(String, tmrw_core::Inbox)>,
    /// The auto memory folder and the small model of the post-mortem an unattended session
    /// writes when it ends.
    pub postmortem: Option<(PathBuf, Arc<dyn tmrw_hooks::Judge>)>,
    /// The task graph the mission commands of the sessions read and drive.
    pub missions: Arc<dyn tmrw_core::MissionBoard>,
    /// The report `Insights` writes.
    pub insights: Arc<dyn tmrw_core::InsightsReport>,
    /// The titles and prompts `Title` and `History` read.
    pub recall: Arc<dyn tmrw_core::Recall>,
    /// The commands `Commands` lists.
    pub catalog: Arc<dyn tmrw_core::CommandCatalog>,
    /// The worktree pool `CleanWorktrees` shrinks.
    pub worktrees: Arc<dyn tmrw_core::WorktreePool>,
    /// The decision the sessions park in when the OAuth credit is refused.
    pub plan_b: Option<tmrw_core::PlanB>,
    /// Opens the executors (`claude-code/…`, `codex/…`) the sessions can name.
    pub executors: Arc<dyn tmrw_core::ExecutorFactory>,
}

impl Template {
    /// The core of a session on `model` whose working directory goes where `opening` says.
    pub fn core(&self, model: &str, opening: Opening) -> Core {
        let core = Core::new(AgentConfig {
            provider: self.provider.clone(),
            tools: self.tools.clone(),
            model: model.to_owned(),
            system: self.framing.system(model, opening).into(),
            context: self.context.clone(),
            allowed_tools: None,
            effort: self.framing.effort(model),
            journal: Some(self.journal.clone()),
            max_turns: self.max_turns,
        })
        .with_tool_output(self.tool_output.clone())
        .with_context(self.context_policy.clone())
        .with_effort_table(self.framing.chosen(model).is_none())
        .with_stagnation(self.stagnation)
        .with_progress_interval(self.progress)
        .with_router(self.router)
        .with_signals(self.signals.clone())
        .with_thinking(self.framing.reasoning.thinking())
        .with_fast(self.framing.reasoning.fast())
        .with_prompt_version(&self.framing.prompt_version(model))
        .with_reminders(self.reminders.clone())
        .with_skill_turns(self.skill_turns.clone())
        .with_repository(self.repository.clone())
        .with_hooks(self.hooks.clone())
        .with_forker(self.forker.clone())
        .with_missions(self.missions.clone())
        .with_worktrees(self.worktrees.clone())
        .with_insights(self.insights.clone())
        .with_recall(self.recall.clone())
        .with_catalog(self.catalog.clone())
        .with_executors(self.executors.clone())
        .with_budget(self.budget_usd);
        let core = match &self.ticket_budget {
            Some((budget, inbox)) => core
                .with_ticket_budget(Some(budget.clone()))
                .with_inbox(inbox.clone()),
            None => core,
        };
        let core = match &self.unattended {
            Some((project, inbox)) => core
                .with_inbox(inbox.clone())
                .with_unattended(project.clone()),
            None => core,
        };
        let core = match (&self.unattended, &self.postmortem) {
            (Some(_), Some((dir, judge))) => core.with_postmortem(dir.clone(), judge.clone()),
            _ => core,
        };
        let core = match &self.plan_b {
            Some(plan_b) => core.with_plan_b(plan_b.clone()),
            None => core,
        };
        let core = match &self.checkpoints {
            Some(checkpoints) => core.with_checkpoints(checkpoints.clone()),
            None => core,
        };
        match opening {
            Opening::Environment => core.with_environment(self.environment.render()),
            Opening::SystemSuffix => core,
        }
    }
}

/// Where the screen is: the session it shows and the model that answers.
struct Current {
    id: String,
    model: String,
}

struct Inner {
    template: Template,
    journal: PathBuf,
    cwd: String,
    account: Option<String>,
    /// Whose mode the header shows, which a resumed session takes back and each session notes.
    permissions: Permissions,
    /// The provider that serves the session.
    provider: &'static str,
    /// `--provider` named it: any model name goes to it.
    chosen: bool,
    /// The Router, which in `on` switches models at a frontier.
    router: tmrw_core::RouterMode,
    /// A person chose the model (`--model`, `/model`): the Router leaves it.
    pinned: std::sync::atomic::AtomicBool,
    /// The model a `PreModelSwitch` hook asked the person to confirm a switch to.
    asked: Mutex<Option<String>>,
    /// The conversation was compacted since its last call: its prefix is cold, a frontier.
    compacted: std::sync::atomic::AtomicBool,
    active: ActiveModel,
    /// The task boards of the conversations: a resumed one gets its board back.
    boards: TaskBoards,
    /// The background commands and monitors: a session left behind is told of nothing more.
    shells: Arc<Shells>,
    current: Mutex<Current>,
    titler: Arc<super::titles::Titler>,
    prompts: super::prompt_history::PromptHistory,
    /// The last call to the model of the conversation on the screen, and when it ended.
    last_call: Mutex<Option<(SwitchCall, std::time::Instant)>>,
}

/// The [`SessionHost`] of a harness.
#[derive(Clone)]
pub struct Switcher {
    inner: Arc<Inner>,
}

/// What the harness gives a switcher.
pub(super) struct Setup {
    pub template: Template,
    pub journal: PathBuf,
    pub cwd: String,
    pub account: Option<String>,
    pub permissions: Permissions,
    pub provider: &'static str,
    pub chosen: bool,
    pub router: tmrw_core::RouterMode,
    /// `--model` named the model.
    pub pinned: bool,
    pub active: ActiveModel,
    pub boards: TaskBoards,
    pub shells: Arc<Shells>,
    pub session: String,
    pub model: String,
    /// Claude Code's configuration directory, whose prompt history ↑ and Ctrl+R read too.
    pub claude_dir: Option<PathBuf>,
}

impl Switcher {
    /// Gives the titled sessions of a report the kind of work the small model sees in them;
    /// without a multi-thread runtime, or if the model fails, the report goes without.
    fn facets(&self, sessions: &mut [tmrw_store::SessionInsight]) {
        let titled: Vec<(String, String)> = sessions
            .iter()
            .filter(|session| session.prompts >= 2)
            .filter_map(|session| Some((session.id.clone(), session.title.clone()?)))
            .collect();
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        if titled.is_empty()
            || handle.runtime_flavor() != tokio::runtime::RuntimeFlavor::MultiThread
        {
            return;
        }
        let titler = self.inner.titler.clone();
        let mut facets =
            tokio::task::block_in_place(|| handle.block_on(async { titler.facets(&titled).await }));
        for session in sessions {
            session.facet = facets.remove(&session.id);
        }
    }
    pub(super) fn new(setup: Setup) -> Self {
        Self {
            inner: Arc::new(Inner {
                last_call: Mutex::new(None),
                prompts: super::prompt_history::PromptHistory::new(
                    setup.journal.clone(),
                    setup.cwd.clone(),
                    setup.claude_dir,
                ),
                titler: Arc::new(super::titles::Titler::new(
                    setup.template.provider.clone(),
                    setup.active.clone(),
                    setup.journal.clone(),
                )),
                template: setup.template,
                journal: setup.journal,
                cwd: setup.cwd,
                account: setup.account,
                permissions: setup.permissions,
                provider: setup.provider,
                chosen: setup.chosen,
                router: setup.router,
                pinned: std::sync::atomic::AtomicBool::new(setup.pinned),
                compacted: std::sync::atomic::AtomicBool::default(),
                asked: Mutex::default(),
                active: setup.active,
                boards: setup.boards,
                shells: setup.shells,
                current: Mutex::new(Current {
                    id: setup.session,
                    model: setup.model,
                }),
            }),
        }
    }

    /// The core of the session the client starts on.
    pub(super) fn core(&self, model: &str, opening: Opening) -> Core {
        self.inner.template.core(model, opening)
    }

    /// `events`, with what each call to the model weighs noted on the way, for the hooks that
    /// judge the cost of a model switch.
    pub(super) fn watch(
        &self,
        mut events: tokio::sync::mpsc::Receiver<Event>,
    ) -> tokio::sync::mpsc::Receiver<Event> {
        let (sender, receiver) = tokio::sync::mpsc::channel(1024);
        let inner = self.inner.clone();
        tokio::spawn(async move {
            while let Some(event) = events.recv().await {
                if let Event::Compacted { .. } = &event {
                    inner
                        .compacted
                        .store(true, std::sync::atomic::Ordering::Relaxed);
                }
                if let Event::CacheTurn { turn, .. } = &event {
                    inner
                        .compacted
                        .store(false, std::sync::atomic::Ordering::Relaxed);
                    let long_ttl = turn.written_1h > 0
                        || inner.template.context_policy.cache_ttl.session()
                            == Some(tmrw_provider::PromptCacheTtl::OneHour);
                    let call = SwitchCall {
                        context_tokens: turn.read + turn.written + turn.input,
                        warm: true,
                        long_ttl,
                    };
                    *inner
                        .last_call
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner) =
                        Some((call, std::time::Instant::now()));
                }
                if sender.send(event).await.is_err() {
                    return;
                }
            }
        });
        receiver
    }

    /// The session on the screen.
    pub(super) fn session_id(&self) -> String {
        self.inner.current().id.clone()
    }

    /// The hooks of the settings files.
    pub(super) fn hooks(&self) -> &tmrw_hooks::Hooks {
        &self.inner.template.hooks
    }

    /// The effort a session on `model` starts with.
    pub(super) fn effort(&self, model: &str) -> Option<Effort> {
        self.inner.template.framing.effort(model)
    }
}

impl fmt::Debug for Switcher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Switcher")
            .field("provider", &self.inner.provider)
            .finish_non_exhaustive()
    }
}

/// The models of a provider that `/model` offers, newest first. An endpoint of the user's own
/// has no list: the model in use is all there is, and `/model name` names another.
pub fn catalog(provider: &str) -> &'static [&'static str] {
    match provider {
        ANTHROPIC => &[
            "claude-fable-5-2",
            "claude-opus-5-5",
            "claude-sonnet-5-5",
            "claude-haiku-5-5",
            "claude-opus-4-8",
        ],
        OPENAI => &[
            "gpt-5.2",
            "gpt-5.2-codex",
            "gpt-5.1-codex",
            "gpt-5",
            "gpt-5-mini",
            "gpt-4.1",
            "o3",
            "o4-mini",
        ],
        GEMINI => &[
            "gemini-3-pro",
            "gemini-3-flash",
            "gemini-2.5-pro",
            "gemini-2.5-flash",
            "gemini-2.5-flash-lite",
        ],
        _ => &[],
    }
}

/// A session read from the journal, ready to open.
struct Prepared {
    id: String,
    model: String,
    history: tmrw_core::ResumedHistory,
    past: Vec<tmrw_provider::Message>,
    opening: Opening,
    start: Option<SessionStart>,
    /// The mode a resumed session was left in.
    left_mode: Option<PermissionMode>,
}

impl Inner {
    /// The last call to the model, its cache warm or not by the time that has gone since.
    fn last_call(&self) -> Option<SwitchCall> {
        let (call, at) = (*self
            .last_call
            .lock()
            .unwrap_or_else(PoisonError::into_inner))?;
        let life = if call.long_ttl { 3600 } else { 300 };
        Some(SwitchCall {
            warm: at.elapsed().as_secs() < life,
            ..call
        })
    }

    fn current(&self) -> std::sync::MutexGuard<'_, Current> {
        self.current.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the provider of the session serves `model`.
    fn check(&self, model: &str) -> Result<(), String> {
        if self.chosen {
            return Ok(());
        }
        let wanted = route(model);
        if wanted != self.provider {
            return Err(format!(
                "{model} is served by {wanted}, and this session talks to {}: start tmrw with \
                 --model {model} for it.",
                self.provider
            ));
        }
        if wanted == COMPAT {
            let endpoint =
                |name: &str| split_endpoint(name).map(|(endpoint, _)| endpoint.to_owned());
            if endpoint(model) != endpoint(&self.current().model) {
                return Err(format!(
                    "{model} is on another endpoint than this session's: start tmrw with \
                     --model {model} for it."
                ));
            }
        }
        Ok(())
    }

    /// The model `/model <name>` switches to: `name`, or the model its alias names, when the
    /// session's provider serves it.
    fn target(&self, name: &str) -> Result<String, String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("Usage: /model <name>".to_owned());
        }
        // `/model opus` names the latest Opus, as in Claude Code.
        if let Ok(dirs) = tmrw_config::Dirs::from_env() {
            crate::model_settings::ModelSettings::read(Path::new(&self.cwd), dirs.config())
                .check(name)?;
        }
        let name = tmrw_provider::ClaudeModel::alias(name).unwrap_or(name);
        self.check(name)?;
        Ok(name.to_owned())
    }

    /// The change of model `switch` makes, when it changes it.
    fn model_switch(&self, switch: &Switch) -> Result<Option<ModelSwitch>, String> {
        let (Switch::Model(name)
        | Switch::Picked(name)
        | Switch::Sdk(name)
        | Switch::Confirmed(name)
        | Switch::Routed(name)) = switch
        else {
            return Ok(None);
        };
        let to = self.target(name)?;
        let from = self.current().model.clone();
        Ok(ModelSwitch::new(&from, &to, name.trim()).map(|changed| {
            changed
                .with_call(self.last_call())
                .from_picker(matches!(switch, Switch::Picked(_)))
                .from_router(matches!(switch, Switch::Routed(_)))
                .from_sdk(matches!(switch, Switch::Sdk(_)))
        }))
    }

    /// Opens a branch of the session `from` at its last message, and returns its id.
    fn branch(&self, from: &str, turns: Option<usize>) -> Result<String, String> {
        let id = super::uuid();
        Journal::open(&self.journal)
            .and_then(|journal| {
                journal.open_fork(&id, from, &self.cwd, self.account.as_deref(), turns)
            })
            .map_err(|error| format!("cannot write the journal: {error}"))?;
        Ok(id)
    }

    /// Reads what `switch` leads to from the journal and records the session in it. Blocking.
    fn prepare(&self, switch: Switch) -> Result<Prepared, String> {
        let (here, model) = {
            let current = self.current();
            (current.id.clone(), current.model.clone())
        };
        // What `SessionStart` hooks read; `/model` goes on with the same conversation.
        let start = match &switch {
            Switch::New => Some(SessionStart::Clear),
            Switch::Resume(_) => Some(SessionStart::Resume),
            Switch::Branch(_) => Some(SessionStart::Fork),
            Switch::Model(_)
            | Switch::Picked(_)
            | Switch::Sdk(_)
            | Switch::Confirmed(_)
            | Switch::Routed(_) => None,
        };
        let (model, id) = match &switch {
            Switch::New => (model, None),
            Switch::Resume(id) => (model, Some(id.clone())),
            Switch::Model(name)
            | Switch::Picked(name)
            | Switch::Sdk(name)
            | Switch::Confirmed(name)
            | Switch::Routed(name) => (self.target(name)?, Some(here)),
            Switch::Branch(args) => (model, Some(self.branch(&here, branch_args(args).0)?)),
        };
        let name = match &switch {
            Switch::Branch(args) => Some(branch_args(args).1).filter(|name| !name.is_empty()),
            _ => None,
        };
        let plan =
            SessionPlan::for_switch(&self.journal, &self.cwd, id.as_deref())?.with_name(name);
        // A conversation that goes on shows what it already shows.
        let past = if matches!(
            switch,
            Switch::Model(_)
                | Switch::Picked(_)
                | Switch::Sdk(_)
                | Switch::Confirmed(_)
                | Switch::Routed(_)
        ) {
            Vec::new()
        } else {
            plan.past()
        };
        let opening = plan.opening();
        let left_mode = plan.left_mode();
        let (id, history) = plan.begin(self.account.as_deref(), &self.boards)?;
        Ok(Prepared {
            id,
            model,
            history,
            past,
            opening,
            start,
            left_mode,
        })
    }
}

impl Switcher {
    /// Drives the backlog pilot of the project of this session through the daemon.
    fn pilot(&self, method: &'static str) -> Result<tmrw_tui::Pilot, String> {
        let dirs = tmrw_config::Dirs::from_env().map_err(|error| error.to_string())?;
        let paths = crate::daemon::DaemonPaths::from_dirs(&dirs, None);
        let params = serde_json::json!({ "root": self.inner.cwd });
        let answer = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|error| error.to_string())?
                .block_on(crate::daemon::sessions::call(&paths, method, params))
        })
        .join()
        .map_err(|_| "the call panicked".to_owned())??;
        Ok(tmrw_tui::Pilot {
            project: answer["project"].as_str().unwrap_or_default().to_owned(),
            on: answer["on"].as_bool().unwrap_or(false),
            stop: answer["stop"].as_str().map(str::to_owned),
        })
    }
}

impl SessionHost for Switcher {
    fn accounts(&self) -> Vec<(String, String)> {
        let Ok(dirs) = tmrw_config::Dirs::from_env() else {
            return Vec::new();
        };
        let Ok(registry) = tmrw_provider::AccountRegistry::new(dirs.accounts_registry()).load()
        else {
            return Vec::new();
        };
        registry
            .accounts
            .iter()
            .map(|account| (account.provider.clone(), account.name.clone()))
            .collect()
    }

    fn take_confirmation(&self) -> Option<String> {
        self.inner
            .asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    fn routed(&self) -> Option<String> {
        let inner = &self.inner;
        if inner.router != tmrw_core::RouterMode::On
            || inner.pinned.load(std::sync::atomic::Ordering::Relaxed)
        {
            return None;
        }
        let call = inner.last_call();
        let compacted = inner.compacted.load(std::sync::atomic::Ordering::Relaxed);
        if call.is_some_and(|call| call.warm) && !compacted {
            return None;
        }
        let (session, model) = {
            let current = inner.current();
            (current.id.clone(), current.model.clone())
        };
        let candidates: Vec<(String, Option<Effort>)> = self
            .models()
            .into_iter()
            .flat_map(|name| {
                let efforts = self.efforts(&name);
                match efforts.is_empty() {
                    true => vec![(name, None)],
                    false => efforts
                        .into_iter()
                        .map(|effort| (name.clone(), Some(effort)))
                        .collect(),
                }
            })
            .collect();
        let journal = Journal::open(&inner.journal).ok()?;
        let tallies = journal.route_cells().unwrap_or_default();
        let (decision, switch) = frontier_route(&model, call, &candidates, &tallies)?;
        let _ = journal.record_route_decision(&session, &decision);
        switch.then_some(decision.chosen.model)
    }

    fn models(&self) -> Vec<String> {
        let all: Vec<String> = catalog(self.inner.provider)
            .iter()
            .map(|name| (*name).to_owned())
            .collect();
        match tmrw_config::Dirs::from_env() {
            Ok(dirs) => crate::model_settings::ModelSettings::read(
                Path::new(&self.inner.cwd),
                dirs.config(),
            )
            .filter(all),
            Err(_) => all,
        }
    }

    fn efforts(&self, model: &str) -> Vec<Effort> {
        self.inner.template.provider.efforts(model)
    }

    fn remember_effort(&self, model: &str, effort: Option<Effort>) -> Result<(), String> {
        self.inner.template.framing.settings.remember(model, effort)
    }

    fn fast_mode(&self, model: &str) -> bool {
        self.inner.template.provider.fast_mode(model)
    }

    fn advisor_model(&self) -> Option<String> {
        let dirs = tmrw_config::Dirs::from_env().ok()?;
        crate::model_settings::ModelSettings::read(Path::new(&self.inner.cwd), dirs.config())
            .advisor_model()
            .map(str::to_owned)
    }

    fn remember_advisor(&self, model: Option<&str>) -> Result<(), String> {
        let dirs = tmrw_config::Dirs::from_env().map_err(|error| error.to_string())?;
        crate::model_settings::ModelSettings::remember_advisor(dirs.config(), model)
    }

    fn fast_at_start(&self) -> bool {
        self.inner.template.framing.reasoning.fast()
    }

    fn remember_fast(&self, on: bool) -> Result<bool, String> {
        self.inner.template.framing.reasoning.remember_fast(on)
    }

    fn context_window(&self, model: &str) -> Option<u64> {
        Some(self.inner.template.provider.capabilities(model).max_context)
    }

    fn sessions(&self) -> Result<Vec<SessionEntry>, String> {
        let journal = Journal::open(&self.inner.journal)
            .map_err(|error| format!("cannot open the journal: {error}"))?;
        let sessions = journal
            .recent_sessions(&self.inner.cwd, LISTED)
            .map_err(|error| format!("cannot read the journal: {error}"))?;
        Ok(sessions.iter().map(entry).collect())
    }

    fn insights(&self, days: u32) -> Result<Option<std::path::PathBuf>, String> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(0));
        let since = now - i64::from(days) * 86_400_000;
        let journal = Journal::open(&self.inner.journal)
            .map_err(|error| format!("cannot open the journal: {error}"))?;
        let mut sessions = journal
            .insights(since, 500, 0)
            .map_err(|error| format!("cannot read the journal: {error}"))?;
        self.facets(&mut sessions);
        let Some(page) = tmrw_store::insights_html(&sessions, days) else {
            return Ok(None);
        };
        let path = std::env::temp_dir().join(format!("tmrw-insights-{}.html", std::process::id()));
        std::fs::write(&path, page).map_err(|error| format!("cannot write the report: {error}"))?;
        Ok(Some(path))
    }

    fn stats(&self, days: u32) -> Result<String, String> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(0));
        let journal = Journal::open(&self.inner.journal)
            .map_err(|error| format!("cannot open the journal: {error}"))?;
        let sessions = journal
            .insights(now - i64::from(days) * 86_400_000, 5000, 0)
            .map_err(|error| format!("cannot read the journal: {error}"))?;
        let sum = |field: fn(&tmrw_store::SessionInsight) -> u64| -> u64 {
            sessions.iter().map(field).sum()
        };
        let (input, read) = (sum(|s| s.input_tokens), sum(|s| s.cache_read_tokens));
        let cache = (read * 100).checked_div(input + read).unwrap_or(0);
        let cost = sum(|s| s.cost_micro_usd) as f64 / 1_000_000.0;
        Ok(format!(
            "Last {days} days: {} sessions, {} prompts, {input} in, {} out, cache {cache}%, ${cost:.2}",
            sessions.len(),
            sum(|s| s.prompts),
            sum(|s| s.output_tokens),
        ))
    }

    fn cockpit(&self) -> Result<String, String> {
        let journal = Journal::open(&self.inner.journal)
            .map_err(|error| format!("cannot open the journal: {error}"))?;
        let cockpit = super::cockpit::Cockpit::read(&journal)?;
        let dirs = tmrw_config::Dirs::from_env().map_err(|error| error.to_string())?;
        let paths = crate::daemon::DaemonPaths::from_dirs(&dirs, None);
        let params = serde_json::json!({ "client": "tui" });
        // The screen runs inside a runtime: the call goes through the daemon on its own thread.
        let digest = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|error| error.to_string())?
                .block_on(crate::daemon::sessions::call(
                    &paths,
                    crate::daemon::protocol::WORK_VISIT,
                    params,
                ))
        })
        .join()
        .ok()
        .and_then(Result::ok)
        .map(|answer| answer["digest"].clone());
        Ok(cockpit.render(&journal, digest.as_ref()))
    }

    fn project(&self, args: &str) -> Result<String, String> {
        let dirs = tmrw_config::Dirs::from_env().map_err(|error| error.to_string())?;
        let file = crate::projects::RegistryFile::of_machine(dirs.data());
        crate::project_cli::run_line(
            &file,
            &crate::projects::System,
            std::path::Path::new(&self.inner.cwd),
            args,
        )
    }

    fn project_in_background(
        &self,
        args: &str,
    ) -> std::sync::mpsc::Receiver<Result<String, String>> {
        let (sender, receiver) = std::sync::mpsc::channel();
        let (cwd, args) = (self.inner.cwd.clone(), args.to_owned());
        std::thread::spawn(move || {
            let done = tmrw_config::Dirs::from_env()
                .map_err(|error| error.to_string())
                .and_then(|dirs| {
                    let file = crate::projects::RegistryFile::of_machine(dirs.data());
                    crate::project_cli::run_line(
                        &file,
                        &crate::projects::System,
                        std::path::Path::new(&cwd),
                        &args,
                    )
                });
            let _ = sender.send(done);
        });
        receiver
    }

    fn share(&self, session_id: &str, revoke: bool) -> Result<String, String> {
        let journal = Journal::open(&self.inner.journal)
            .map_err(|error| format!("cannot open the journal: {error}"))?;
        let tunnel = super::share_tunnel::ShareTunnel::from_config(&self.inner.cwd);
        if revoke {
            let closed = journal
                .revoke_shares(session_id)
                .map_err(|error| format!("cannot write the journal: {error}"))?;
            for token in &closed {
                tunnel.close(token);
            }
            return Ok(format!("{} link(s) revoked", closed.len()));
        }
        let token = journal
            .create_share(session_id)
            .map_err(|error| format!("cannot write the journal: {error}"))?
            .ok_or("the session has no message yet")?;
        let url = tunnel.open(&token)?;
        Ok(format!(
            "{url} (read only, 30 days, /share revoke closes it)"
        ))
    }

    fn activity_since(&self, since_ms: i64) -> Option<(u64, u64)> {
        Journal::open(&self.inner.journal)
            .and_then(|journal| journal.activity_since(&self.inner.cwd, since_ms))
            .ok()
    }

    fn rename(&self, id: &str, name: &str) -> Result<(), String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("the name is empty".to_owned());
        }
        Journal::open(&self.inner.journal)
            .and_then(|journal| {
                journal.open_session(id, &self.inner.cwd)?;
                journal.record_title(id, TitleKind::Custom, name)
            })
            .map_err(|error| format!("cannot write the journal: {error}"))
    }

    fn archive(&self, id: &str) -> Result<(), String> {
        Journal::open(&self.inner.journal)
            .and_then(|journal| journal.archive_session(id, true))
            .map(|_| ())
            .map_err(|error| format!("cannot write the journal: {error}"))
    }

    fn delete(&self, id: &str) -> Result<(), String> {
        Journal::open(&self.inner.journal)
            .and_then(|journal| journal.delete_session(id))
            .map(|_| ())
            .map_err(|error| format!("cannot write the journal: {error}"))
    }

    fn fork(&self, id: &str, prompt: &str) -> Result<String, String> {
        let dirs = tmrw_config::Dirs::from_env().map_err(|error| error.to_string())?;
        let paths = crate::daemon::DaemonPaths::from_dirs(&dirs, None);
        let (id, prompt) = (id.to_owned(), prompt.to_owned());
        // The screen runs inside a runtime: the call goes through the daemon on its own thread.
        std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|error| error.to_string())?
                .block_on(crate::daemon::sessions::fork_off(
                    &paths,
                    &id,
                    Some(&prompt),
                ))
        })
        .join()
        .map_err(|_| "the fork panicked".to_owned())?
    }

    fn pilot_switch(&self) -> Result<tmrw_tui::Pilot, String> {
        self.pilot(crate::daemon::protocol::PILOT_SWITCH)
    }

    fn pilot_next(&self) -> Result<tmrw_tui::Pilot, String> {
        self.pilot(crate::daemon::protocol::PILOT_NEXT)
    }

    fn ticket_repos(&self, ticket: &str, repos: &[String]) -> Result<Vec<String>, String> {
        let dirs = tmrw_config::Dirs::from_env().map_err(|error| error.to_string())?;
        let paths = crate::daemon::DaemonPaths::from_dirs(&dirs, None);
        let params = serde_json::json!({
            "root": self.inner.cwd,
            "ticket": ticket,
            "repos": repos,
        });
        let answer = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|error| error.to_string())?
                .block_on(crate::daemon::sessions::call(
                    &paths,
                    crate::daemon::protocol::TICKET_REPOS,
                    params,
                ))
        })
        .join()
        .map_err(|_| "the call panicked".to_owned())??;
        Ok(answer["repos"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|repo| repo.as_str().map(str::to_owned))
            .collect())
    }

    fn launch_autonomous(&self, intention: &str) -> Result<(), String> {
        let dirs = tmrw_config::Dirs::from_env().map_err(|error| error.to_string())?;
        let paths = crate::daemon::DaemonPaths::from_dirs(&dirs, None);
        let params = serde_json::json!({ "intention": intention });
        std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|error| error.to_string())?
                .block_on(crate::daemon::sessions::call(
                    &paths,
                    crate::daemon::protocol::INTENT_LAUNCH,
                    params,
                ))
                .map(|_| ())
        })
        .join()
        .map_err(|_| "the launch panicked".to_owned())?
    }

    fn title(&self, id: &str) -> Option<String> {
        let journal = Journal::open(&self.inner.journal).ok()?;
        [TitleKind::Custom, TitleKind::Ai]
            .iter()
            .find_map(|kind| journal.title(id, *kind).ok().flatten())
    }

    fn tool_output(&self, id: &str, call: &str) -> Option<String> {
        let journal = Journal::open(&self.inner.journal).ok()?;
        journal.messages(id).ok()?.iter().rev().find_map(|row| {
            let message = serde_json::from_str::<tmrw_provider::Message>(&row.json).ok()?;
            message.content.into_iter().find_map(|block| match block {
                tmrw_provider::ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    ..
                } if tool_use_id == call => Some(content.text()),
                _ => None,
            })
        })
    }

    fn turn_messages(&self, id: &str, ordinal: usize) -> Option<Vec<tmrw_provider::Message>> {
        use tmrw_provider::{ContentBlock, Role};
        let journal = Journal::open(&self.inner.journal).ok()?;
        let mut seen = 0;
        let mut turn = Vec::new();
        let mut after = 0;
        loop {
            let page = journal.messages_page(id, after, 256).ok()?;
            let Some((last, _)) = page.last() else {
                break;
            };
            after = *last;
            for (_, row) in &page {
                let message = serde_json::from_str::<tmrw_provider::Message>(&row.json).ok()?;
                let prompts = match message.role {
                    Role::User => message
                        .content
                        .iter()
                        .filter(|block| {
                            matches!(
                                block,
                                ContentBlock::Text { .. } | ContentBlock::Image { .. }
                            )
                        })
                        .count(),
                    _ => 0,
                };
                if prompts > 0 {
                    if seen > ordinal {
                        return Some(turn);
                    }
                    seen += prompts;
                }
                if seen > ordinal {
                    turn.push(message);
                }
            }
        }
        (!turn.is_empty()).then_some(turn)
    }

    fn journal_path(&self) -> Option<String> {
        Some(self.inner.journal.display().to_string())
    }

    fn prompt_times(&self, id: &str) -> Vec<i64> {
        Journal::open(&self.inner.journal)
            .and_then(|journal| journal.prompt_times(id))
            .unwrap_or_default()
    }

    fn permission_mode_at(&self, id: &str, at_ms: i64) -> Option<String> {
        Journal::open(&self.inner.journal)
            .and_then(|journal| journal.permission_mode_at(id, at_ms))
            .ok()
            .flatten()
    }

    fn prompt_history(&self, everywhere: bool) -> Vec<tmrw_tui::PastPrompt> {
        self.inner.prompts.prompts(everywhere)
    }

    fn remember_prompt(&self, id: &str, text: &str) {
        self.inner.prompts.remember(id, text);
    }

    fn draft(&self) -> Option<String> {
        self.inner.prompts.draft()
    }

    fn save_draft(&self, text: &str) {
        self.inner.prompts.save_draft(text);
    }

    fn first_prompt(&self, id: &str, text: &str) {
        self.inner.titler.title_from(id, text);
    }

    fn open(&self, switch: Switch) -> BoxFuture<'static, Result<Opened, String>> {
        let inner = self.inner.clone();
        // The conversation on the screen ends, unless `/model` goes on with it.
        let ending = match &switch {
            Switch::New => Some("clear"),
            Switch::Resume(_) => Some("resume"),
            // The conversation goes on in the branch; the one it left stays in `/resume`.
            Switch::Branch(_) => None,
            Switch::Model(_)
            | Switch::Picked(_)
            | Switch::Sdk(_)
            | Switch::Confirmed(_)
            | Switch::Routed(_) => None,
        };
        if matches!(
            switch,
            Switch::Model(_) | Switch::Picked(_) | Switch::Sdk(_) | Switch::Confirmed(_)
        ) {
            inner
                .pinned
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
        Box::pin(async move {
            let changed = inner.model_switch(&switch)?;
            if let Some(changed) = &changed
                && !matches!(switch, Switch::Confirmed(_))
            {
                let session = inner.current().id.clone();
                let verdict =
                    super::hooks::pre_model_switch(&inner.template.hooks, &session, changed).await;
                if let Err(stop) = verdict {
                    if stop.ask
                        && let Switch::Model(name) | Switch::Picked(name) = &switch
                    {
                        *inner.asked.lock().unwrap_or_else(PoisonError::into_inner) =
                            Some(name.clone());
                    }
                    return Err(stop.message);
                }
            }
            if let Some(reason) = ending {
                let session = inner.current().id.clone();
                super::hooks::session_end(&inner.template.hooks, &session, reason).await;
            }
            // The plan reads the journal on its own connection: what the sessions queued must be
            // committed first, or a resume misses the last messages.
            inner.template.journal.flush().await;
            let prepared = {
                let inner = inner.clone();
                tokio::task::spawn_blocking(move || inner.prepare(switch))
                    .await
                    .map_err(|error| format!("cannot read the journal: {error}"))??
            };
            let Prepared {
                id,
                model,
                history,
                past,
                opening,
                start,
                left_mode,
            } = prepared;
            // `/clear` goes on in the mode of the screen, `/resume` in the one it was left in;
            // `/model` goes on with the same conversation.
            if start.is_some() {
                if let Some(left) = left_mode {
                    inner.permissions.restore(left);
                }
                inner.permissions.record_in(ModeRecord::new(
                    inner.template.journal.clone(),
                    SessionId(id.clone()),
                ));
            }
            // What the session builds when it opens (its tools) reads the model: tell it first.
            inner.active.use_model(&model);
            let core = inner.template.core(&model, opening);
            let core = match (start, changed) {
                (Some(start), _) => core.with_session_start(start),
                (None, Some(changed)) => core.with_model_switch(changed),
                (None, None) => core,
            };
            let (commands, events) = core.open(SessionId(id.clone()), history);
            // A session that is not the one on the screen takes its place in the directory.
            let events = if start.is_some() {
                crate::peers::publish_session(
                    SessionId(id.clone()),
                    std::path::PathBuf::from(&inner.cwd),
                    inner.journal.clone(),
                    inner.permissions.mode().name(),
                    &commands,
                    events,
                )
                .0
            } else {
                events
            };
            let events = Switcher {
                inner: inner.clone(),
            }
            .watch(events);
            let left = std::mem::replace(
                &mut *inner.current(),
                Current {
                    id: id.clone(),
                    model: model.clone(),
                },
            );
            // `/clear` and `/resume` leave a conversation that nobody reads any more: its
            // monitors stop rather than hold events for it.
            if left.id != id {
                inner.shells.stop_monitors(&left.id);
            }
            Ok(Opened {
                header: Header {
                    effort: inner.template.framing.effort(&model),
                    model,
                    session_id: id,
                    permission_mode: inner.permissions.mode().name().to_owned(),
                    cwd: inner.cwd.clone(),
                },
                past,
                commands,
                events,
            })
        })
    }
}

fn entry(summary: &SessionSummary) -> SessionEntry {
    let title = summary
        .custom_title
        .clone()
        .or_else(|| summary.ai_title.clone())
        .unwrap_or_else(|| match title(&summary.opening) {
            none if none == NO_TEXT => summary.id.chars().take(8).collect(),
            title => title,
        });
    SessionEntry {
        id: summary.id.clone(),
        title,
        last_active_ms: summary.last_message_ms,
        pr: summary.pr,
    }
}

/// The arguments of `/branch [--turns N] [name]`: the prompts to keep, and the name.
fn branch_args(args: &str) -> (Option<usize>, &str) {
    let args = args.trim();
    let Some(rest) = args.strip_prefix("--turns") else {
        return (None, args);
    };
    let rest = rest.trim_start();
    let (number, name) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    match number.parse() {
        Ok(turns) => (Some(turns), name.trim()),
        Err(_) => (None, args),
    }
}

/// What the user first asked: the first line of the first message that is not the project context
/// nor a note of the client, cut to a line of the selector.
fn title(opening: &[String]) -> String {
    opening
        .iter()
        .filter_map(|json| serde_json::from_str::<Vec<ContentBlock>>(json).ok())
        .flatten()
        .find_map(|block| match block {
            ContentBlock::Text { text, .. }
                if !Instructions::is_context(&text) && !Environment::is_environment(&text) =>
            {
                text.lines()
                    .map(str::trim)
                    .find(|line| !line.is_empty() && !line.starts_with("[tmrw]"))
                    .map(str::to_owned)
            }
            _ => None,
        })
        .map_or_else(
            || NO_TEXT.to_owned(),
            |line| {
                let mut chars = line.chars();
                let head: String = chars.by_ref().take(TITLE).collect();
                if chars.next().is_some() {
                    format!("{head}…")
                } else {
                    head
                }
            },
        )
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn text(text: &str) -> String {
        json!([{ "type": "text", "text": text }]).to_string()
    }

    #[test]
    fn the_title_is_the_first_prompt_without_the_context_nor_the_notes() {
        let context = "<system-reminder>\nAs you answer the user's questions, you can use the \
                       following context:\n# claudeMd\nproject rules";
        assert!(Instructions::is_context(context));
        let opening = [
            text(context),
            text("[tmrw] The user ran /undo.\n\n  fix the build\nthen more"),
        ];

        assert_eq!(title(&opening), "fix the build");
        assert_eq!(title(&[]), "(no text)");
        assert_eq!(title(&["not json".to_owned()]), "(no text)");
    }

    fn framing(effort: Option<Effort>) -> Framing {
        Framing {
            profiles: ProfileRule::new(None, false),
            system: SystemPrompt::new(None, "/work", vec!["MCP note".to_owned()]),
            effort,
            settings: Default::default(),
            reasoning: Default::default(),
        }
    }

    #[test]
    fn the_layer_and_the_default_effort_follow_the_model_of_the_session() {
        let default = framing(None);
        let layer = Profile::of("gpt-5.2").system_layer();
        assert!(!layer.is_empty());

        let before = default.system("claude-sonnet-4-5", Opening::Environment);
        let after = default.system("gpt-5.2", Opening::Environment);

        assert!(!before.contains(layer), "{before}");
        assert!(after.contains(layer), "{after}");
        for system in [&before, &after] {
            assert!(!system.contains("Working directory"), "{system}");
            assert!(system.ends_with("\n\nMCP note"), "{system}");
        }
        assert_eq!(default.effort("claude-sonnet-4-5"), None);
        assert_eq!(default.effort("gpt-5.2"), Some(Effort::Medium));
        assert_eq!(
            framing(Some(Effort::High)).effort("gpt-5.2"),
            Some(Effort::High),
            "what the user asked for wins"
        );
    }

    #[test]
    fn the_version_of_the_prompt_names_the_core_and_the_layer_of_the_family_not_what_is_appended() {
        let default = framing(None);
        let claude = default.prompt_version("claude-sonnet-4-5");
        let gpt = default.prompt_version("gpt-5.2");
        assert!(
            claude.starts_with("core-") && claude.contains("/claude-"),
            "{claude}"
        );
        assert!(gpt.contains("/gpt-"), "{gpt}");
        assert_eq!(claude.split('/').next(), gpt.split('/').next(), "one core");
        assert_eq!(claude, default.prompt_version("claude-opus-5-5"));
        let other_note = Framing {
            system: SystemPrompt::new(None, "/elsewhere", vec!["other".to_owned()]),
            ..framing(None)
        };
        assert_eq!(other_note.prompt_version("claude-sonnet-4-5"), claude);

        let custom = Framing {
            system: SystemPrompt::new(Some("Be a pirate.".to_owned()), "/work", Vec::new()),
            ..framing(None)
        };
        assert_eq!(
            custom.prompt_version("gpt-5.2"),
            format!("custom-{}", fingerprint("Be a pirate."))
        );
        assert_eq!(fingerprint(""), "811c9dc5");
        assert_eq!(fingerprint("a"), "e40c292c");
    }

    #[test]
    fn a_session_journaled_before_the_environment_block_keeps_the_directory_in_its_system() {
        let prompt = SystemPrompt::new(None, "/work", vec!["MCP note".to_owned()]);
        let layer = ProfileRule::new(None, false)
            .of("claude-sonnet-4-5")
            .system_layer();

        // The bytes the system prompt had before the environment block.
        assert_eq!(
            prompt.render(layer, Opening::SystemSuffix),
            format!(
                "{}\n\nWorking directory: /work\n\nMCP note",
                super::super::DEFAULT_SYSTEM
            )
        );
        assert!(
            !prompt
                .render(layer, Opening::Environment)
                .contains("Working directory")
        );
    }

    #[test]
    fn a_system_prompt_of_the_user_replaces_the_base_and_the_layer_for_every_model() {
        let prompt = SystemPrompt::new(Some("Be brief.".into()), "/work", vec!["extra".into()]);

        for model in ["claude-sonnet-4-5", "gpt-5.2"] {
            let layer = ProfileRule::new(None, false).of(model).system_layer();
            for opening in [Opening::Environment, Opening::SystemSuffix] {
                assert_eq!(prompt.render(layer, opening), "Be brief.\n\nextra");
            }
        }
    }

    #[test]
    fn the_profile_rule_decides_the_family_as_the_session_started() {
        let local = ProfileRule::new(None, true);
        assert_eq!(local.of("qwen3").family(), Family::Local);
        assert_eq!(local.of("qwen3").fetch_model(), None);

        let chosen = ProfileRule::new(Some(OPENAI), false);
        assert_eq!(chosen.of("my-model").family(), Family::Gpt);

        let by_name = ProfileRule::new(None, false);
        assert_eq!(by_name.of("gpt-5.2").family(), Family::Gpt);
        assert_eq!(by_name.of("claude-opus-4-5").family(), Family::Claude);
    }

    #[test]
    fn the_active_model_gives_the_profile_of_the_model_it_was_told() {
        let active = ActiveModel::new(ProfileRule::new(None, false), "claude-opus-4-5".into());
        let shared = active.clone();
        assert_eq!(active.current().profile.family(), Family::Claude);

        shared.use_model("gpt-5.2");

        let now = active.current();
        assert_eq!(now.model, "gpt-5.2");
        assert_eq!(now.profile.family(), Family::Gpt);
    }

    #[test]
    fn a_long_title_is_cut() {
        let long = "x".repeat(200);

        let title = title(&[text(&long)]);

        assert_eq!(title.chars().count(), TITLE + 1);
        assert!(title.ends_with('…'));
    }

    #[test]
    fn at_a_frontier_the_router_moves_only_on_learned_odds() {
        let candidates = vec![
            ("claude-opus-4-5".to_owned(), None),
            ("claude-haiku-4-5".to_owned(), None),
        ];
        let (decision, switch) = frontier_route("claude-opus-4-5", None, &candidates, &[]).unwrap();
        assert!(!switch, "{}", decision.calculation);
        let learned = [tmrw_core::CellTally {
            cell: tmrw_core::RouteCell {
                step: tmrw_core::StepKind::FirstAttempt,
                model: "claude-haiku-4-5".into(),
                effort: None,
            },
            successes: 60,
            failures: 1,
        }];
        let (decision, switch) =
            frontier_route("claude-opus-4-5", None, &candidates, &learned).unwrap();
        assert!(switch);
        assert_eq!(decision.chosen.model, "claude-haiku-4-5");
        assert_eq!(decision.calculation["model_switch"], true);
    }

    #[test]
    fn the_models_offered_are_the_ones_of_the_provider() {
        assert!(
            catalog(ANTHROPIC)
                .iter()
                .all(|name| route(name) == ANTHROPIC)
        );
        assert!(catalog(OPENAI).iter().all(|name| route(name) == OPENAI));
        assert!(catalog(GEMINI).iter().all(|name| route(name) == GEMINI));
        assert!(catalog(COMPAT).is_empty());
    }
}
