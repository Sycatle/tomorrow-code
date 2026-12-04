//! Hooks at the exact protocol of Claude Code (ADR 0005): the `hooks` of the settings files,
//! their matchers and `if` conditions, their handlers, and what the answers of the hooks of one
//! event decide together.
//!
//! A hook runs with the user's own rights, out of the sandbox, as in Claude Code: whoever
//! assembles the hooks decides which settings files are trusted to define them.

mod callback;
mod command;
mod config;
mod event;
mod handler;
mod http;
mod inbox;
mod judge;
mod matcher;
mod mcp;
mod model;
mod observe;
mod outcome;
mod reply;
mod spill;
mod update;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use serde_json::{Map, Value};
use tmrw_policy::Policy;

pub use callback::HostCaller;
pub use config::{HookSet, Origin, Plugin};
pub use event::HookEvent;
pub use judge::{Judge, Judgement};
pub use mcp::McpCaller;
pub use observe::{HookLine, HookObserver, HookStatus, RunOutcome};
pub use outcome::{Outcome, RequestVerdict, SwitchVerdict, ToolVerdict};
pub use update::{PermissionUpdate, RuleBehavior};

use config::{Group, Hook, Mode};
use handler::{Call, Launch, Response};
use inbox::Inbox;
use spill::Spill;

/// The permission mode of a conversation when a hook fires: it changes while the session runs,
/// and a subagent's may not be the main conversation's.
pub trait ModeSource: Send + Sync {
    /// `default`, `plan`, `acceptEdits`, `auto`, `dontAsk` or `bypassPermissions`: the mode of
    /// `conversation`, the session or one of its subagents, or of the main conversation when the
    /// hook is fired for none.
    fn permission_mode(&self, conversation: Option<&str>) -> &'static str;
}

/// What gives hooks a conversation as a `.jsonl` file in the format of Claude Code's transcripts,
/// for `transcript_path` and `agent_transcript_path`.
pub trait Transcripts: Send + Sync {
    /// The file of conversation `session` (the main one's id or a subagent's), brought up to
    /// date; `None` when it cannot be written.
    fn path(&self, session: &str) -> Option<PathBuf>;
}

/// What keeps the title a hook gives a session (`sessionTitle`).
pub trait SessionTitles: Send + Sync {
    fn retitle(&self, session: &str, title: &str);
}

/// Where the hooks of a session run, and what every hook input says of the session.
#[derive(Clone)]
pub struct HookEnv {
    /// The working directory of the hooks, and their `cwd`.
    pub cwd: PathBuf,
    /// `CLAUDE_PROJECT_DIR`: the project root the session started in.
    pub project_dir: PathBuf,
    /// Where an output over the cap is saved.
    pub spill_dir: PathBuf,
    /// What writes the conversations hooks read by `transcript_path`.
    pub transcript: Option<Arc<dyn Transcripts>>,
    /// What keeps the `sessionTitle` of `UserPromptSubmit` and `SessionStart` hooks.
    pub titles: Option<Arc<dyn SessionTitles>>,
    /// `CLAUDE_ENV_FILE`: where hooks write the variables of later Bash commands.
    pub env_file: Option<PathBuf>,
    /// `permission_mode`; absent when nothing tells it.
    pub mode: Option<Arc<dyn ModeSource>>,
    /// How many times in a row `Stop` hooks may send the model back to work
    /// (`CLAUDE_CODE_STOP_HOOK_BLOCK_CAP`).
    pub stop_continuations: u32,
    /// What evaluates `prompt` and `agent` hooks; without it they fail.
    pub judge: Option<Arc<dyn Judge>>,
    /// What calls the MCP tools of `mcp_tool` hooks; without it they fail.
    pub mcp: Option<Arc<dyn McpCaller>>,
    /// What hears each hook run start and end; nothing is said of them without it.
    pub observer: Option<Arc<dyn HookObserver>>,
    /// The sandbox's network gate, asked before an HTTP hook connects, as the proxy asks it for
    /// a command; absent without a sandbox.
    pub network: Option<Arc<dyn tmrw_sandbox::Gate>>,
}

