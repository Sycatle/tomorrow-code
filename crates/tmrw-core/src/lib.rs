//! Sessions, agent loop, orchestration, autonomy, Router and effort.
//! The only interface is `Command` in and `Event` out, one pair of channels per session
//! (ADR 0002, 0008, 0014).

mod agent;
mod allowed;
mod ansi;
mod aside;
mod autonomy;
pub mod best_of_n;
mod catalog;
mod chapter;
mod checkout;
mod clock;
mod context;
mod cost;
mod delivery;
mod depth;
mod desk;
mod edit;
mod effort;
mod escalation;
mod executor;
mod fork;
mod forked;
mod gauge;
mod history;
mod hooked;
mod inbound;
mod inbox;
mod insights;
mod interruption;
mod masking;
pub mod merge_queue;
mod mission_board;
mod narrative;
mod outputs;
mod pace;
mod parking;
mod peers;
mod planb;
mod postmortem;
mod progress;
mod proof;
mod proposal;
mod queue;
mod recall;
mod relay;
mod reminders;
mod route;
mod router;
pub mod rpc;
mod signals;
mod snapshots;
mod stagger;
mod stagnation;
mod steering;
mod subagent;
mod subtask;
mod switchover;
mod telemetry;
mod waiting;
mod work;
mod workflow_run;
mod worktree_pool;

use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tmrw_provider::{
    AccountSwitch, CacheTurn, ContentBlock, Effort, ErrorKind, ImageSource, Message, ModelFallback,
    SharedMessage, StopReason, ToolContent, Usage,
};
pub use tmrw_tools::{
    Answer, ApprovedMode, AutoUnavailable, BashEditDiff, Caution, DeferredCall, FileDiff, Finding,
    FindingSeverity, Findings, FixOutcome, ForkedSkill, Hunk, Inquiry, InquiryOption,
    InquiryQuestion, Question, Refusal, Reply, ReviewLevel, ReviewedFile, ReviewedHunk, RuleScope,
    SecurityEvent, StoppedBy, SubagentEnd, Topic, TurnReview, Verdict, security,
};

pub use agent::{AgentConfig, Core, MAX_TURNS, ToolFactory, agent_lines};
pub use autonomy::{
    Admission, CARD_MAX_BYTES, Estimate, FAILURES_BEFORE_STRONG, GoalPlan, Load, Mechanics, Method,
    MethodPhase, ModelTier, NodeCard, Phase, PhaseEstimate, PlanError, PlannedCriterion, PlannedPr,
    PlannedQuestion, PluginMethod, Role, RoleModels, SupervisorBrief, SupervisorDecision,
    SupervisorDecisionError, SupervisorEvent, Wait,
};
pub use catalog::{CommandCatalog, CommandEntry, CommandKind, SkillShown};
pub use chapter::chapter_text;
pub use checkout::{Checkout, Repository};
pub use cost::{BudgetStage, TicketBudget, TreeCost};
pub use depth::Depth;
pub use edit::{CompactTrigger, ContextEdit, JournaledEdit};
pub use escalation::Rung;
pub use executor::{
    Executor, ExecutorEnd, ExecutorFactory, ExecutorSpec, RESERVED as EXECUTOR_PREFIXES, TurnIo,
    executor_of,
};
pub use gauge::{Gauge, QuotaWindow, Severity, WindowPace};
pub use history::{HistoryError, INTERRUPTED, JournaledMessage, ResumedHistory, StaleAbandon};
pub use hooked::{ModelSwitch, PromptStop, SessionStart, SwitchCall};
pub use inbound::{InboundAnswer, InboundDesk, Outcome as InboundOutcome};
pub use inbox::{
    DEFAULT_DELAY, INBOX_PAGE, Inbox, InboxEntry, InboxKind, InboxPage, InboxState, InboxStore,
    Parked, SettledBy,
};
pub use insights::InsightsReport;
pub use interruption::Interruption;
pub use merge_queue::{Landing, MergeHost, MergeQueue, QueuedUnit, Rebase};
pub use mission_board::{Gesture, MissionBoard, MissionNode};
pub use narrative::{
    Activity, Change, DiffLine, EditDiff, FileChange, Plan, PlanStep, StepState, TestFailure,
    TestReport, ToolTitle, TurnRecap,
};
pub use outputs::BoundedOutputs;
pub use peers::{CrossSessionMessage, Directory, PeerCard, PeerState, peer_name};
pub use planb::{Choices, PlanB, ProviderChoice, notice as plan_b_notice};
pub use postmortem::{Failure, Motif, Postmortem};
pub use progress::{DoneItem, PROGRESS_INTERVAL, Progress, ProgressListener, ProgressTrigger};
pub use proof::Proof;
pub use proposal::Proposal;
pub use queue::{Delivery, QueuedPrompt};
pub use recall::Recall;
pub use reminders::{Recalled, ReminderFactory, Reminders, Step, SubagentReminders};
pub use route::{CellTally, RouteCell, RouteDecision, StepEnd, StepKind, StepOutcome};
pub use router::{Beta, Occupation, Router, RouterMode, Situation};
pub use signals::{DeferredBrief, FirstStep, MaskCandidate, RouterSignals, Signal};
pub use snapshots::{DiffScope, HeadMoved, SnapshotError, Undo};
pub use stagnation::{StagnationSignal, StagnationThresholds, Stuck};
pub use subagent::{
    Child, Inherited, SubagentHost, Subagents, bill_side_call, end_live_subagents,
    report_worktree_conflict, subagent_runs,
};
pub use switchover::{ParityMatrix, Switchover};
pub use telemetry::{CacheSummary, ContextParts, ContextReport, PluginTokens, RelaysLost};
pub use tmrw_context::{
    Action, Autocompact, Candidate, ContextPolicy, CostInputs, Decision, Reason, RelayPolicy,
    ToolOutputBudget,
};
pub use waiting::WaitingSession;
pub use work::WorkEvent;
pub use workflow_run::{
    AgentLauncher, CallLog, CallStatus, LaunchFailure, RecordedCall, WorkflowRunner,
};
pub use worktree_pool::WorktreePool;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SessionId(pub String);

