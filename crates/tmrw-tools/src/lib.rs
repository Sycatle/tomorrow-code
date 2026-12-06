//! Core tools, MCP client (rmcp), code mode (rquickjs), lazy LSP, shadow git (ADR 0005, 0007).
//!
//! The core tools carry Claude Code's names and input schemas. Read, Edit, Write and
//! [`ApplyPatch`], which the GPT family uses in place of Edit and Write, share one [`FileState`]
//! per session.

mod advisor;
mod agent_memory;
mod agent_runs;
mod announcer;
mod apply_patch;
mod approval;
mod artifact;
mod ask;
mod bash;
mod checkpoints;
mod cron;
mod deferred;
mod edit;
mod edit_diff;
mod file_tree;
mod files;
mod glob;
mod grep;
mod isolation;
mod list_agents;
mod lsp;
mod media;
mod monitor;
mod notebook;
mod notify;
mod output_cap;
mod outputs;
mod plugin;
mod progress;
mod read;
mod refusal;
mod repl;
mod report_findings;
mod request_effort;
mod review;
pub mod security;
mod send_message;
mod shadow;
mod shell;
mod skill;
mod structured_output;
mod task;
mod tasks;
mod team;
mod todo;
mod tool_search;
mod walk;
mod webfetch;
mod websearch;
mod workdir;
mod workflow;
mod write;
mod yaml;

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};

use futures::future::BoxFuture;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tmrw_provider::{ToolContent, ToolSpec, ToolSpecs};

pub use advisor::Advisor;
pub use agent_memory::MemoryScope;
pub use agent_runs::{StopCause, StoppedBy, SubagentEnd};
pub use announcer::DeferredAnnouncer;
pub use apply_patch::ApplyPatch;
pub use approval::{
    APPROVER, Answer, ApprovedMode, Approver, AutoUnavailable, Caution, Inquiry, InquiryOption,
    InquiryQuestion, OnBehalfOf, Question, Reply, RuleScope, Topic, ask_user, current_approver,
    park_user,
};
pub use artifact::{Artifact, ArtifactShelf, Page};
pub use ask::{AskUserQuestion, RequestUserInput, decision_text};
pub use bash::{Bash, MAX_OUTPUT_CHARS, MIN_OUTPUT_CHARS};
pub use checkpoints::{Checkpointed, Checkpoints};
pub use cron::{CronCreate, CronDelete, CronList, ScheduleWakeup, entry as cron_entry};
pub use deferred::{DeferredTools, UPFRONT_DESCRIPTION_CHARS};
pub use edit::Edit;
pub use edit_diff::{BashEditDiff, FileDiff, Hunk};
pub use files::FileState;
pub use glob::{Glob, ReadDenials};
pub use grep::Grep;
pub use isolation::{Isolation, KeptWorktree, Report};
pub use list_agents::{Delivery, ListAgents, PeerRow, Peers};
pub use lsp::{Lsp, LspDiagnostics, LspServerConfig, LspShown};
pub use monitor::Monitor;
pub use notebook::NotebookEdit;
pub use notify::{Notifier, PushNotification, SendUserFile};
pub use outputs::{OutputArchive, OutputShelf, SHELF};
pub use plugin::{PluginFolders, PluginParts, PluginVars};
pub use progress::{PROGRESS, ProgressSink, TAIL_LINES};
pub use read::Read;
pub use refusal::Refusal;
pub use repl::{LateOutput, PART_CHARS as REPL_PART_CHARS, Repl, ReplPoll, ReplTools};
pub use report_findings::{
    Finding, FindingSeverity, Findings, FixOutcome, ReportFindings, ReviewLevel, Verdict,
};
pub use request_effort::{EffortRequest, RequestEffort};
pub use review::{ReviewedFile, ReviewedHunk, TurnReview};
pub use security::{DeferredCall, SecurityEvent};
pub use send_message::SendMessage;
pub use shadow::{ShadowError, ShadowRepo, ShadowTree};
pub use shell::{Shells, TaskStop};
pub use skill::bundled;
pub use skill::{
    Expansion, ExtensionRoots, ForkedSkill, Form, InjectionFailure, Injector, Invoker,
    ListingLimits, LoadedSkill, Origin, Preloaded, Preloads, Reloaded, Skill, SkillDef,
    SkillOverrides, SkillTurns, Skills, Steering, TurnGrants, Visibility,
};
pub use structured_output::StructuredOutput;
pub use task::{
    AgentDef, AgentRole, Background, CALLER, Caller, FORK, Finished, Forker, IdleGate,
    MAX_CONCURRENT, MAX_DEPTH, Slot, Started, SubagentLimits, SubagentRun, SubagentRunner, Task,
    TeammateWatcher, Working, agents_of_json, builtin_agents, load_agents, mcp_name_part,
    parse_agent,
};
pub use tasks::{
    CompletionGate, CreationGate, TaskBoards, TaskCreate, TaskGet, TaskList, TaskSummary,
    TaskUpdate,
};
pub use team::{TeamCreate, TeamDelete, Teams};
pub use tmrw_sandbox::EnvPolicy;
pub use tmrw_sandbox::{EnvScrub, MemoryCap, ProcessClass};
pub use todo::{Todo, TodoList, TodoStatus, TodoWrite};
pub use tool_search::ToolSearch;
pub use webfetch::WebFetch;
pub use websearch::{SearchBudget, WebSearch};
pub use workdir::WorkingDirs;
pub use workflow::Workflow;
pub use write::Write;