/// The default of [`HookEnv::stop_continuations`], as in Claude Code.
pub const STOP_CONTINUATIONS: u32 = 8;

/// One occurrence of an event: its input JSON, the value its matchers filter, and the call its
/// `if` conditions look at. The engine adds the fields every input carries about the session.
#[derive(Debug, Clone)]
pub struct Fire {
    event: HookEvent,
    /// The conversation so far, which the model hooks of `Stop` and `SubagentStop` judge.
    transcript: Option<String>,
    /// The directory of the call, when it is not where the session started.
    cwd: Option<String>,
    /// The conversation it happens in, whose skills' or agent's hooks join those of the session.
    scope: Option<String>,
    target: Option<String>,
    call: Option<(String, Value)>,
    input: Map<String, Value>,
}

impl Fire {
    /// An occurrence of `event` in session `session_id`.
    pub fn new(event: HookEvent, session_id: &str) -> Self {
        let mut input = Map::new();
        input.insert("session_id".into(), session_id.into());
        input.insert("hook_event_name".into(), event.name().into());
        Self {
            event,
            transcript: None,
            cwd: None,
            scope: None,
            target: None,
            call: None,
            input,
        }
    }

    /// The value the matchers of the event filter: the source of a session, the type of a
    /// notification...
    pub fn target(mut self, value: impl Into<String>) -> Self {
        self.target = Some(value.into());
        self
    }

    /// A tool event: `tool_name` and `tool_input`, which the matchers and `if` conditions read.
    pub fn tool_call(mut self, tool: &str, input: &Value) -> Self {
        self.input.insert("tool_name".into(), tool.into());
        self.input.insert("tool_input".into(), input.clone());
        self.target = Some(tool.to_owned());
        self.call = Some((tool.to_owned(), input.clone()));
        self
    }

    /// The conversation so far, for the model hooks that judge it; no input carries it.
    pub fn transcript(mut self, transcript: String) -> Self {
        self.transcript = Some(transcript);
        self
    }

    /// The directory the event happens in, which `cwd` says: where the session's shell is.
    pub fn cwd(mut self, cwd: &std::path::Path) -> Self {
        self.cwd = Some(cwd.display().to_string());
        self
    }

    /// The conversation the event happens in: the main one's session id, or a subagent's id.
    /// The hooks that [`Hooks::scope`] gave it run too.
    pub fn scope(mut self, scope: &str) -> Self {
        self.scope = Some(scope.to_owned());
        self
    }

    /// Adds a field of the event's own input.
    pub fn field(mut self, key: &str, value: impl Into<Value>) -> Self {
        self.input.insert(key.to_owned(), value.into());
        self
    }

    /// `PreToolUse:Bash`, `SessionStart:startup`, `Stop`.
    fn name(&self) -> String {
        match &self.target {
            Some(target) => format!("{}:{target}", self.event.name()),
            None => self.event.name().to_owned(),
        }
    }
}

struct Engine {
    set: HookSet,
    /// The hooks of the skills a conversation invoked, or of the agent it is, by conversation.
    scopes: Mutex<HashMap<String, Vec<Group>>>,
    /// Some conversation has hooks of its own: only then are `scopes` looked at.
    any_scoped: AtomicBool,
    observer: Option<Arc<dyn HookObserver>>,
    /// What background hooks answered, for the next turn of their session.
    inbox: Inbox,
    /// What the runs told the person, until the host shows it.
    notices: Mutex<Vec<String>>,
    /// Whether the end of a background run is told the person too (verbose mode).
    tell_background: AtomicBool,
    stop_continuations: u32,
    transcripts: Option<Arc<dyn Transcripts>>,
    titles: Option<Arc<dyn SessionTitles>>,
    cwd: String,
    mode: Option<Arc<dyn ModeSource>>,
    /// The files that hooks asked `FileChanged` to watch with `watchPaths`, the last list given.
    watched: Mutex<Vec<PathBuf>>,
    /// Evaluates the `if` conditions in the workspace of the session.
    conditions: Policy,
    launch: Launch,
    spill: Spill,
    /// Reads the skills and commands again, after a `SessionStart` hook's `reloadSkills`.
    skill_reload: OnceLock<Box<dyn Fn() + Send + Sync>>,
    /// Lists the work in flight in the background, for `background_tasks` of `Stop`.
    background: OnceLock<Box<dyn Fn() -> Vec<Value> + Send + Sync>>,
    /// Lists the scheduled prompts of the session, for `session_crons` of `Stop`.
    session_crons: OnceLock<Box<dyn Fn() -> Vec<Value> + Send + Sync>>,
}