/// A random version 4 UUID: the id of a prompt. One allocation: a prompt pays no more.
pub(crate) fn uuid() -> std::sync::Arc<str> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("the system provides randomness");
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let mut text = [0u8; 36];
    let mut at = 0;
    for (index, byte) in bytes.iter().enumerate() {
        if matches!(index, 4 | 6 | 8 | 10) {
            text[at] = b'-';
            at += 1;
        }
        text[at] = HEX[usize::from(byte >> 4)];
        text[at + 1] = HEX[usize::from(byte & 0x0f)];
        at += 2;
    }
    std::str::from_utf8(&text).map_or_else(|_| "".into(), Into::into)
}

/// What a session is told. The session is the one of the channel: [`Core::open`] gives each its own.
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export, rename = "CoreCommand"))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Command {
    Prompt {
        text: String,
        /// The images that go with the prompt: they reach the model in the same user message,
        /// ahead of the text, and the journal keeps them with it. A prompt whose image cannot be
        /// sent (too big, not an image, a model that reads none) is refused with an
        /// [`Event::Error`] and nothing is recorded.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<ImageSource>,
    },
    /// Summarizes the conversation now, as the threshold of the window would, and goes on from the
    /// summary. `instructions` say what the summary must keep. Queued like a prompt; an
    /// `Interrupt` cancels it.
    Compact {
        instructions: Option<String>,
    },
    Interrupt,
    /// Goes on with the turn an `Interrupt` cut, where it was cut: a turn opens on a prompt of the
    /// core that asks the model to go on. Queued like a prompt.
    Resume,
    /// Runs the call `id` that a `PreToolUse` hook deferred, still unanswered at the end of the
    /// conversation (`-p --resume`), then goes on with the turn. Queued like a prompt.
    RunDeferred {
        id: String,
        /// The results of the other calls of its message, which ran before the turn ended.
        #[serde(default)]
        #[cfg_attr(feature = "ts", ts(skip))]
        answered: Vec<ContentBlock>,
    },
    /// Runs a skill of `context: fork` the person typed (`/name args`), as Claude Code 2.1.330
    /// does: its agent works as a call of `Task` would, asking the person through this session,
    /// and the conversation keeps what was typed and the report, without asking the model.
    /// Queued like a prompt; [`Event::SkillForked`] closes it in place of a `TurnEnd`.
    Fork {
        skill: ForkedSkill,
        /// Sent while a turn ran: [`Event::Delivered`] says when it opens its own, as for a
        /// queued prompt.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        queued: bool,
    },
    /// Sends `task` off to a fork of the conversation (`/subtask`), as Claude Code 2.1.330 does:
    /// the fork opens with the conversation, byte for byte, and works in the background; its
    /// report comes back as the one of any agent of the background. Queued like a prompt;
    /// answered with [`Event::Subtask`].
    Subtask {
        task: String,
    },
    /// Stops every task that runs in the background, at the person's request: the subagents,
    /// the commands and the monitors of the session and of its subagents. Answered at once with
    /// [`Event::BackgroundStopped`]; each task tells the model it was stopped with the next turn,
    /// and starts none of its own.
    StopBackground,
    /// Asks for the transcript of the subagent `id` (the agent view), running or ended, read from
    /// the journal: answered at once with [`Event::AgentTranscript`], even while a turn runs.
    AgentView {
        id: String,
    },
    /// The person writes to the subagent `id` from its view: it gets the message at its next tool
    /// round, or, its run ended, is resumed with it. Answered at once with
    /// [`Event::AgentWritten`].
    AgentWrite {
        id: String,
        text: String,
    },
    /// Stops the background subagent `id` alone (Escape in its view). Answered at once with
    /// [`Event::BackgroundStopped`], counting 1, or 0 when it did not run.
    AgentStop {
        id: String,
    },
    /// Purges the ignored files of the free places of the worktree pool when it outweighs
    /// `worktree.poolDiskGb`. Answered at once with [`Event::WorktreesCleaned`].
    CleanWorktrees,
    /// `/insights`: writes the report of the sessions of the last `days` days, read from the
    /// journal. Answered at once with [`Event::Insights`].
    Insights {
        days: u32,
    },
    /// The commands, skills and MCP prompts of the session, for the `/` menu of a client.
    /// Answered at once with [`Event::Commands`].
    Commands,
    /// Saves how the skill `name` is shown (`skillOverrides`), then answers as
    /// [`Command::Commands`] does.
    SkillShown {
        name: String,
        shown: SkillShown,
    },
    /// Asks the title of the session. Answered at once with [`Event::Title`].
    Title,
    /// Asks the prompts typed before, in this directory or in all when `everywhere`. Answered at
    /// once with [`Event::History`].
    History {
        everywhere: bool,
    },
    /// A question on the side of the conversation (`/btw`): answered at once with
    /// [`Event::AsideAnswer`], on the conversation as the model last read it, without waiting for
    /// the turn that runs. Neither the question nor its answer joins the conversation.
    Aside {
        question: String,
    },
    /// Writes the one-line recap of the session (`/recap`), answered with [`Event::Recap`] by the
    /// small model, without waiting for the turn that runs. `away`: the person comes back after
    /// an absence.
    Recap {
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        away: bool,
    },
    /// A prompt sent while a turn runs: it waits in the queue the host shows
    /// ([`Event::Queue`]) and steers the turn at its next safe point, between two tool calls; one
    /// with images, or one the turn ends before, is the prompt of the next turn. Either way
    /// [`Event::Delivered`] says when it reaches the model. Sent while the session waits, it
    /// starts a turn at once, told the same way. The prompts still queued when a turn ends
    /// open the next one together, merged into one prompt.
    Enqueue {
        /// What the user typed: the queue, the recall and [`Event::Delivered`] show it.
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<ImageSource>,
        /// Waits for the end of the turn instead of steering it (Ctrl+Q).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        after_turn: bool,
        /// What the model reads in place of `text`, when the host prepared it: a `/command` it
        /// expanded, the files an `@` mentions.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prepared: Option<String>,
        /// Sends now (`chat:sendNow`, Ctrl+Enter): the turn that runs is interrupted and the
        /// whole queue, this prompt last, opens the next turn at once.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        now: bool,
    },
    /// Takes the queued prompt `id` out of the queue unsent (to edit it, or drop it), or, with
    /// `to`, moves it to that place of the queue (`0` first). One that already reached the model
    /// is ignored.
    Unqueue {
        id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        to: Option<usize>,
    },
    /// Sets how far the cost model rewrites the context by itself (`/autocompact`), for this
    /// session: queued like a prompt, answered with [`Event::ContextChanged`].
    Autocompact {
        setting: Autocompact,
    },
    /// Pins a fact (`/pin`): a compaction carries it over. Queued like a prompt, journaled,
    /// answered with [`Event::ContextChanged`].
    Pin {
        text: String,
    },
    /// `/compact preview`: what a compaction would keep, without compacting. Queued like a
    /// prompt, answered with [`Event::ContextChanged`] and a [`ContextChange::CompactPreview`].
    CompactPreview,
    /// Changes the reasoning effort of the session from its next call on. Where the model has an
    /// item for it ([`tmrw_provider::Provider::effort_update`], OpenAI from gpt-6), the change is
    /// written into the conversation and the effort of the requests stays what it was, so the
    /// prefix and its cache entries are kept; elsewhere it is the effort of the requests that
    /// changes. Queued like a prompt, journaled with the conversation when it is written there,
    /// and answered with nothing.
    Effort {
        effort: Effort,
    },
    /// `/effort auto`: no level is chosen any more, and the table of the kinds of step decides
    /// the effort of each call (decision L12-1). Queued like a prompt, answered with nothing.
    AutoEffort,
    /// `/fast on|off`: the requests go to the fast tier of the provider, or leave it, from the
    /// next call on; the tier has its own cache (decision L12-3). Queued like a prompt, answered
    /// with nothing.
    Fast {
        on: bool,
    },
    /// Asks how the context of the session divides and what the prompt cache did: answered with
    /// [`Event::Context`]. Queued like a prompt, and cheap: it changes nothing.
    Context,
    /// `/full`, `ctrl+f`: goes back from the chapter a relay summary opened to the full history
    /// (ADR 0018), and asks the prompt that opened it again over it. Interrupts the turn in
    /// progress, if there is one, and answers with [`Event::ChapterAbandoned`] and the turn that
    /// follows; with no chapter to go back from, with an [`Event::Error`].
    Full,
    /// The answer to an [`Event::PermissionRequest`]. One that names no pending request (already
    /// answered, or the turn was interrupted) is ignored.
    Permission {
        id: String,
        answer: Answer,
    },
    /// Puts the files back as they were before the last turn that changed them (`/undo`), and
    /// forgets that snapshot: the next one goes a turn further back. Queued like a prompt, so a
    /// turn that runs ends first; answered with [`Event::Undone`].
    Undo,
    /// Takes back the last `/undo` or `/rewind` of the files: they go back as they were before it.
    /// Queued like [`Command::Undo`]; answered with [`Event::Undone`].
    Redo,
    /// Takes the conversation and the files back to before a prompt (`/rewind`): `back` counts the
    /// prompts of the current context from the last one (1 is the last prompt). `conversation`
    /// cuts the conversation before that prompt; `code_since`, the time the prompt was sent in
    /// milliseconds since the epoch, puts the files back as they were before the first snapshot
    /// taken since. Queued like a prompt; answered with [`Event::Rewound`].
    Rewind {
        back: usize,
        conversation: bool,
        code_since: Option<i64>,
    },
    /// Asks what changed since a snapshot (`/diff`): answered with [`Event::Diff`] at once, even
    /// while a turn runs.
    Diff {
        scope: DiffScope,
    },
    /// Asks for the review of a turn that changed files, file by file and hunk by hunk: the one
    /// of `snapshot` ([`Event::TurnSnapshot`]), or the last one when `None`. Answered with
    /// [`Event::Review`] at once, even while a turn runs.
    Review {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        snapshot: Option<String>,
    },
    /// Takes back, from the turn of `snapshot` (the last turn that changed files when `None`),
    /// the hunk of `path` that starts at line `hunk` of its snapshot, or the whole file when
    /// `hunk` is `None`. Queued like a prompt; answered with the [`Event::Review`] that follows.
    Revert {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hunk: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        snapshot: Option<String>,
    },
    /// Settles the decision `id` of the inbox with `answer`, in the shape its kind takes: a
    /// person answered it. Answered at once with [`Event::DecisionSettled`], even while a turn
    /// runs; one that names no decision that waits (settled already, cancelled) is ignored.
    Decide {
        id: String,
        answer: Value,
    },
    /// Asks for the nodes of the mission: answered at once with [`Event::MissionView`], even
    /// while a turn runs.
    MissionView,
    /// Sets aside the node `node`, or every node still open of the mission when `None`; its
    /// session keeps what it did. Answered with [`Event::MissionView`].
    TaskPause {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        node: Option<i64>,
    },
    /// Puts a paused node, or every paused node of the mission when `None`, back in line.
    /// Answered with [`Event::MissionView`].
    TaskResume {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        node: Option<i64>,
    },
    /// Ends the node `node` as failed, or every node still open of the mission when `None`.
    /// Answered with [`Event::MissionView`].
    TaskStop {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        node: Option<i64>,
    },
}