/// Where this process puts the files it hands to the model to `Read`: the full output of a long
/// command and the output of the background ones. Created on the first call, private to the
/// user: mode 0700, owned by this user. A directory of that name that another user made, or that
/// others may enter, is never adopted: the next free name is taken instead.
pub fn scratch_dir() -> PathBuf {
    static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let base = std::env::temp_dir();
        let name = format!("tmrw-{}", std::process::id());
        (0..)
            .map(|attempt| match attempt {
                0 => base.join(&name),
                _ => base.join(format!("{name}-{attempt}")),
            })
            .find(|dir| private_dir(dir).is_ok())
            .expect("a free name is found")
    })
    .clone()
}

/// Makes `dir` private to this user, or checks that it is: a real directory, owned by the user
/// of this process, that nobody else may enter.
fn private_dir(dir: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => return Ok(()),
        Err(err) if err.kind() != std::io::ErrorKind::AlreadyExists => return Err(err),
        Err(_) => {}
    }
    let meta = std::fs::symlink_metadata(dir)?;
    // `/proc/self` belongs to the user the process runs as.
    let me = std::fs::metadata("/proc/self")?.uid();
    let private = meta.is_dir() && meta.uid() == me && meta.permissions().mode() & 0o077 == 0;
    match private {
        true => Ok(()),
        false => Err(std::io::Error::other(
            "not a private directory of this user",
        )),
    }
}

/// Why a call failed: the content of the `tool_result` with `is_error`, and, when the call was
/// refused, what refused it, which a client reports apart from an error of the tool itself.
#[derive(Debug, Clone, PartialEq)]
pub struct Failure {
    content: ToolContent,
    refusal: Option<Refusal>,
}

impl Failure {
    /// The tool ran, or tried to, and failed.
    pub fn error(content: impl Into<ToolContent>) -> Self {
        Self {
            content: content.into(),
            refusal: None,
        }
    }

    /// The call was refused before it ran, or stopped by a rule of the sandbox, by `refusal`.
    pub fn denied(content: impl Into<ToolContent>, refusal: Refusal) -> Self {
        Self {
            content: content.into(),
            refusal: Some(refusal),
        }
    }

    pub fn is_denied(&self) -> bool {
        self.refusal.is_some()
    }

    pub fn refusal(&self) -> Option<&Refusal> {
        self.refusal.as_ref()
    }

    pub fn content(&self) -> &ToolContent {
        &self.content
    }

    pub fn into_content(self) -> ToolContent {
        self.content
    }