/// The hooks of a session. Cheap to clone; the default has none.
#[derive(Clone, Default)]
pub struct Hooks(Option<Arc<Engine>>);

impl std::fmt::Debug for Hooks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Hooks").field(&self.0.is_some()).finish()
    }
}

impl Hooks {
    /// `conditions` is a policy of the session's workspace: the `if` fields are permission rules.
    /// A set that `disableAllHooks` turns off, or that holds no hook, runs nothing.
    pub fn new(set: HookSet, env: HookEnv, conditions: Policy) -> Self {
        if set.disabled() || (set.is_empty() && !set.scoped()) {
            return Self::default();
        }
        let launch = Launch {
            cwd: env.cwd.clone(),
            env: std::iter::once((
                "CLAUDE_PROJECT_DIR".into(),
                env.project_dir.display().to_string(),
            ))
            .chain(
                env.env_file
                    .iter()
                    .map(|file| ("CLAUDE_ENV_FILE".into(), file.display().to_string())),
            )
            .collect(),
            http_urls: set.http_urls().map(<[String]>::to_vec),
            http_env: set.http_env().map(<[String]>::to_vec),
            judge: env.judge,
            mcp: env.mcp,
            network: env.network,
        };
        Self(Some(Arc::new(Engine {
            set,
            scopes: Mutex::default(),
            any_scoped: AtomicBool::new(false),
            observer: env.observer.clone(),
            inbox: Inbox::default(),
            notices: Mutex::default(),
            tell_background: AtomicBool::new(false),
            stop_continuations: env.stop_continuations,
            transcripts: env.transcript,
            titles: env.titles,
            cwd: env.cwd.display().to_string(),
            mode: env.mode,
            watched: Mutex::default(),
            conditions,
            launch,
            spill: Spill::new(env.spill_dir),
            skill_reload: OnceLock::new(),
            background: OnceLock::new(),
            session_crons: OnceLock::new(),
        })))
    }

    /// What reads the skills and commands again when a `SessionStart` hook answers
    /// `reloadSkills: true`; the first one given stays.
    pub fn on_reload_skills(&self, reload: impl Fn() + Send + Sync + 'static) {
        if let Some(engine) = &self.0 {
            let _ = engine.skill_reload.set(Box::new(reload));
        }
    }

    /// What lists the background work in flight (commands, monitors, subagents), each in the
    /// form of Claude Code's `background_tasks` entries; the first one given stays.
    pub fn on_background_tasks(&self, list: impl Fn() -> Vec<Value> + Send + Sync + 'static) {
        if let Some(engine) = &self.0 {
            let _ = engine.background.set(Box::new(list));
        }
    }

    /// What lists the scheduled prompts of the session, each as an entry of `session_crons`;
    /// the first one given stays.
    pub fn on_session_crons(&self, list: impl Fn() -> Vec<Value> + Send + Sync + 'static) {
        if let Some(engine) = &self.0 {
            let _ = engine.session_crons.set(Box::new(list));
        }
    }

    /// `session_crons` of `Stop`: the scheduled prompts, an empty array when none is.
    pub fn session_crons(&self) -> Value {
        let crons = self
            .0
            .as_ref()
            .and_then(|engine| engine.session_crons.get())
            .map_or_else(Vec::new, |list| list());
        Value::Array(crons)
    }

    /// `background_tasks` of `Stop`: the work in flight, an empty array when none is.
    pub fn background_tasks(&self) -> Value {
        let tasks = self
            .0
            .as_ref()
            .and_then(|engine| engine.background.get())
            .map_or_else(Vec::new, |list| list());
        Value::Array(tasks)
    }