/// Where the core writes each message the moment it exists (ADR 0003): the prompt and the tool
/// results before the model call they belong to, an assistant message before any of its tools
/// starts. A process killed at any point then leaves a journal holding everything the model was
/// shown or said. A write that fails is the implementation's to report: the futures only resolve.
pub trait Journal: Send + Sync {
    /// Resolves once the message is committed. The journal writes its bytes as they are.
    fn append(&self, session: &SessionId, message: &SharedMessage) -> BoxFuture<'static, ()>;
    /// Records the session of a subagent under the session that launched it.
    fn open_child(&self, session: &SessionId, parent: &SessionId) -> BoxFuture<'static, ()>;
    /// Records how the run of the subagent `session` ended, beside its transcript. The row is
    /// queued by the call itself: a run dropped where it stands records its stop as it is
    /// dropped, without waiting for the commit. A journal that keeps none is the default.
    fn subagent_end(&self, _session: &SessionId, _end: &SubagentEnd) -> BoxFuture<'static, ()> {
        Box::pin(async {})
    }
    fn account_switch(&self, session: &SessionId, switch: &AccountSwitch)
    -> BoxFuture<'static, ()>;
    /// Records a change of the projection of the conversation, after the messages committed so
    /// far. Resolves once it is committed.
    fn edit(&self, session: &SessionId, edit: &ContextEdit) -> BoxFuture<'static, ()>;
    /// Keeps the full text of a tool result the model is shown cut (ADR 0018). Resolves, once it
    /// is committed, to the number of its `output:<id>` reference; `None` when nothing was kept,
    /// and the model is told so. A journal that keeps none is the default.
    fn store_output(
        &self,
        _session: &SessionId,
        _content: String,
    ) -> BoxFuture<'static, Option<u64>> {
        Box::pin(async { None })
    }
    /// The full output `id` that `session` kept, byte for byte; `None` when it kept none by that
    /// id.
    fn read_output(
        &self,
        _session: &SessionId,
        _id: u64,
    ) -> BoxFuture<'static, Result<Option<String>, String>> {
        Box::pin(async { Ok(None) })
    }
    /// The messages and the context edits the journal holds of `session`, every row committed:
    /// what resumes a subagent whose run ended. `None` when it holds none.
    #[allow(clippy::type_complexity)]
    fn read_history(
        &self,
        _session: &SessionId,
    ) -> BoxFuture<'static, Result<Option<(Vec<JournaledMessage>, Vec<JournaledEdit>)>, String>>
    {
        Box::pin(async { Ok(None) })
    }
    /// The text of chapter `n` of the conversation of `session` (ADR 0018), as the journal holds
    /// it whole; `None` when the session has no such chapter.
    fn read_chapter(
        &self,
        _session: &SessionId,
        _n: u32,
    ) -> BoxFuture<'static, Result<Option<String>, String>> {
        Box::pin(async { Ok(None) })
    }
    /// Records a decision of the cost model about the context (ADR 0018). Resolves, once it is
    /// committed, to its number, which the cache turn that follows a rewrite names as its cause
    /// (`own_edit(<id>)`); `None` when nothing kept it. A journal that keeps none is the default.
    fn decision(
        &self,
        _session: &SessionId,
        _decision: &Decision,
    ) -> BoxFuture<'static, Option<u64>> {
        Box::pin(async { None })
    }
    /// Records how a step of `session` ended, after the messages committed so far, and counts it
    /// in its cell. A journal that keeps none is the default.
    fn step_outcome(&self, _session: &SessionId, _outcome: &StepOutcome) -> BoxFuture<'static, ()> {
        Box::pin(async {})
    }
    /// Records that the post-mortem of a PR wrote `file` to the memory of the project, for the
    /// motif `motif`. A journal that keeps none is the default.
    fn memory_written(
        &self,
        _session: &SessionId,
        _file: &str,
        _motif: &str,
    ) -> BoxFuture<'static, ()> {
        Box::pin(async {})
    }
    /// Records a decision of the Router with its calculation. Resolves, once it is committed, to
    /// its number, which the outcome of the step that follows it names; `None` when nothing kept
    /// it. A journal that keeps none is the default.
    fn route_decision(
        &self,
        _session: &SessionId,
        _decision: &RouteDecision,
    ) -> BoxFuture<'static, Option<u64>> {
        Box::pin(async { None })
    }
    /// What the journal counts in each cell of the Router, read on its own; empty when it keeps
    /// none.
    fn route_cells(&self) -> BoxFuture<'static, Vec<CellTally>> {
        Box::pin(async { Vec::new() })
    }
    /// Records that `session` reached a threshold of stagnation, and was told to replan. A
    /// journal that keeps none is the default.
    fn stagnation(&self, _session: &SessionId, _stuck: &Stuck) -> BoxFuture<'static, ()> {
        Box::pin(async {})
    }
    /// Records the tokens and the list-price cost of one call to the model, with how its request
    /// divided (`/context`), the step it belongs to being the one in progress. A journal that
    /// keeps none is the default.
    fn turn_usage(
        &self,
        _session: &SessionId,
        _model: &str,
        _usage: &Usage,
        _parts: &ContextParts,
    ) -> BoxFuture<'static, ()> {
        Box::pin(async {})
    }
    /// Records what each plugin put in the request of the call that just ended. A journal that
    /// keeps none is the default.
    fn plugin_usage(
        &self,
        _session: &SessionId,
        _plugins: &[PluginTokens],
    ) -> BoxFuture<'static, ()> {
        Box::pin(async {})
    }
    /// Records what the prompt cache did on a call to the model (ADR 0018).
    fn cache_turn(&self, session: &SessionId, turn: &CacheTurn) -> BoxFuture<'static, ()>;
    /// Records the version of the system prompt the session opens with ([`Core::with_prompt_version`]):
    /// at its start, its resume and each change of model. A journal that keeps none is the
    /// default.
    fn prompt_version(&self, _session: &SessionId, _version: &str) -> BoxFuture<'static, ()> {
        Box::pin(async {})
    }
    /// Records a security decision of `session` (`tmrw audit` reads them). Resolves once it is
    /// committed. A journal that keeps none is the default.
    fn security(&self, _session: &SessionId, _event: &SecurityEvent) -> BoxFuture<'static, ()> {
        Box::pin(async {})
    }
    /// Records the permission mode `session` is in from now on: at each opening and each change,
    /// for a resume to take it back. A journal that keeps none is the default.
    fn permission_mode(&self, _session: &SessionId, _mode: &str) -> BoxFuture<'static, ()> {
        Box::pin(async {})
    }
    /// Resolves once every row queued before the call is committed: the barrier before a read of
    /// the journal that must see what the sessions did. A journal that commits at once is the
    /// default.
    fn flush(&self) -> BoxFuture<'static, ()> {
        Box::pin(async {})
    }
}