    pub fn into_parts(self) -> (ToolContent, Option<Refusal>) {
        (self.content, self.refusal)
    }
}

impl From<String> for Failure {
    fn from(text: String) -> Self {
        Self::error(text)
    }
}

/// What a call gives: its result for the model and, beside it, what only the host and the hooks
/// read: the files a Bash command changed, the security decisions about the call.
#[derive(Debug, Clone, PartialEq)]
pub struct Reported {
    result: Result<ToolContent, Failure>,
    edits: Option<BashEditDiff>,
    /// The security decisions about the call, for the host: the journal has them already.
    security: Vec<SecurityEvent>,
    /// `continue: false` of a hook of the call: the turn ends after it, with this reason.
    stop: Option<String>,
    /// A `PreToolUse` hook deferred the call: it did not run, it has no result, and the turn
    /// ends.
    deferred: bool,
}

impl Reported {
    pub fn new(result: Result<ToolContent, Failure>) -> Self {
        Self {
            result,
            edits: None,
            security: Vec::new(),
            stop: None,
            deferred: false,
        }
    }

    /// A call that a `PreToolUse` hook deferred (`-p` only): it did not run.
    pub fn deferred() -> Self {
        Self {
            deferred: true,
            ..Self::new(Err(Failure::error(
                "The call was deferred by a hook.".to_owned(),
            )))
        }
    }

    /// Whether a `PreToolUse` hook deferred the call.
    pub fn is_deferred(&self) -> bool {
        self.deferred
    }

    /// A hook of the call asked the turn to end (`continue: false`), for `reason`.
    #[must_use]
    pub fn with_stop(self, stop: Option<String>) -> Self {
        Self { stop, ..self }
    }

    /// Why a hook of the call ends the turn, when one does.
    pub fn stop(&self) -> Option<&str> {
        self.stop.as_deref()
    }

    /// The call changed the files of the project as `edits` says.
    #[must_use]
    pub fn with_edits(self, edits: Option<BashEditDiff>) -> Self {
        Self { edits, ..self }
    }

    /// What was decided about the call's security, in order.
    #[must_use]
    pub fn with_security(self, security: Vec<SecurityEvent>) -> Self {
        Self { security, ..self }
    }

    pub fn result(&self) -> &Result<ToolContent, Failure> {
        &self.result
    }

    pub fn edits(&self) -> Option<&BashEditDiff> {
        self.edits.as_ref()
    }

    pub fn into_result(self) -> Result<ToolContent, Failure> {
        self.result
    }

    /// The security decisions about the call, taken out for the host: the report keeps the rest.
    pub fn take_security(&mut self) -> Vec<SecurityEvent> {
        std::mem::take(&mut self.security)
    }

    /// The files the call changed, taken out.
    pub fn take_edits(&mut self) -> Option<BashEditDiff> {
        self.edits.take()
    }
}

/// The future of [`Tool::call_reported`]: the result of [`Tool::call_content`] alone, which costs
/// a call no allocation more, or the report of a tool that has more to say.
pub struct ReportedCall<'a>(Calling<'a>);

enum Calling<'a> {
    Plain(BoxFuture<'a, Result<ToolContent, Failure>>),
    Reported(BoxFuture<'a, Reported>),
}

impl<'a> ReportedCall<'a> {
    /// A call that reports nothing beside its result.
    pub fn plain(call: BoxFuture<'a, Result<ToolContent, Failure>>) -> Self {
        Self(Calling::Plain(call))
    }

    pub fn reported(call: BoxFuture<'a, Reported>) -> Self {
        Self(Calling::Reported(call))
    }
}

impl Future for ReportedCall<'_> {
    type Output = Reported;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Reported> {
        match &mut self.get_mut().0 {
            Calling::Plain(call) => call.as_mut().poll(cx).map(Reported::new),
            Calling::Reported(call) => call.as_mut().poll(cx),
        }
    }
}