    /// How many times in a row `Stop` hooks may send the model back to work.
    pub fn stop_continuations(&self) -> u32 {
        self.0
            .as_ref()
            .map_or(STOP_CONTINUATIONS, |engine| engine.stop_continuations)
    }

    /// Whether a hook of `event` judges the conversation: only then is it worth writing out
    /// ([`Fire::transcript`]).
    pub fn wants_transcript(&self, event: HookEvent) -> bool {
        self.0.as_ref().is_some_and(|engine| {
            engine.any_group(|group| {
                group.event == event
                    && group
                        .hooks
                        .iter()
                        .any(|hook| hook.handler.reads_transcript())
            })
        })
    }

    /// Keeps `text`, what hooks fired outside a turn said (the `systemMessage` of
    /// `DirectoryAdded`), for the model of `session`: it reaches it with its next call, as what
    /// a background hook answered.
    pub fn hold(&self, session: &str, text: String) {
        if let Some(engine) = &self.0 {
            engine.inbox.keep(session, text);
        }
    }

    /// What the background hooks of `session` answered since the last call, as text for the
    /// model.
    pub fn take_late(&self, session: &str) -> Vec<String> {
        self.0
            .as_ref()
            .map_or_else(Vec::new, |engine| engine.inbox.take(session))
    }

    /// `/hooks`: the hooks by event and matcher, each with its source, as text.
    pub fn describe(&self) -> String {
        let Some(engine) = &self.0 else {
            return "No hooks configured.".to_owned();
        };
        let mut lines = Vec::new();
        for group in engine.set.groups() {
            for hook in &group.hooks {
                let source = match &hook.origin {
                    Origin::Settings(source) => match source {
                        tmrw_policy::Source::User => "user".to_owned(),
                        tmrw_policy::Source::Project => "project".to_owned(),
                        tmrw_policy::Source::Local => "local".to_owned(),
                        tmrw_policy::Source::Cli => "session".to_owned(),
                    },
                    Origin::Plugin(id) => format!("plugin {id}"),
                    Origin::Skill(name) => format!("skill {name}"),
                    Origin::Agent(name) => format!("agent {name}"),
                };
                lines.push((
                    group.event.name(),
                    format!(
                        "  {} [{source}] {}",
                        group.matcher.describe(),
                        hook.handler.label()
                    ),
                ));
            }
        }
        if lines.is_empty() {
            return "No hooks configured.".to_owned();
        }
        lines.sort_by_key(|(event, _)| *event);
        let mut text = String::from("Hooks");
        let mut last = "";
        for (event, line) in &lines {
            if *event != last {
                text.push_str(&format!("\n\n{event}"));
                last = event;
            }
            text.push_str(&format!("\n{line}"));
        }
        text
    }

    /// Tells the person, among the notices, when a background hook ends: Claude Code does in
    /// verbose mode.
    pub fn tell_background(&self, on: bool) {
        if let Some(engine) = &self.0 {
            engine.tell_background.store(on, Ordering::Relaxed);
        }
    }