/// One line of the transcript of a subagent: `role` is `user`, `assistant` or `tool`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentLine {
    pub role: String,
    pub text: String,
}

/// What `Command::Autocompact` and `Command::Pin` changed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContextChange {
    /// The cost model works as `setting` says from now on, with the quality zone at `quality`
    /// tokens.
    Autocompact { setting: Autocompact, quality: u64 },
    /// The fact is pinned.
    Pinned { text: String },
    /// What a manual compaction would do now: `kept` of the `total` messages stay word for word,
    /// the rest becomes the summary; `tokens` is the size of the context.
    CompactPreview {
        total: usize,
        kept: usize,
        tokens: u64,
    },
}

/// A turn runs tools until the model stops asking for them; `TurnEnd` closes it with the usage
/// summed over every provider call of the turn.
/// What took a session off the fast tier: the tier is busy (529), or its limit is reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FastLoss {
    Busy,
    Limit,
}

impl FastLoss {
    /// The words of Claude Code when the fast tier gives way to the standard speed.
    pub fn words(self) -> &'static str {
        match self {
            Self::Busy => "Fast mode is busy right now · switched to standard speed",
            Self::Limit => "Fast mode limit reached · switched to standard speed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    /// A node entered the task graph.
    TaskCreated {
        node: i64,
        kind: String,
        title: String,
    },
    /// The engine started a node on a session.
    TaskStarted {
        node: i64,
        session_id: SessionId,
    },
    /// The plan of a goal was estimated before its launch: the announcement line, and whether it
    /// goes past the budget left (a decision then waits in the inbox).
    TaskEstimated {
        session_id: SessionId,
        announcement: String,
        over_budget: bool,
    },
    /// A node ended, done or failed.
    TaskFinished {
        node: i64,
        success: bool,
    },
    /// A node was set aside, or waits: `reason` says why.
    TaskParked {
        node: i64,
        reason: String,
    },
    TextDelta {
        session_id: SessionId,
        text: String,
    },
    ThinkingDelta {
        session_id: SessionId,
        text: String,
    },
    /// The fast tier is on or off for the next calls: what `/fast` asked, or off when the model
    /// has no fast tier.
    FastModeChanged {
        session_id: SessionId,
        on: bool,
        /// Why the session left the fast tier by itself: absent when the user chose.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        loss: Option<FastLoss>,
    },
    /// A turn begins, at `at` (Unix time in seconds): the time a host shows beside its prompt.
    TurnStarted {
        session_id: SessionId,
        at: u64,
    },
    /// The provider began to answer a call: what it reads from the cache and writes to it is in
    /// `usage`, the output not yet. A provider that cannot tell sends none.
    MessageStart {
        session_id: SessionId,
        usage: Usage,
    },
    /// A block of the message is complete, after its deltas, in the order of the message: the
    /// `AssistantMessage` that follows holds them all. A provider that cannot tell where a block
    /// ends sends none.
    BlockDone {
        session_id: SessionId,
        block: ContentBlock,
    },
    /// A complete message of the model, before the `ToolCall`s of its `tool_use` blocks.
    AssistantMessage {
        session_id: SessionId,
        message: Message,
        usage: Usage,
        stop_reason: StopReason,
        /// From the request to the end of the stream.
        api_ms: u64,
        /// The reasoning effort the call ran at; none when the model's default applied.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effort: Option<Effort>,
    },
    ToolCall {
        session_id: SessionId,
        id: String,
        name: String,
        input: Value,
    },
    /// The last lines a running call printed (a Bash command), masked as its result will be: the
    /// live tail a screen shows under the call. Sent when they change, at most every second.
    ToolProgress {
        session_id: SessionId,
        id: String,
        lines: Vec<String>,
    },
    ToolResult {
        session_id: SessionId,
        id: String,
        content: ToolContent,
        is_error: bool,
        /// What refused the call: an error that is the policy's, not the tool's. Only an
        /// `is_error` result is refused.
        refusal: Option<Refusal>,
        /// How many secrets `content` had, each masked (`sk-ant-…[masked]`) before the model,
        /// the journal and this event saw it.
        masked: usize,
    },
    /// The files the Bash command of call `id` changed, sent after its `ToolResult` when
    /// `bashEditDiffEnabled` is on: for the host to show, never for the model.
    BashEditDiff {
        session_id: SessionId,
        id: String,
        diff: BashEditDiff,
    },
    /// A security decision about call `id`, sent after its `ToolResult`: for the host to show
    /// or count. The journal has it already.
    Security {
        session_id: SessionId,
        id: String,
        event: SecurityEvent,
    },
    TurnEnd {
        session_id: SessionId,
        stop_reason: StopReason,
        usage: Usage,
    },
    /// An external executor runs the turn: its name and model, sent when the turn begins, and
    /// again with `cost_usd` when the executor says what the turn cost.
    ExecutorTurn {
        session_id: SessionId,
        executor: String,
        model: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cost_usd: Option<f64>,
    },
    /// What the prompt cache did on a call to the model, sent before its `AssistantMessage`. The
    /// journal has it too. A provider that counted no input tokens sends none.
    CacheTurn {
        session_id: SessionId,
        turn: CacheTurn,
    },
    /// The answer to `Command::Context`.
    Context {
        session_id: SessionId,
        report: ContextReport,
    },
    /// The answer to `Command::Autocompact` and `Command::Pin`: what the session now holds.
    ContextChanged {
        session_id: SessionId,
        change: ContextChange,
    },
    /// The cost model looked at the context and decided: `id` is its number in the journal, the
    /// one a following `own_edit(<id>)` cache miss names. Sent before the rewrite it decided.
    ContextDecision {
        session_id: SessionId,
        id: Option<u64>,
        decision: Decision,
    },
    /// A subagent launched with `run_in_background` ended. Its report reaches the model as a user
    /// message; the host uses this event to tell it apart from the answer to the prompt.
    BackgroundResult {
        session_id: SessionId,
        id: String,
        content: ToolContent,
        is_error: bool,
    },
    /// A call waits for a person: the tool, the subagent that makes it and the rule that would
    /// allow it for good. The call resumes on `Command::Permission` with the same `id`. Only a
    /// host that can ask sees it: `-p` refuses what would ask.
    PermissionRequest {
        session_id: SessionId,
        id: String,
        question: Question,
        /// The `ToolCall` that asks, by its id, when a call of the session asks: what the host
        /// shows of it (its diff) and what `e` rewrites ([`Proposal`]).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        call: Option<String>,
        /// The subagent that asks, by the id its [`Event::SubagentActivity`] names; `None` for
        /// the session itself.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<String>,
    },
    /// The question `id` of a `PermissionRequest` needs no answer any more: it was settled
    /// elsewhere (the diff accepted or rejected in the IDE) or its call went away.
    PermissionWithdrawn {
        session_id: SessionId,
        id: String,
    },
    /// A message from another session waits for the user: `preview` is its first line. The
    /// terminal asks, the web shows it; the answer goes to the host's `InboundDesk`.
    InboundHeld {
        session_id: SessionId,
        id: String,
        from: String,
        preview: String,
    },
    /// A decision went to the inbox: nobody could answer it at once. It waits there until a
    /// person settles it with [`Command::Decide`], or its recommendation applies after the delay.
    DecisionParked {
        session_id: SessionId,
        decision: InboxEntry,
    },
    /// A decision of the inbox has its answer: who gave it is in `decision.settled_by`.
    DecisionSettled {
        session_id: SessionId,
        decision: InboxEntry,
    },
    /// The request moved to another account of the provider; the journal has it too.
    AccountSwitch {
        session_id: SessionId,
        switch: AccountSwitch,
    },
    /// A fallback model (`--fallback-model`) answered the request in place of the session's
    /// model: the `AssistantMessage` that follows, and its usage, are that model's.
    ModelFallback {
        session_id: SessionId,
        fallback: ModelFallback,
    },
    /// The conversation was replaced by a summary, at the threshold of the window or on
    /// `Command::Compact`. `usage` is that of the summary request; the journal has the edit. The
    /// `TurnEnd` of the turn that compacted at the threshold counts it in its own `usage`.
    Compacted {
        session_id: SessionId,
        trigger: CompactTrigger,
        tokens_before: u64,
        tokens_after: u64,
        usage: Usage,
    },
    /// The person came back after the cache expired, and the conversation went on from the summary
    /// the session had prepared while they were away: chapter `chapter` of it begins. `opaque`
    /// says that the provider wrote the summary as items nobody can read, which the journal keeps.
    Chapter {
        session_id: SessionId,
        chapter: u32,
        tokens_before: u64,
        tokens_after: u64,
        opaque: bool,
    },
    /// `Command::Full` put the full history back in place of chapter `chapter`. Its messages
    /// stay in the journal, where they belong to the chapter before it again.
    ChapterAbandoned {
        session_id: SessionId,
        chapter: u32,
    },
    /// The summary the threshold asked for could not be had. The conversation still fits the
    /// window, so the turn goes on with it as it is, and tries again once it has grown by a batch;
    /// one that no longer fits ends with the `Error` instead.
    CompactionFailed {
        session_id: SessionId,
        kind: ErrorKind,
        message: String,
    },
    /// `UserPromptSubmit` hooks kept the prompt from the model: it is neither recorded nor
    /// sent, and no turn runs. `message` is what the person is told; `stop` says why, as Claude
    /// Code tells it in `prompt_submit_outcome`.
    PromptStopped {
        session_id: SessionId,
        message: String,
        stop: PromptStop,
    },
    /// The agent of a skill the person typed ([`Command::Fork`]) is done: `report` is what it
    /// said, or why it could not run or finish when `is_error`. Closes the turn the command
    /// opened, in place of a `TurnEnd`: the model was not asked.
    SkillForked {
        session_id: SessionId,
        report: String,
        is_error: bool,
    },
    /// The answer to [`Command::Subtask`]: what the person is told the fork started as, or why it
    /// could not start when `is_error`.
    Subtask {
        session_id: SessionId,
        message: String,
        is_error: bool,
    },
    /// A warning about hooks for the person, such as `Stop` hooks overridden after sending the
    /// model back too many times in a row.
    HookWarning {
        session_id: SessionId,
        message: String,
    },
    /// A subagent of the session, at any depth, made a call to `model`: a model call, or the
    /// summary request of a compaction. The `TurnEnd` of the session counts only its own calls.
    SubagentUsage {
        session_id: SessionId,
        model: String,
        usage: Usage,
    },
    /// A subagent of the session, at any depth, made a call, or got its result: `title` says in
    /// human words what it is doing (the `description` of the call, or a label of the tool) and
    /// `tool` names the tool. Hosts draw a live line per agent from it and refresh its story.
    SubagentActivity {
        session_id: SessionId,
        /// The agent's id, as the result of its launch names it.
        id: String,
        title: String,
        tool: String,
    },
    /// What the session and its subagents, at any depth, have spent at list prices, and its
    /// budget when one is set: sent after each call that counts, the session's own after its
    /// `AssistantMessage`. Hosts show it from [`TreeCost::severity`] on.
    Cost {
        session_id: SessionId,
        cost: TreeCost,
    },
    /// Where the windows of the subscription that served the last call stand, at their pace.
    Quota {
        session_id: SessionId,
        windows: Vec<WindowPace>,
        /// The headers as the response gave them: `-p` prints them as a `rate_limit_event`.
        quota: Box<tmrw_provider::Quota>,
    },
    /// Two agents of the repository changed `file` in separate worktrees: expect a merge conflict.
    /// Both agents are told in their own conversation; the person sees it here.
    WorktreeConflict {
        session_id: SessionId,
        file: String,
        first: String,
        second: String,
    },
    /// The session reached a threshold of stagnation: the model is told to rewrite its plan or
    /// its todos, in a system message cleared after one step.
    Stagnation {
        session_id: SessionId,
        stuck: Stuck,
    },
    /// The steps of the plan, each time a `TodoWrite` rewrites them or a `Task` delegates the
    /// step in progress: what the detailed plan shows.
    Plan {
        session_id: SessionId,
        steps: Vec<PlanStep>,
    },
    /// A call of the session proved work done (a commit, a green verification, a pull request,
    /// a capture), taken from what the call really did. The steps of the plan completed after it
    /// carry it; the recap of the turn counts it.
    Proof {
        session_id: SessionId,
        proof: Proof,
    },
    /// The state the session pushes to the person ([`Progress`]): at the end of a step of the
    /// plan or of a turn, on a question, a permission or a failure, and at most every
    /// `progress.interval` of autonomous work. Hosts draw a fixed line from it, write it in the
    /// story and notify it.
    Progress {
        session_id: SessionId,
        progress: Progress,
    },
    /// The findings of a code review, as the model reported them with `ReportFindings`: once per
    /// review, most severe first, and again with their outcome after `--fix`. The journal holds
    /// the call that carries them.
    Findings {
        session_id: SessionId,
        findings: Findings,
    },
    /// Where the working copy of the session stands, as the host's [`Repository`] reads it:
    /// when the session opens and after each turn.
    Checkout {
        session_id: SessionId,
        checkout: Checkout,
    },
    /// The other sessions that wait for the user, each time the list changes. Nothing sends it
    /// before the daemon, which alone knows the sessions of other processes.
    Waiting {
        session_id: SessionId,
        sessions: Vec<WaitingSession>,
    },
    /// The prompts that wait in the queue ([`Command::Enqueue`]), in order, each time it changes.
    Queue {
        session_id: SessionId,
        prompts: Vec<QueuedPrompt>,
    },
    /// A queued prompt reached the model, before the [`Event::Queue`] without it.
    Delivered {
        session_id: SessionId,
        text: String,
        delivery: Delivery,
    },
    /// What [`Command::Undo`] came to.
    Undone {
        session_id: SessionId,
        undo: Result<Undo, SnapshotError>,
    },
    /// What [`Command::Rewind`] came to: the prompt the conversation was cut before, which the
    /// input takes back, when it was cut; what became of the files, when they were asked for.
    Rewound {
        session_id: SessionId,
        conversation: Result<Option<String>, String>,
        code: Option<Result<Undo, SnapshotError>>,
        /// The user's git moved to another commit since the point the files went back to.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        head_moved: Option<HeadMoved>,
    },
    /// The changes [`Command::Diff`] asked for, as a unified diff; empty when there are none.
    Diff {
        session_id: SessionId,
        scope: DiffScope,
        patch: Result<String, SnapshotError>,
    },
    /// The review of a turn that changed files ([`Command::Review`], [`Command::Revert`]): the
    /// one of `snapshot`, or the last one when `None`, as asked.
    Review {
        session_id: SessionId,
        review: Result<TurnReview, SnapshotError>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        snapshot: Option<String>,
    },
    /// The turn that just ended (or was interrupted) took the snapshot `snapshot` before its
    /// first change: what [`Command::Review`] and [`Command::Revert`] name it by later. A turn
    /// that changed nothing sends none.
    TurnSnapshot {
        session_id: SessionId,
        snapshot: String,
    },
    /// Closes a turn cut short by `Command::Interrupt`; no `TurnEnd` follows. What the turn kept
    /// and cut, and what still runs; empty when what was cut was no turn (a compaction, a hook).
    Interrupted {
        session_id: SessionId,
        interruption: Interruption,
    },
    /// The answer to [`Command::MissionView`] and to the gestures on a node: the graph as it
    /// stands now. `error` says why a gesture was refused.
    MissionView {
        session_id: SessionId,
        nodes: Vec<MissionNode>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// The answer to [`Command::StopBackground`]: how many tasks ran in the background and were
    /// stopped.
    BackgroundStopped {
        session_id: SessionId,
        count: usize,
    },
    /// The answer to [`Command::AgentView`]: what the subagent `id` said and did, as its journal
    /// holds it; `running` while its run goes on.
    AgentTranscript {
        session_id: SessionId,
        id: String,
        lines: Vec<AgentLine>,
        running: bool,
    },
    /// The answer to [`Command::AgentWrite`]; `error` says why it was not sent.
    AgentWritten {
        session_id: SessionId,
        id: String,
        error: Option<String>,
    },
    /// The answer to [`Command::CleanWorktrees`]: how many places of the pool were purged.
    WorktreesCleaned {
        session_id: SessionId,
        count: usize,
    },
    /// The answer to [`Command::Commands`]; `error` says why a visibility could not be saved.
    Commands {
        session_id: SessionId,
        entries: Vec<CommandEntry>,
        error: Option<String>,
    },
    /// The answer to [`Command::Title`]; `None` before the session has one.
    Title {
        session_id: SessionId,
        title: Option<String>,
    },
    /// The answer to [`Command::History`]: the prompts, newest first.
    History {
        session_id: SessionId,
        prompts: Vec<String>,
    },
    /// The answer to [`Command::Insights`]: where the report was written, `None` when no session
    /// qualified; `error` says why none was written.
    Insights {
        session_id: SessionId,
        path: Option<String>,
        error: Option<String>,
    },
    /// The answer to [`Command::Aside`]; `None` when the model gave none.
    AsideAnswer {
        session_id: SessionId,
        question: String,
        answer: Option<String>,
    },
    /// A prompt another client of the session sent (the web page of a terminal session): the
    /// terminal shows it as if typed there. The core never sends it; the control channel does.
    RemotePrompt {
        session_id: SessionId,
        text: String,
    },
    /// The answer to [`Command::Recap`]; `None` when the model gave none, or the conversation is
    /// empty.
    Recap {
        session_id: SessionId,
        recap: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        away: bool,
    },
    Error {
        session_id: SessionId,
        kind: ErrorKind,
        message: String,
    },
}