/// What bounds a tool result before the model gets it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputLimit {
    /// The budget of the tool in the settings: past it the model gets a preview and a reference.
    /// It shrinks once the conversation is past its quality zone.
    Budget,
    /// The budget of the tool, never shrunk: `Read` pages a cut output at a size the budget
    /// fixed, and a smaller bound would cut those pages again, for ever.
    Unscaled,
    /// What the context still has room for: the call asked for a large result knowingly, as
    /// `Read` with `allow_large` does.
    Context,
}

/// `Ok` is the content of a successful `tool_result`, `Err` the content of one with `is_error`.
/// What the `description` of a call asks the model: the title the story shows for the call.
const CALL_DESCRIPTION: &str =
    "5-10 words, in the language of the conversation: what this call does";

/// A built-in tool takes a short `description` of each call, as Bash does in Claude Code, which
/// the story shows as its title. A tool that has one keeps it; an MCP tool, a server tool and
/// `StructuredOutput`, whose schema is the answer itself, take none.
fn with_description(mut spec: ToolSpec) -> ToolSpec {
    if spec.name.starts_with("mcp__") || spec.name == StructuredOutput::NAME {
        return spec;
    }
    if let Some(properties) = spec
        .input_schema
        .get_mut("properties")
        .and_then(Value::as_object_mut)
    {
        properties.entry("description").or_insert_with(
            || serde_json::json!({"type": "string", "description": CALL_DESCRIPTION}),
        );
    }
    spec
}

pub trait Tool: Send + Sync {
    fn spec(&self) -> ToolSpec;
    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>>;

    /// Whether calls of this tool may run at the same time as other such calls of the same turn:
    /// true for tools that change nothing the others read.
    fn concurrent(&self) -> bool {
        false
    }

    /// How much of the context the result of the call `input` may take. A wrapper passes the
    /// question to the tool it wraps.
    fn output_limit(&self, _input: &Value) -> OutputLimit {
        OutputLimit::Budget
    }

    /// The content of the `tool_result`. Text unless the tool answers with blocks, as
    /// [`ToolSearch`] does with `tool_reference`s.
    fn call_content(&self, input: Value) -> BoxFuture<'_, Result<ToolContent, Failure>> {
        Box::pin(async move {
            self.call(input)
                .await
                .map(ToolContent::from)
                .map_err(Failure::from)
        })
    }

    /// The call and what the host reads of it beside the model. A tool that changes files
    /// behind the model's back (Bash) says which; a wrapper passes the report of the tool it
    /// wraps on.
    fn call_reported(&self, input: Value) -> ReportedCall<'_> {
        ReportedCall::plain(self.call_content(input))
    }

    /// Whether a call of this tool that succeeds ends the turn: the model is not called again
    /// with its result, as Claude Code does for `StructuredOutput`.
    fn ends_turn(&self) -> bool {
        false
    }

    /// Whether a call reaches the world outside and may send something there: an MCP tool its
    /// server marks `openWorldHint` and not `readOnlyHint`. After content from outside, such a
    /// call goes to the judge or the person for the rest of the turn (#72).
    fn sends_out(&self) -> bool {
        false
    }
}

/// A tool and the name its spec gave it when it was registered: a lookup by name builds no spec.
struct Registered {
    name: String,
    tool: Arc<dyn Tool>,
}

impl Registered {
    fn new(tool: Arc<dyn Tool>) -> Self {
        Self {
            name: tool.spec().name,
            tool,
        }
    }
}

type Filter = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// [`ToolRegistry::specs`] as the requests send them, with the version of the deferred tools they
/// were built at.
struct SharedSpecs {
    version: u64,
    specs: ToolSpecs,
}