    /// What hook runs told the person since the last time (`systemMessage`, non-blocking errors,
    /// a tool event's `continue: false`), taken: the host shows them.
    pub fn take_notices(&self) -> Vec<String> {
        self.0.as_ref().map_or_else(Vec::new, |engine| {
            std::mem::take(
                &mut *engine
                    .notices
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner),
            )
        })
    }

    /// Whether some hook is an `asyncRewake` one, which may wake an idle session.
    pub fn rewakes(&self) -> bool {
        self.0.as_ref().is_some_and(|engine| {
            engine.any_group(|group| {
                group
                    .hooks
                    .iter()
                    .any(|hook| hook.mode == Mode::AsyncRewake)
            })
        })
    }

    /// Resolves once an `asyncRewake` hook of `session` exited 2; never without hooks.
    pub async fn woken(&self, session: &str) {
        match &self.0 {
            Some(engine) => engine.inbox.woken(session).await,
            None => std::future::pending().await,
        }
    }

    /// Whether some hook is configured for `event`: when none is, firing it costs nothing and
    /// its input need not be built.
    pub fn listens(&self, event: HookEvent) -> bool {
        self.0
            .as_ref()
            .is_some_and(|engine| engine.any_group(|group| group.event == event))
    }

    /// The files `FileChanged` hooks watch: the names their matchers give, in the session's
    /// directory, then the absolute paths hooks gave in `watchPaths`. Empty without such hooks.
    pub fn watched_files(&self) -> Vec<PathBuf> {
        let Some(engine) = &self.0 else {
            return Vec::new();
        };
        if !self.listens(HookEvent::FileChanged) {
            return Vec::new();
        }
        let named = engine
            .set
            .groups()
            .iter()
            .filter(|group| group.event == HookEvent::FileChanged)
            .flat_map(|group| group.matcher.watched())
            .map(|name| PathBuf::from(&engine.cwd).join(name));
        let given = engine
            .watched
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let mut files = Vec::new();
        for file in named.chain(given) {
            if !files.contains(&file) {
                files.push(file);
            }
        }
        files
    }

    /// Adds `set`, the hooks of a skill or an agent, to the conversation `scope`: they run on
    /// its events until [`Self::unscope`]. A hook it already has is not added twice. Without
    /// hooks (`disableAllHooks`), nothing runs.
    pub fn scope(&self, scope: &str, set: HookSet) {
        let Some(engine) = &self.0 else {
            return;
        };
        let mut scopes = engine.lock_scopes();
        let groups = scopes.entry(scope.to_owned()).or_default();
        for mut group in set.into_groups() {
            group.hooks.retain(|hook| {
                !groups.iter().any(|known| {
                    known.event == group.event
                        && known.matcher.same(&group.matcher)
                        && known.hooks.iter().any(|old| {
                            old.handler.key() == hook.handler.key()
                                && old.condition == hook.condition
                                && old.origin == hook.origin
                        })
                })
            });
            if !group.hooks.is_empty() {
                groups.push(group);
            }
        }
        engine.any_scoped.store(true, Ordering::Release);
    }

    /// Ends what [`Self::scope`] gave the conversation `scope`: its agent finished.
    pub fn unscope(&self, scope: &str) {
        if let Some(engine) = &self.0 {
            engine.lock_scopes().remove(scope);
        }
    }

    /// Runs the hooks that `fire` matches, all at once, and reads their answers in the order of
    /// the configuration.
    pub async fn fire(&self, fire: Fire) -> Outcome {
        let name = fire.name();
        let mut outcome = Outcome::new(fire.event, name.clone());
        let Some(engine) = &self.0 else {
            return outcome;
        };
        let hooks = engine.matching(&fire);
        if hooks.is_empty() {
            return outcome;
        }
        let mut input = fire.input;
        let written = |session: &str| {
            engine
                .transcripts
                .as_ref()
                .and_then(|transcripts| transcripts.path(session))
                .map_or_else(String::new, |path| path.display().to_string())
        };
        let main = input
            .get("session_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        input.insert("transcript_path".into(), written(&main).into());
        if fire.event == HookEvent::SubagentStop
            && let Some(agent) = input.get("agent_id").and_then(Value::as_str)
        {
            let path = written(agent);
            input.insert("agent_transcript_path".into(), path.into());
        }
        let cwd = fire.cwd.unwrap_or_else(|| engine.cwd.clone());
        input.insert("cwd".into(), cwd.into());
        let scope = fire.scope;
        if let Some(mode) = &engine.mode
            && fire.event.carries_permission_mode()
        {
            let mode = mode.permission_mode(scope.as_deref());
            input.insert("permission_mode".into(), mode.into());
        }
        let session = input
            .get("session_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let subagent = scope.as_deref().is_some_and(|scope| scope != session);
        let input = Value::Object(input).to_string();
        let transcript = fire.transcript;
        let event = fire.event;
        let (background, blocking): (Vec<_>, Vec<_>) = hooks
            .into_iter()
            .partition(|hook| hook.mode != Mode::Blocking);
        for hook in background {
            engine.detach(
                hook,
                input.clone(),
                event,
                &name,
                (&session, scope.as_deref()),
            );
        }
        let ids = blocking
            .iter()
            .map(|_| engine.observer.as_ref().map(|_| observe::run_id()))
            .collect::<Vec<_>>();
        if let Some(observer) = &engine.observer {
            for (id, hook) in ids.iter().zip(&blocking) {
                let Some(id) = id else { continue };
                observer.observe(HookLine::Started {
                    id: id.clone(),
                    name: name.clone(),
                    event,
                    status: hook.status.clone(),
                });
            }
        }
        let lives = ids
            .iter()
            .map(|id| {
                let (observer, id) = engine.observer.clone().zip(id.clone())?;
                Some(observe::Live::new(observer, id, name.clone(), event))
            })
            .collect::<Vec<_>>();
        let runs = blocking.iter().zip(&lives).map(|(hook, live)| {
            let timeout = hook.timeout.unwrap_or(hook.handler.default_timeout(event));
            let (input, transcript, launch) = (&input, transcript.as_deref(), &engine.launch);
            async move {
                let report = |out: &str, err: &str| {
                    if let Some(live) = live {
                        live.report(out, err);
                    }
                };
                let call = Call {
                    input,
                    transcript,
                    subagent,
                    progress: live.as_ref().map(|_| handler::Progress(&report)),
                };
                tokio::time::timeout(timeout, hook.handler.run(call, launch))
                    .await
                    .unwrap_or(Response::TimedOut)
            }
        });
        let responses = futures::future::join_all(runs).await;
        for (((hook, response), id), live) in blocking.iter().zip(responses).zip(ids).zip(&lives) {
            if let (Some(observer), Some(id)) = (&engine.observer, id) {
                let told = live.as_ref().is_some_and(observe::Live::was_told);
                observe::finish(observer.as_ref(), id, name.clone(), event, &response, told);
            }
            if hook.once
                && let Some(scope) = &scope
                && matches!(response, Response::Exited { code: Some(0), .. })
            {
                engine.forget(scope, hook);
            }
            let label = hook.handler.label();
            let block_on_failure = hook.block_on_failure && event.honors_on_failure();
            let reply = reply::read(event, response, label, block_on_failure);
            outcome.absorb(label, reply, &engine.spill);
        }
        let notices = outcome.notices();
        if !notices.is_empty() {
            engine
                .notices
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .extend(notices);
        }
        if let (Some(titles), Some(title)) = (&engine.titles, outcome.session_title()) {
            titles.retitle(&session, title);
        }
        if outcome.reloads_skills()
            && let Some(reload) = engine.skill_reload.get()
        {
            reload();
        }
        if let Some(paths) = outcome.watch_paths() {
            *engine
                .watched
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = paths
                .iter()
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .collect();
        }
        outcome
    }
}

impl Engine {
    /// The hooks of the groups whose matcher takes the occurrence and whose `if` covers its call.
    /// A handler that several settings files define runs once.
    fn matching(&self, fire: &Fire) -> Vec<Hook> {
        let mut seen = HashSet::new();
        let scoped = match &fire.scope {
            Some(scope) if self.any_scoped.load(Ordering::Acquire) => {
                self.lock_scopes().get(scope).cloned().unwrap_or_default()
            }
            _ => Vec::new(),
        };
        self.set
            .groups()
            .iter()
            .chain(&scoped)
            .filter(|group| group.event == fire.event)
            .filter(|group| group.matcher.matches(fire.target.as_deref()))
            .flat_map(|group| group.hooks.iter())
            .filter(|hook| hook.handler.runs(fire.event, &self.launch))
            .filter(|hook| match &hook.condition {
                None => true,
                Some(_) if !fire.event.reads_if() => false,
                Some(rule) => fire
                    .call
                    .as_ref()
                    .is_some_and(|(tool, input)| self.conditions.covers(rule, tool, input)),
            })
            .filter(|hook| {
                // A plugin's copy of a handler stays apart from the settings' own.
                let key = match &hook.origin {
                    Origin::Settings(_) => {
                        format!("{}\0{:?}", hook.handler.key(), hook.condition)
                    }
                    Origin::Plugin(id) | Origin::Skill(id) | Origin::Agent(id) => {
                        format!("{id}\0{}\0{:?}", hook.handler.key(), hook.condition)
                    }
                };
                seen.insert(key)
            })
            .cloned()
            .collect()
    }

    fn lock_scopes(&self) -> std::sync::MutexGuard<'_, HashMap<String, Vec<Group>>> {
        self.scopes.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether a group of the session, or of a conversation's skills or agent, passes `test`.
    fn any_group(&self, test: impl Fn(&Group) -> bool) -> bool {
        self.set.groups().iter().any(&test)
            || (self.any_scoped.load(Ordering::Acquire)
                && self.lock_scopes().values().flatten().any(test))
    }

    /// Removes `hook`, a `once` one that ran, from the conversation `scope`.
    fn forget(&self, scope: &str, hook: &Hook) {
        if let Some(groups) = self.lock_scopes().get_mut(scope) {
            for group in groups.iter_mut() {
                group
                    .hooks
                    .retain(|kept| !Arc::ptr_eq(&kept.handler, &hook.handler));
            }
            groups.retain(|group| !group.hooks.is_empty());
        }
    }

    /// Starts a background hook: nothing waits for it, and its answer decides nothing. What it
    /// says reaches `session` on its next turn, and an `asyncRewake` hook that exits 2 wakes it.
    /// Its `timeout` still ends it, so that none outlives its welcome.
    fn detach(
        self: &Arc<Self>,
        hook: Hook,
        input: String,
        event: HookEvent,
        name: &str,
        (session, scope): (&str, Option<&str>),
    ) {
        let engine = self.clone();
        let timeout = hook.timeout.unwrap_or(hook.handler.default_timeout(event));
        let subagent = scope.is_some_and(|scope| scope != session);
        let (name, session) = (name.to_owned(), session.to_owned());
        let scope = scope.filter(|_| hook.once).map(str::to_owned);
        let id = self.observer.as_ref().map(|observer| {
            let id = observe::run_id();
            observer.observe(HookLine::Started {
                id: id.clone(),
                name: name.clone(),
                event,
                status: hook.status.clone(),
            });
            id
        });
        let live = self
            .observer
            .clone()
            .zip(id.clone())
            .map(|(observer, id)| observe::Live::new(observer, id, name.clone(), event));
        tokio::spawn(async move {
            let report = |out: &str, err: &str| {
                if let Some(live) = &live {
                    live.report(out, err);
                }
            };
            let call = Call {
                input: &input,
                transcript: None,
                subagent,
                progress: live.as_ref().map(|_| handler::Progress(&report)),
            };
            let run = hook.handler.run(call, &engine.launch);
            let response = tokio::time::timeout(timeout, run)
                .await
                .unwrap_or(Response::TimedOut);
            if let (Some(observer), Some(id)) = (&engine.observer, id) {
                let told = live.as_ref().is_some_and(observe::Live::was_told);
                observe::finish(observer.as_ref(), id, name.clone(), event, &response, told);
            }
            if engine.tell_background.load(Ordering::Relaxed) {
                let end = match &response {
                    Response::Exited { code: Some(0), .. } => "completed".to_owned(),
                    Response::Exited {
                        code: Some(code), ..
                    } => format!("failed with exit code {code}"),
                    Response::Exited { code: None, .. } => "was killed".to_owned(),
                    Response::Failed(error) => format!("failed: {error}"),
                    Response::TimedOut => "timed out".to_owned(),
                };
                engine
                    .notices
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(format!("Async hook {name} {end}"));
            }
            if !matches!(response, Response::TimedOut) {
                if let Some(scope) = &scope
                    && matches!(response, Response::Exited { code: Some(0), .. })
                {
                    engine.forget(scope, &hook);
                }
                let rewake = hook.mode == Mode::AsyncRewake;
                engine
                    .inbox
                    .deliver(&session, &name, response, rewake, &engine.spill);
            }
        });
    }
}

#[cfg(test)]
mod tests;