#[derive(Default)]
pub struct ToolRegistry {
    tools: Vec<Registered>,
    /// Tools the model finds with [`ToolSearch`] and calls by name: `specs()` lists them last,
    /// marked `defer_loading`, so that they stay out of the cached prefix. The set may be shared
    /// with other registries and grow while the session runs.
    deferred: DeferredTools,
    /// The deferred tools this registry leaves out, when it is narrower than the set.
    deferred_filter: Option<Filter>,
    /// Set by [`Self::enable_tool_search`]: whether the search describes each tool in text.
    /// [`Self::retain`] makes the search again from it, over the narrower view.
    search: Option<bool>,
    background: Option<Arc<Background>>,
    /// `shared_specs()`, built once; a change to the tools, or a deferred tool that joins, makes
    /// the next call build it again.
    shared_specs: Mutex<Option<SharedSpecs>>,
    /// Tools this client does not offer: a call to one is told so, not that it is unknown.
    disabled: Vec<String>,
    /// What the file tools of this registry have seen, told when the context is edited.
    files: Option<FileState>,
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Read, Grep, Glob and Bash, run in `cwd`.
    pub fn core(cwd: impl Into<PathBuf>) -> Self {
        let cwd = cwd.into();
        let mut registry = Self::new();
        let files = FileState::default();
        registry.register(Read::new(files.clone()));
        registry.track_files(files);
        registry.register(Grep::new(cwd.clone()));
        registry.register(Glob::new(cwd.clone()));
        registry.register(Bash::new(cwd));
        registry
    }

    /// `files` is what the file tools of this registry share: [`Self::context_edited`] tells it.
    pub fn track_files(&mut self, files: FileState) {
        self.files = Some(files);
    }

    /// The session edited the context of the conversation (a masking, a compaction, a chapter):
    /// a read the model may no longer see does not stand for the file any more.
    pub fn context_edited(&self) {
        if let Some(files) = &self.files {
            files.context_edited();
        }
    }

    /// Names a tool this client does not offer (`claude -p` has no plan tools): a call to it
    /// fails with Claude Code's message for a disabled tool.
    pub fn disable(&mut self, name: &str) {
        self.disabled.push(name.to_owned());
    }

    /// The error of a call to `name`, which the registry does not hold: disabled, or unknown.
    pub fn missing(&self, name: &str) -> String {
        match self.disabled.iter().any(|disabled| disabled == name) {
            true => format!(
                "Error: No such tool available: {name}. {name} is disabled for this session, in \
                 subagents as well as here."
            ),
            false => format!("Unknown tool: {name}"),
        }
    }

    pub fn register(&mut self, tool: impl Tool + 'static) {
        self.register_shared(Arc::new(tool));
    }

    /// Registers a tool that other registries share too, such as `Task`: one agent list and one
    /// description, so that a subagent with the same tools sends the same tool prefix.
    pub fn register_shared(&mut self, tool: Arc<dyn Tool>) {
        self.tools.push(Registered::new(tool));
        self.forget_specs();
    }

    /// Keeps the tools, deferred ones included, for which `keep` returns true, in their order. It
    /// holds for the deferred tools that join later too. A [`ToolSearch`] already enabled is made
    /// again over what is kept: it never finds a tool the registry left out.
    pub fn retain(&mut self, keep: impl Fn(&str) -> bool + Send + Sync + 'static) {
        self.tools.retain(|entry| keep(&entry.name));
        // A search that `keep` leaves out is gone for good; the others are made again below.
        if !keep(tool_search::NAME) {
            self.search = None;
        }
        let keep: Filter = match self.deferred_filter.take() {
            Some(before) => Arc::new(move |name| before(name) && keep(name)),
            None => Arc::new(keep),
        };
        self.deferred_filter = Some(keep);
        self.install_search();
        self.forget_specs();
    }

    fn forget_specs(&mut self) {
        *self
            .shared_specs
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// The subagents that run in the background for the sessions of this registry; the agent loop
    /// waits for them and hands their results to the model.
    pub fn set_background(&mut self, background: Arc<Background>) {
        self.background = Some(background);
    }

    pub fn background(&self) -> Option<&Arc<Background>> {
        self.background.as_ref()
    }

    /// A tool the request lists with `defer_loading`: the model calls it once [`ToolSearch`] has
    /// returned a reference to it. Call [`Self::enable_tool_search`] once all are registered.
    pub fn register_deferred(&mut self, tool: impl Tool + 'static) {
        self.deferred.add([Arc::new(tool) as Arc<dyn Tool>]);
    }

    /// A set of deferred tools of this registry's own, over the set it reads, which it returns:
    /// a tool that joins it is listed and callable here, and in no other registry.
    pub fn own_deferred(&mut self) -> DeferredTools {
        let own = self.deferred.layer();
        self.deferred = own.clone();
        self.install_search();
        self.forget_specs();
        own
    }

    /// Reads the deferred tools from `set`, which other registries read too and which may grow
    /// while the session runs: a tool that joins it later is listed and callable at once. It
    /// replaces the tools registered here.
    pub fn share_deferred(&mut self, set: &DeferredTools) {
        self.deferred = set.clone();
        self.forget_specs();
    }

    /// Adds [`ToolSearch`] over the deferred tools, unless there are none and none is expected
    /// (or, for a registry narrowed by [`Self::retain`], none that it keeps):
    /// then `specs()` stays what it would be without MCP. Call it after the other tools, as its
    /// spec comes last of the tools that are not deferred. `deferred_tools` is the provider's
    /// capability: without it, the search also describes each tool in text.
    ///
    /// A registry narrowed afterwards by [`Self::retain`] has the search made again, and loses it
    /// when `retain` leaves `ToolSearch` out or no deferred tool is kept. Without the search the
    /// deferred tools it keeps are listed without `defer_loading`: the model has no other way to
    /// load them.
    pub fn enable_tool_search(&mut self, deferred_tools: bool) {
        self.search = Some(!deferred_tools);
        self.install_search();
    }

    /// The search over the current view, in place of the one there was, if the view needs one.
    fn install_search(&mut self) {
        let Some(describe) = self.search else {
            return;
        };
        self.tools.retain(|entry| entry.name != tool_search::NAME);
        let view = self.deferred_view();
        if view.is_open() {
            self.register(ToolSearch::new(view, describe));
        }
    }

    /// Changes whenever a deferred tool joins: a holder of [`Self::shared_specs`] reads them again
    /// then.
    pub fn deferred_version(&self) -> u64 {
        self.deferred.version()
    }

    fn deferred_view(&self) -> DeferredView {
        DeferredView {
            set: self.deferred.clone(),
            filter: self.deferred_filter.clone(),
        }
    }

    /// The tools that are not deferred, then the deferred ones marked `defer_loading`. This order
    /// keeps the cache breakpoint on a tool that can carry it, and the deferred tools, which the
    /// API leaves out of the cached prefix, after it.
    pub fn specs(&self) -> Vec<ToolSpec> {
        let searchable = self
            .tools
            .iter()
            .any(|entry| entry.name == tool_search::NAME);
        let view = self.deferred_view();
        let deferred = match searchable {
            true => view.specs(),
            false => view.upfront_specs(),
        };
        self.tools
            .iter()
            .map(|entry| with_description(entry.tool.spec()))
            .chain(deferred)
            .collect()
    }

    /// [`Self::specs`], built once per registry and shared by what sends them: a request does not
    /// copy the schemas. Built again once the tools change or a deferred tool joins; the version
    /// read before the build is the one it is kept under, so that a tool that joins meanwhile
    /// makes the next call build it again.
    pub fn shared_specs(&self) -> ToolSpecs {
        let version = self.deferred.version();
        let mut cache = self
            .shared_specs
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match &*cache {
            Some(kept) if kept.version == version => kept.specs.clone(),
            _ => {
                let specs: ToolSpecs = self.specs().into();
                *cache = Some(SharedSpecs {
                    version,
                    specs: specs.clone(),
                });
                specs
            }
        }
    }

    /// Takes `specs`, built by another registry, instead of building them: for a factory that
    /// opens many registries of the same tools. Ignored unless they list exactly the names of this
    /// registry, in the order of [`Self::specs`].
    pub fn adopt_specs(&mut self, specs: ToolSpecs) {
        let version = self.deferred.version();
        let view = self.deferred_view();
        let names = self
            .tools
            .iter()
            .map(|entry| entry.name.clone())
            .chain(view.set.names(|name| view.allows(name)));
        if names.eq(specs.iter().map(|spec| spec.name.clone())) {
            *self
                .shared_specs
                .get_mut()
                .unwrap_or_else(PoisonError::into_inner) = Some(SharedSpecs { version, specs });
        }
    }

    /// Every tool a call may reach by name now: those registered, then the deferred ones this
    /// registry keeps, as a `REPL` script calls them.
    pub fn callable(&self) -> Vec<Arc<dyn Tool>> {
        let view = self.deferred_view();
        self.tools
            .iter()
            .map(|entry| entry.tool.clone())
            .chain(view.set.tools(|name| view.allows(name)))
            .collect()
    }

    /// Whether a tool that is not deferred ends the turn when it succeeds.
    pub fn ends_turn_any(&self) -> bool {
        self.tools.iter().any(|entry| entry.tool.ends_turn())
    }

    /// The tool of that name or, when none has it, the only one whose name differs by case
    /// alone: a model that writes `bash` or `READ` gets the tool it meant rather than an error.
    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        // The usual case builds nothing: the name is the one the tool was registered under.
        self.exact(name)
            .or_else(|| self.resolve(name).map(|(_, tool)| tool))
    }

    /// The name the tool `name` is registered under, when it differs by case only; `None` when
    /// `name` is that name already, or names no tool. A lookup that finds the name as it is
    /// builds nothing.
    pub fn canonical(&self, name: &str) -> Option<String> {
        if self.exact(name).is_some() {
            return None;
        }
        self.resolve(name).map(|(known, _)| known)
    }

    /// [`Self::get`], with the name the tool is registered under: what the budgets, the
    /// permissions and the events know it by.
    pub fn resolve(&self, name: &str) -> Option<(String, Arc<dyn Tool>)> {
        if let Some(tool) = self.exact(name) {
            return Some((name.to_owned(), tool));
        }
        let view = self.deferred_view();
        let mut names = self
            .tools
            .iter()
            .map(|entry| entry.name.clone())
            .chain(view.set.names(|known| view.allows(known)))
            .filter(|known| known.eq_ignore_ascii_case(name));
        match (names.next(), names.next()) {
            (Some(only), None) => self.exact(&only).map(|tool| (only, tool)),
            _ => None,
        }
    }

    fn exact(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.tools
            .iter()
            .find(|entry| entry.name == name)
            .map(|entry| entry.tool.clone())
            .or_else(|| {
                let view = self.deferred_view();
                view.allows(name).then(|| view.set.get(name)).flatten()
            })
    }
}

/// The deferred tools one registry offers: the shared set, less what its filter leaves out.
#[derive(Clone)]
struct DeferredView {
    set: DeferredTools,
    filter: Option<Filter>,
}

impl DeferredView {
    fn allows(&self, name: &str) -> bool {
        self.filter.as_ref().is_none_or(|keep| keep(name))
    }

    fn specs(&self) -> Vec<ToolSpec> {
        self.set.specs(|name| self.allows(name))
    }

    fn upfront_specs(&self) -> Vec<ToolSpec> {
        self.set.upfront_specs(|name| self.allows(name))
    }

    /// Whether there is a reason to search: a tool this view offers is there, or, with no filter,
    /// one may come. A filter cannot tell about a tool that has not arrived, so a registry
    /// narrowed before its server answered does not get the search, unless the server is its own
    /// ([`ToolRegistry::own_deferred`]).
    fn is_open(&self) -> bool {
        match self.filter {
            None => self.set.is_open(),
            // A layer of a registry's own waits for tools brought for it, which its filter lets
            // through.
            Some(_) => self.set.awaits_own() || self.set.any(|name| self.allows(name)),
        }
    }

    fn version(&self) -> u64 {
        self.set.version()
    }
}

fn parse_input<T: DeserializeOwned>(tool: &str, input: Value) -> Result<T, String> {
    serde_json::from_value(input).map_err(|err| format!("Invalid input for {tool}: {err}"))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    struct Named(&'static str);

    impl Tool for Named {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                defer_loading: false,
                name: self.0.into(),
                description: "does a thing".into(),
                input_schema: json!({ "type": "object" }),
            }
        }

        fn call(&self, _input: Value) -> BoxFuture<'_, Result<String, String>> {
            Box::pin(async { Ok(String::new()) })
        }
    }

    /// A registry with `Read`, two deferred tools and the search, narrowed to `allowed`.
    fn narrowed(allowed: &[&str]) -> ToolRegistry {
        let mut tools = ToolRegistry::new();
        tools.register(Named("Read"));
        tools.register_deferred(Named("mcp__a__one"));
        tools.register_deferred(Named("mcp__a__two"));
        tools.enable_tool_search(true);
        let allowed = allowed.iter().map(ToString::to_string).collect::<Vec<_>>();
        tools.retain(move |name| allowed.iter().any(|entry| entry == name));
        tools
    }

    async fn found(tools: &ToolRegistry, query: &str) -> Vec<String> {
        let search = tools.get("ToolSearch").expect("the search is registered");
        let content = search
            .call_content(json!({ "query": query }))
            .await
            .ok()
            .unwrap();
        match content {
            ToolContent::Blocks(blocks) => blocks
                .into_iter()
                .filter_map(|block| match block {
                    tmrw_provider::ResultBlock::ToolReference { tool_name } => Some(tool_name),
                    _ => None,
                })
                .collect(),
            ToolContent::Text(_) => Vec::new(),
        }
    }

    #[test]
    fn a_name_off_by_case_finds_the_only_tool_it_can_mean() {
        let mut tools = ToolRegistry::new();
        tools.register(Named("Read"));
        tools.register(Named("TodoWrite"));
        tools.register(Named("todowrite"));
        tools.register_deferred(Named("mcp__a__One"));

        let name = |found: Option<Arc<dyn Tool>>| found.map(|tool| tool.spec().name);
        assert_eq!(name(tools.get("read")), Some("Read".into()));
        assert_eq!(
            tools.resolve("rEAD").map(|(name, _)| name),
            Some("Read".into())
        );
        assert_eq!(name(tools.get("MCP__A__ONE")), Some("mcp__a__One".into()));
        assert_eq!(name(tools.get("todowrite")), Some("todowrite".into()));
        assert!(
            tools.get("TODOWRITE").is_none(),
            "two tools differ by case alone"
        );
        assert!(tools.get("Grep").is_none());
    }

    #[tokio::test]
    async fn a_search_enabled_before_retain_finds_only_what_the_registry_kept() {
        let tools = narrowed(&["Read", "ToolSearch", "mcp__a__one"]);

        let specs = tools.specs();
        let names = specs.iter().map(|spec| spec.name.as_str());
        assert_eq!(
            names.collect::<Vec<_>>(),
            ["Read", "ToolSearch", "mcp__a__one"]
        );
        assert!(specs[2].defer_loading);
        assert!(tools.get("mcp__a__two").is_none());
        let selected = found(&tools, "select:mcp__a__one,mcp__a__two").await;
        assert_eq!(selected, ["mcp__a__one"]);
        assert_eq!(found(&tools, "mcp").await, ["mcp__a__one"]);
    }

    #[test]
    fn a_deferred_tool_kept_without_the_search_is_listed_without_defer_loading() {
        let tools = narrowed(&["Read", "mcp__a__one"]);

        assert!(tools.get("ToolSearch").is_none());
        let specs = tools.specs();
        assert_eq!(
            specs
                .iter()
                .map(|spec| spec.name.as_str())
                .collect::<Vec<_>>(),
            ["Read", "mcp__a__one"]
        );
        assert!(specs.iter().all(|spec| !spec.defer_loading));
        assert!(tools.get("mcp__a__one").is_some());
    }

    #[test]
    fn the_search_goes_when_no_deferred_tool_is_kept() {
        let tools = narrowed(&["Read", "ToolSearch"]);
        assert!(tools.get("ToolSearch").is_none());
        assert_eq!(tools.specs().len(), 1);
    }
}
