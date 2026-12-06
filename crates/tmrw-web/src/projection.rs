//! The events of a session, as the web page of the session reads them: a pure projection, without
//! daemon or clock of its own (`now` comes with each event). It keeps the window of the last turns
//! only; the older ones are read again from the journal by pages ([`SessionProjection::dropped`]).

use std::collections::{BTreeMap, VecDeque};

use tmrw_config::Lang;
use tmrw_core::{
    Activity, EditDiff, Event, Interruption, PlanStep, Refusal, SessionId, StepState, TestReport,
    ToolTitle, TurnRecap, WindowPace,
};
use tmrw_provider::{ContentBlock, ResultBlock, ToolContent, Usage};
use tmrw_web_types::{
    Block, BodyPart, ChangedFile, CheckoutInfo, ContextGroup, ContextItem, ContextMap,
    DetailChange, DetailDelta, DiffKind, DiffLine, Heading, Mate, PermissionMode, QueuedItem,
    QuotaPace, Recap, ReviewSummary, Session, SessionDetail, SessionHead, SessionState, Step,
    StepKind, StepStatus, TermKind, TermLine, Timestamp, Todo, Turn, UserMessage, Waiting,
};

/// Turns kept in memory.
const WINDOW: usize = 24;
/// Lines of output kept on a step.
const OUTPUT_LINES: usize = 40;

/// What identifies a session and does not come from its events.
pub struct SessionIdentity {
    pub id: SessionId,
    pub title: String,
    pub project: String,
    pub account: String,
    pub model: String,
    pub host: String,
    pub worktree: String,
    pub journal: String,
    pub permission: PermissionMode,
    pub started_at: Timestamp,
    /// Why the auto mode has no classifier for this session, as its host's settings say.
    pub classifier: Option<tmrw_core::AutoUnavailable>,
    /// The version of the `tmrw` build that serves the session.
    pub version: String,
}

/// The state of one session, fed one event at a time.
pub struct SessionProjection {
    identity: SessionIdentity,
    seq: u64,
    state: SessionState,
    status: String,
    branch: String,
    turns: VecDeque<Turn>,
    dropped: u64,
    pending_prompt: Option<(String, Timestamp)>,
    turn_started: u64,
    turn_cost: f64,
    streaming_text: Option<String>,
    thinking: Option<String>,
    recap: TurnRecap,
    edits: BTreeMap<String, EditDiff>,
    calls: BTreeMap<String, usize>,
    plan: Vec<PlanStep>,
    subagents: BTreeMap<String, u64>,
    files: BTreeMap<String, (u32, u32)>,
    context: ContextMap,
    context_pct: u8,
    cache_pct: u8,
    cost: String,
    budget_pct: Option<u16>,
    standing: Option<tmrw_web_types::AccountStanding>,
    queued: Vec<QueuedItem>,
    waiting: Option<Waiting>,
    quota: Option<Vec<QuotaPace>>,
    checkout: Option<CheckoutInfo>,
    review: Option<ReviewSummary>,
    diff: Option<tmrw_web_types::DiffSheet>,
    asks: Vec<tmrw_web_types::Ask>,
    permissions: Vec<tmrw_web_types::Permission>,
    mission: Vec<tmrw_web_types::MissionNode>,
    /// The calls that may launch a background task, by call id, until their result names it.
    launching: BTreeMap<String, tmrw_web_types::BackgroundTask>,
    tasks: Vec<tmrw_web_types::BackgroundTask>,
    commands: Vec<tmrw_core::CommandEntry>,
    history: Vec<String>,
    story: Option<tmrw_web_types::AgentStory>,
    /// The state the session last pushed.
    progress: Option<tmrw_web_types::ProgressLine>,
    /// The fast tier is on, which keeps the auto mode out of reach.
    fast: bool,
}

impl SessionProjection {
    pub fn new(identity: SessionIdentity) -> Self {
        Self {
            identity,
            seq: 0,
            state: SessionState::Waiting,
            status: String::new(),
            branch: String::new(),
            turns: VecDeque::new(),
            dropped: 0,
            pending_prompt: None,
            turn_started: 0,
            turn_cost: 0.0,
            streaming_text: None,
            thinking: None,
            recap: TurnRecap::default(),
            edits: BTreeMap::new(),
            calls: BTreeMap::new(),
            plan: Vec::new(),
            subagents: BTreeMap::new(),
            files: BTreeMap::new(),
            context: ContextMap {
                total_k: 0,
                free_k: 0,
                compaction_k: 0,
                groups: Vec::new(),
                pins: Vec::new(),
            },
            context_pct: 0,
            cache_pct: 0,
            cost: money(0.0),
            budget_pct: None,
            standing: None,
            queued: Vec::new(),
            waiting: None,
            quota: None,
            checkout: None,
            review: None,
            diff: None,
            asks: Vec::new(),
            permissions: Vec::new(),
            mission: Vec::new(),
            launching: BTreeMap::new(),
            tasks: Vec::new(),
            commands: Vec::new(),
            history: Vec::new(),
            story: None,
            progress: None,
            fast: false,
        }
    }

    /// The questions of the model that wait for an answer.
    pub fn asks(&self) -> &[tmrw_web_types::Ask] {
        &self.asks
    }

    /// The permissions that wait for an answer.
    pub fn permissions(&self) -> &[tmrw_web_types::Permission] {
        &self.permissions
    }

    /// The number of the last delta.
    pub fn seq(&self) -> u64 {
        self.seq
    }

    /// Turns that left the window since the start: the journal holds them.
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    /// The prompt the next turn answers, which no event carries.
    /// A read-only page of a subagent from its journaled `messages`: each prompt it got opens a
    /// turn that its answers and calls fill; `ended` closes the last one.
    pub fn replay(
        identity: SessionIdentity,
        messages: &[tmrw_provider::Message],
        ended: bool,
    ) -> Self {
        let at = identity.started_at.max(0) as u64;
        let session_id = identity.id.clone();
        let mut page = Self::new(identity);
        let end = Event::TurnEnd {
            session_id: session_id.clone(),
            stop_reason: tmrw_provider::StopReason::EndTurn,
            usage: Usage::default(),
        };
        let start = Event::TurnStarted {
            session_id: session_id.clone(),
            at,
        };
        let mut open = false;
        for message in messages {
            if message.role == tmrw_provider::Role::Assistant {
                if !open {
                    page.apply(&start, at);
                    open = true;
                }
                page.apply(
                    &Event::AssistantMessage {
                        session_id: session_id.clone(),
                        message: message.clone(),
                        usage: Usage::default(),
                        stop_reason: tmrw_provider::StopReason::EndTurn,
                        api_ms: 0,
                        effort: None,
                    },
                    at,
                );
                for block in &message.content {
                    if let ContentBlock::ToolUse { id, name, input } = block {
                        let call = Event::ToolCall {
                            session_id: session_id.clone(),
                            id: id.clone(),
                            name: name.clone(),
                            input: input.clone(),
                        };
                        page.apply(&call, at);
                    }
                }
                continue;
            }
            let text: String = message
                .content
                .iter()
                .filter_map(|block| match block {
                    ContentBlock::Text { text, .. } => Some(text.as_str()),
                    _ => None,
                })
                .collect();
            if !text.is_empty() {
                if open {
                    page.apply(&end, at);
                }
                page.submitted(text, at as Timestamp);
                page.apply(&start, at);
                open = true;
            }
            for block in &message.content {
                if let ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    is_error,
                } = block
                {
                    let result = Event::ToolResult {
                        session_id: session_id.clone(),
                        id: tool_use_id.clone(),
                        content: content.clone(),
                        is_error: *is_error,
                        refusal: None,
                        masked: 0,
                    };
                    page.apply(&result, at);
                }
            }
        }
        if open && ended {
            page.apply(&end, at);
        }
        page
    }

    pub fn submitted(&mut self, text: String, at: Timestamp) {
        self.pending_prompt = Some((text, at));
    }

    pub fn head(&self) -> SessionHead {
        let id = &self.identity;
        SessionHead {
            id: id.id.0.clone(),
            title: id.title.clone(),
            state: self.state,
            branch: self.branch.clone(),
            project: id.project.clone(),
            ticket: None,
            context_pct: self.context_pct,
            cache_pct: self.cache_pct,
            cost: self.cost.clone(),
            budget_pct: self.budget_pct,
            model: id.model.clone(),
            account: id.account.clone(),
            permission: id.permission,
            worktree: id.worktree.clone(),
            journal: id.journal.clone(),
            host: id.host.clone(),
            version: id.version.clone(),
            auto_unavailable: match self.fast {
                true => Some(tmrw_core::AutoUnavailable::FastMode),
                false => id.classifier,
            },
            standing: self.standing.clone(),
        }
    }

    /// The line of the session in the Vue and in Sessions.
    pub fn row(&self) -> Session {
        let ended = matches!(self.state, SessionState::Done | SessionState::Failed);
        Session {
            id: self.identity.id.0.clone(),
            title: self.identity.title.clone(),
            project: self.identity.project.clone(),
            branch: self.branch.clone(),
            state: self.state,
            status: self.status.clone(),
            account: self.identity.account.clone(),
            started_at: self.identity.started_at,
            ended_at: ended.then_some(self.identity.started_at.max(self.turn_started as i64)),
            objective: None,
            ticket: None,
            segments: Vec::new(),
            host: None,
            progress: self.progress.clone(),
        }
    }

    /// The account of the session and what its windows leave, as the host reads them now.
    pub fn stand(&mut self, standing: Option<tmrw_web_types::AccountStanding>) {
        self.standing = standing;
    }

    pub fn detail(&self) -> SessionDetail {
        SessionDetail {
            seq: self.seq,
            head: self.head(),
            turns: self.turns.iter().cloned().collect(),
            team: self.team(),
            todos: self.todos(),
            files: self.changed_files(),
            context: self.context.clone(),
            queued: self.queued.clone(),
            waiting: self.waiting.clone(),
            quota: self.quota.clone(),
            checkout: self.checkout.clone(),
            review: self.review.clone(),
            diff: self.diff.clone(),
            asks: self.asks.clone(),
            permissions: self.permissions.clone(),
            mission: self.mission.clone(),
            tasks: self.tasks.clone(),
            commands: self.commands.clone(),
            history: self.history.clone(),
            story: self.story.clone(),
            progress: self.progress.clone(),
        }
    }

    /// Takes one event of the session, at `now` (Unix seconds); the changes it makes, numbered.
    pub fn apply(&mut self, event: &Event, now: u64) -> Vec<DetailDelta> {
        let mut changes = Vec::new();
        if event_session(event) == Some(&self.identity.id) {
            self.project(event, now, &mut changes);
        }
        changes
            .into_iter()
            .map(|change| {
                self.seq += 1;
                DetailDelta {
                    seq: self.seq,
                    change,
                }
            })
            .collect()
    }

    fn project(&mut self, event: &Event, now: u64, out: &mut Vec<DetailChange>) {
        match event {
            Event::TurnStarted { at, .. } => self.begin_turn(*at, out),
            Event::FastModeChanged { on, .. } => {
                self.fast = *on;
                out.push(DetailChange::HeadSet { head: self.head() });
            }
            Event::TextDelta { text, .. } => self.text_delta(text, out),
            Event::ThinkingDelta { text, .. } => self.thinking_delta(text, out),
            Event::AssistantMessage { message, usage, .. } => {
                self.assistant_message(message.content.iter(), usage, out)
            }
            Event::ToolCall {
                id, name, input, ..
            } => {
                if let Some(task) = launched_task(name, input, now) {
                    self.launching.insert(id.clone(), task);
                }
                self.tool_call(id, name, input, now, out)
            }
            Event::ToolProgress { id, lines, .. } => self.tool_progress(id, lines, out),
            Event::BashEditDiff { id, diff, .. } => self.bash_diff(id, diff, out),
            Event::Security { id, event, .. } => {
                if let Some(reason) = event.accord() {
                    self.update_step(id, out, |step| {
                        step.body.push(BodyPart::Allowed {
                            reason: reason.to_owned(),
                        })
                    });
                }
            }
            Event::ToolResult {
                id,
                content,
                is_error,
                refusal,
                ..
            } => {
                if let Some(mut task) = self.launching.remove(id)
                    && !*is_error
                    && let Some(launched) = launched_id(&content.text())
                {
                    task.id = launched;
                    self.tasks.push(task);
                    out.push(DetailChange::TasksSet {
                        tasks: self.tasks.clone(),
                    });
                }
                self.tool_result(id, content, *is_error, refusal.as_ref(), out)
            }
            Event::BackgroundResult {
                id,
                content,
                is_error,
                ..
            } => {
                if let Some(task) = self
                    .tasks
                    .iter_mut()
                    .find(|task| task.ended_at.is_none() && task.id == *id)
                {
                    task.ended_at = Some(now as i64);
                    task.state = if *is_error {
                        SessionState::Failed
                    } else {
                        SessionState::Done
                    };
                    task.report = content.text();
                    out.push(DetailChange::TasksSet {
                        tasks: self.tasks.clone(),
                    });
                }
            }
            Event::SubagentActivity {
                id, title, tool, ..
            } => {
                if let Some(task) = self
                    .tasks
                    .iter_mut()
                    .find(|task| task.ended_at.is_none() && task.id == *id)
                {
                    task.doing = Some(title.clone());
                    task.tool = Some(tool.clone());
                    task.seen_at = Some(now as i64);
                    task.asking = None;
                    out.push(DetailChange::TasksSet {
                        tasks: self.tasks.clone(),
                    });
                }
            }
            Event::AgentTranscript {
                id, lines, running, ..
            } => {
                let story = tmrw_web_types::AgentStory {
                    id: id.clone(),
                    lines: lines
                        .iter()
                        .map(|line| tmrw_web_types::StoryLine {
                            role: line.role.clone(),
                            text: line.text.clone(),
                        })
                        .collect(),
                    running: *running,
                };
                self.story = Some(story.clone());
                out.push(DetailChange::StorySet { story });
            }
            Event::BackgroundStopped { .. } => {
                for task in self.tasks.iter_mut().filter(|task| task.ended_at.is_none()) {
                    task.ended_at = Some(now as i64);
                    task.state = SessionState::Paused;
                }
                out.push(DetailChange::TasksSet {
                    tasks: self.tasks.clone(),
                });
            }
            Event::TurnEnd { usage, .. } => self.end_turn(usage, now, out),
            Event::ExecutorTurn { model, .. } => {
                self.identity.model = model.clone();
                out.push(DetailChange::HeadSet { head: self.head() });
            }
            Event::Context { report, .. } => self.context_report(report, out),
            Event::ContextChanged {
                change: tmrw_core::ContextChange::Pinned { text },
                ..
            } => {
                if !self.context.pins.contains(text) {
                    self.context.pins.push(text.clone());
                }
                out.push(DetailChange::ContextSet {
                    context: self.context.clone(),
                });
            }
            Event::Compacted {
                tokens_before,
                tokens_after,
                ..
            } => {
                let text = format!(
                    "Context compacted: {} k → {} k",
                    tokens_before / 1000,
                    tokens_after / 1000
                );
                // `compact`: shown as an info notice with the way back to the full history.
                self.notice("compact", text, out);
            }
            Event::CompactionFailed { message, .. } => {
                self.notice("warn", format!("Compaction failed: {message}"), out);
            }
            Event::PermissionRequest {
                id,
                question,
                agent,
                ..
            } => {
                if let Some(task) = agent.as_ref().and_then(|agent| {
                    self.tasks
                        .iter_mut()
                        .find(|task| task.ended_at.is_none() && task.id == *agent)
                }) {
                    task.asking = Some(id.clone());
                    out.push(DetailChange::TasksSet {
                        tasks: self.tasks.clone(),
                    });
                }
                if let tmrw_tools::Topic::Inquiry(inquiry) = &question.topic {
                    self.asks.push(tmrw_web_types::Ask {
                        id: id.clone(),
                        agent: question.agent.clone(),
                        questions: inquiry
                            .questions()
                            .iter()
                            .map(|q| tmrw_web_types::AskQuestion {
                                question: q.question.clone(),
                                header: q.header.clone(),
                                multi_select: q.multi_select,
                                options: q
                                    .options
                                    .iter()
                                    .map(|o| tmrw_web_types::AskOption {
                                        label: o.label.clone(),
                                        description: o.description.clone(),
                                        preview: o.preview.clone(),
                                    })
                                    .collect(),
                            })
                            .collect(),
                    });
                    out.push(DetailChange::AsksSet {
                        asks: self.asks.clone(),
                    });
                } else {
                    self.permissions.push(permission(id, question));
                    out.push(DetailChange::PermissionsSet {
                        permissions: self.permissions.clone(),
                    });
                }
                self.state = SessionState::Waiting;
                self.status = format!("waits for an answer for {}", question.tool);
                self.waiting = Some(Waiting {
                    what: self.status.clone(),
                    since: now as i64,
                });
                out.push(DetailChange::WaitingSet {
                    waiting: self.waiting.clone(),
                });
                out.push(DetailChange::HeadSet { head: self.head() });
            }
            Event::PermissionWithdrawn { id, .. } => {
                let mut settled = false;
                for task in &mut self.tasks {
                    if task.asking.as_ref() == Some(id) {
                        task.asking = None;
                        settled = true;
                    }
                }
                if settled {
                    out.push(DetailChange::TasksSet {
                        tasks: self.tasks.clone(),
                    });
                }
                let before = self.permissions.len();
                self.permissions.retain(|permission| &permission.id != id);
                if self.permissions.len() != before {
                    out.push(DetailChange::PermissionsSet {
                        permissions: self.permissions.clone(),
                    });
                }
            }
            Event::Rewound {
                head_moved: Some(moved),
                conversation,
                ..
            } => {
                self.notice("warn", head_moved_notice(moved), out);
                if let Ok(Some(prompt)) = conversation {
                    self.rewind_cut(prompt, out);
                }
            }
            Event::Rewound {
                conversation: Ok(Some(prompt)),
                ..
            } => self.rewind_cut(prompt, out),
            Event::InboundHeld { from, .. } => {
                self.state = SessionState::Waiting;
                self.status = format!("waits for approval of a message from {from}");
                self.waiting = Some(Waiting {
                    what: self.status.clone(),
                    since: now as i64,
                });
                out.push(DetailChange::WaitingSet {
                    waiting: self.waiting.clone(),
                });
                out.push(DetailChange::HeadSet { head: self.head() });
            }
            Event::SubagentUsage { model, usage, .. } => {
                *self.subagents.entry(model.clone()).or_default() +=
                    usage.context_tokens() + usage.output_tokens;
                out.push(DetailChange::TeamSet { team: self.team() });
            }
            Event::Cost { cost, .. } => {
                self.cost = money(cost.spent_usd());
                self.budget_pct = cost.percent();
                out.push(DetailChange::HeadSet { head: self.head() });
            }
            Event::Quota { windows, .. } => {
                self.quota = Some(windows.iter().map(quota_pace).collect());
                out.push(DetailChange::QuotaSet {
                    quota: self.quota.clone().unwrap_or_default(),
                });
            }
            Event::Plan { steps, .. } => {
                self.plan = steps.clone();
                out.push(DetailChange::TodosSet {
                    todos: self.todos(),
                });
                out.push(DetailChange::TeamSet { team: self.team() });
            }
            Event::Progress { progress, .. } => {
                let line = tmrw_web_types::ProgressLine::of(progress);
                self.progress = Some(line.clone());
                out.push(DetailChange::ProgressSet { progress: line });
                let done = progress
                    .done()
                    .iter()
                    .map(|item| match item.proof() {
                        Some(proof) => format!("{} ({proof})", item.text()),
                        None => item.text().to_owned(),
                    })
                    .collect();
                let unverified = progress
                    .done()
                    .iter()
                    .filter(|item| item.unverified())
                    .map(|item| item.text().to_owned())
                    .collect();
                let block = Block::Progress {
                    done,
                    unverified,
                    doing: progress.doing().to_vec(),
                    next: progress.next().map(str::to_owned),
                };
                self.add_block(block, out);
            }
            Event::Proof { proof, .. } => self.recap.proved(proof),
            Event::Findings { findings, .. } => {
                let findings = findings
                    .findings()
                    .iter()
                    .map(|finding| tmrw_web_types::Finding {
                        file: finding.file().to_owned(),
                        line: finding.line().map(|line| line as u32),
                        summary: finding.summary().to_owned(),
                        failure_scenario: finding.failure_scenario().to_owned(),
                        label: finding.label().to_owned(),
                        severity: finding.severity().map(|s| s.as_str().to_owned()),
                        verdict: finding.verdict().map(|v| v.as_str().to_owned()),
                        outcome: finding.outcome().map(|o| o.as_str().to_owned()),
                    })
                    .collect();
                self.add_block(Block::Findings { findings }, out);
            }
            Event::Checkout { checkout, .. } => {
                self.branch = checkout.branch().unwrap_or_default().to_owned();
                self.checkout = Some(CheckoutInfo {
                    worktree: checkout.worktree().to_owned(),
                    branch: checkout.branch().map(str::to_owned),
                    ahead: checkout.ahead(),
                    changed: checkout.changed(),
                });
                if let Some(checkout) = self.checkout.clone() {
                    out.push(DetailChange::CheckoutSet { checkout });
                }
                out.push(DetailChange::HeadSet { head: self.head() });
            }
            Event::Queue { prompts, .. } => {
                self.queued = prompts
                    .iter()
                    .map(|p| QueuedItem {
                        id: p.id(),
                        text: p.text().to_owned(),
                        after_turn: p.after_turn(),
                    })
                    .collect();
                out.push(DetailChange::QueuedSet {
                    queued: self.queued.clone(),
                });
            }
            Event::MissionView { nodes, .. } => {
                self.mission = nodes
                    .iter()
                    .map(|node| tmrw_web_types::MissionNode {
                        node: node.node as u32,
                        kind: node.kind.clone(),
                        title: node.title.clone(),
                        state: node.state.clone(),
                        depends_on: node.depends_on.iter().map(|id| *id as u32).collect(),
                        attempt: node.attempt,
                        cost_micro_usd: node.cost_micro_usd.clamp(0, i64::from(u32::MAX)) as u32,
                    })
                    .collect();
                out.push(DetailChange::MissionSet {
                    mission: self.mission.clone(),
                });
            }
            Event::Review {
                review: Ok(review), ..
            } => {
                self.review = Some(ReviewSummary {
                    files: review.files().len() as u32,
                    added: review.added() as u32,
                    removed: review.removed() as u32,
                    undone: review.undone() as u32,
                    earlier: review.earlier(),
                });
                if let Some(review) = self.review.clone() {
                    out.push(DetailChange::ReviewSet { review });
                }
            }
            Event::Diff { scope, patch, .. } => {
                let (patch, error) = match patch {
                    Ok(patch) => (patch.clone(), None),
                    Err(tmrw_core::SnapshotError::Failed { message }) => {
                        (String::new(), Some(message.clone()))
                    }
                    Err(tmrw_core::SnapshotError::Unavailable) => {
                        (String::new(), Some("snapshots unavailable".to_owned()))
                    }
                };
                let diff = tmrw_web_types::DiffSheet {
                    scope: *scope,
                    patch,
                    error,
                };
                self.diff = Some(diff.clone());
                out.push(DetailChange::DiffSet { diff });
            }
            Event::Interrupted { interruption, .. } => self.interrupted(interruption, out),
            Event::AccountSwitch { switch, .. } => self.notice(
                "info",
                format!(
                    "Account {}: {} → {} ({})",
                    switch.provider, switch.from, switch.to, switch.reason
                ),
                out,
            ),
            Event::ModelFallback { fallback, .. } => self.notice(
                "warn",
                format!(
                    "Model fallback: {} → {} ({})",
                    fallback.from, fallback.to, fallback.reason
                ),
                out,
            ),
            Event::HookWarning { message, .. } => self.notice("warn", message.clone(), out),
            Event::PromptStopped { message, .. } => self.notice("warn", message.clone(), out),
            Event::WorktreeConflict {
                file,
                first,
                second,
                ..
            } => self.notice(
                "warn",
                format!("Likely worktree conflict on {file}: {first} and {second} both changed it"),
                out,
            ),
            Event::TaskEstimated {
                announcement,
                over_budget,
                ..
            } => self.notice(
                if *over_budget { "warn" } else { "info" },
                announcement.clone(),
                out,
            ),
            Event::WorktreesCleaned { count, .. } => {
                self.notice("info", format!("{count} pool worktrees cleaned"), out)
            }
            Event::Commands { entries, error, .. } => {
                self.commands = entries.clone();
                out.push(DetailChange::CommandsSet {
                    commands: entries.clone(),
                });
                if let Some(error) = error {
                    self.notice("error", format!("/skills : {error}"), out);
                }
            }
            Event::Title { title, .. } => {
                if let Some(title) = title
                    && *title != self.identity.title
                {
                    self.identity.title = title.clone();
                    out.push(DetailChange::HeadSet { head: self.head() });
                }
            }
            Event::History { prompts, .. } => {
                self.history = prompts.clone();
                out.push(DetailChange::HistorySet {
                    history: prompts.clone(),
                });
            }
            Event::Insights { path, error, .. } => {
                let (level, text) = match (path, error) {
                    (_, Some(error)) => ("error", format!("/insights : {error}")),
                    (Some(path), None) => ("info", format!("Report written: {path}")),
                    (None, None) => ("info", "No session to report".to_owned()),
                };
                self.notice(level, text, out)
            }
            Event::Error { message, .. } => {
                self.notice("error", message.clone(), out);
                self.state = SessionState::Failed;
                self.status = message.clone();
                self.fail_running(out);
                out.push(DetailChange::HeadSet { head: self.head() });
            }
            _ => {}
        }
    }

    /// `/rewind` cut the conversation before `prompt`: the turns from there go.
    fn rewind_cut(&mut self, prompt: &str, out: &mut Vec<DetailChange>) {
        if let Some(at) = self.turns.iter().rposition(|turn| turn.user.text == prompt) {
            let from = self.turns[at].id.clone();
            self.turns.truncate(at);
            out.push(DetailChange::TurnsCut { from });
        }
    }

    fn notice(&mut self, level: &str, text: String, out: &mut Vec<DetailChange>) {
        self.add_block(
            Block::Notice {
                level: level.into(),
                text,
            },
            out,
        );
    }

    fn clear_asks(&mut self, out: &mut Vec<DetailChange>) {
        if !self.asks.is_empty() {
            self.asks.clear();
            out.push(DetailChange::AsksSet { asks: Vec::new() });
        }
        if !self.permissions.is_empty() {
            self.permissions.clear();
            out.push(DetailChange::PermissionsSet {
                permissions: Vec::new(),
            });
        }
    }

    fn begin_turn(&mut self, at: u64, out: &mut Vec<DetailChange>) {
        let (text, sent) = self
            .pending_prompt
            .take()
            .unwrap_or((String::new(), at as i64));
        self.turn_started = at;
        self.turn_cost = 0.0;
        self.recap = TurnRecap::default();
        self.streaming_text = None;
        self.thinking = None;
        self.state = SessionState::Working;
        self.status = "working".into();
        self.waiting = Some(Waiting {
            what: "reads your request".into(),
            since: at as i64,
        });
        let turn = Turn {
            id: format!("t{}", self.dropped + self.turns.len() as u64 + 1),
            user: UserMessage {
                text,
                at: sent,
                attachments: Vec::new(),
            },
            blocks: Vec::new(),
            recap: None,
        };
        self.turns.push_back(turn.clone());
        while self.turns.len() > WINDOW {
            self.turns.pop_front();
            self.dropped += 1;
        }
        out.push(DetailChange::TurnAdd { turn });
        out.push(DetailChange::WaitingSet {
            waiting: self.waiting.clone(),
        });
        out.push(DetailChange::HeadSet { head: self.head() });
    }

    fn text_delta(&mut self, text: &str, out: &mut Vec<DetailChange>) {
        self.close_thinking(out);
        let all = self.streaming_text.get_or_insert_with(String::new);
        all.push_str(text);
        let block = Block::Text { text: all.clone() };
        self.set_streaming(block, out);
    }

    fn thinking_delta(&mut self, text: &str, out: &mut Vec<DetailChange>) {
        let all = self.thinking.get_or_insert_with(String::new);
        all.push_str(text);
        let step = Step {
            id: "thinking".into(),
            kind: StepKind::Reasoning,
            title: "Thinking".into(),
            heading: None,
            summary: None,
            added: None,
            removed: None,
            status: StepStatus::Running,
            body: vec![BodyPart::Text { text: all.clone() }],
        };
        self.set_streaming(Block::Step { step }, out);
    }

    /// Replaces the last block when it is the one that streams, else appends.
    fn set_streaming(&mut self, block: Block, out: &mut Vec<DetailChange>) {
        let Some(turn) = self.turns.back_mut() else {
            return;
        };
        let streaming = match (turn.blocks.last(), &block) {
            (Some(Block::Text { .. }), Block::Text { .. }) => true,
            (Some(Block::Step { step }), Block::Step { .. }) => step.id == "thinking",
            _ => false,
        };
        let index = turn.blocks.len() - usize::from(streaming);
        if streaming {
            turn.blocks[index] = block.clone();
        } else {
            turn.blocks.push(block.clone());
        }
        out.push(DetailChange::BlockSet {
            turn: turn.id.clone(),
            index: index as u32,
            block,
        });
    }

    fn close_thinking(&mut self, out: &mut Vec<DetailChange>) {
        if self.thinking.take().is_none() {
            return;
        }
        let Some(turn) = self.turns.back_mut() else {
            return;
        };
        let last = turn.blocks.len() - 1;
        if let Some(Block::Step { step }) = turn.blocks.last_mut()
            && step.id == "thinking"
        {
            step.status = StepStatus::Done;
            step.id = format!("thought-{last}");
            out.push(DetailChange::BlockSet {
                turn: turn.id.clone(),
                index: last as u32,
                block: Block::Step { step: step.clone() },
            });
        }
    }

    fn assistant_message<'a>(
        &mut self,
        blocks: impl Iterator<Item = &'a ContentBlock>,
        usage: &Usage,
        out: &mut Vec<DetailChange>,
    ) {
        self.close_thinking(out);
        let text: String = blocks
            .filter_map(|block| match block {
                ContentBlock::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        if !text.is_empty() {
            self.streaming_text = Some(text.clone());
            self.set_streaming(Block::Text { text }, out);
        }
        self.streaming_text = None;
        self.turn_cost += usage.cost_usd(&self.identity.model).unwrap_or(0.0);
        let window = self.context.total_k as u64 * 1000;
        if let Some(pct) = (usage.context_tokens() * 100).checked_div(window) {
            self.context_pct = pct.min(100) as u8;
        }
        let total = usage.context_tokens();
        if let Some(pct) = (usage.cache_read_input_tokens * 100).checked_div(total) {
            self.cache_pct = pct as u8;
        }
        out.push(DetailChange::HeadSet { head: self.head() });
    }

    fn tool_call(
        &mut self,
        id: &str,
        name: &str,
        input: &serde_json::Value,
        now: u64,
        out: &mut Vec<DetailChange>,
    ) {
        self.streaming_text = None;
        let activity = Activity::of(name, input);
        let (kind, title) = describe(&activity);
        let words = ToolTitle::of(name, input);
        let heading = Some(Heading {
            fr: words.title(Lang::Fr),
            en: words.title(Lang::En),
        });
        let mut body = Vec::new();
        let diff = EditDiff::of(name, input);
        let (mut added, mut removed) = (None, None);
        if let Some(diff) = diff {
            added = Some(diff.added() as u32);
            removed = Some(diff.removed() as u32);
            body.push(BodyPart::Diff {
                hunk: diff.path().to_owned(),
                lines: diff
                    .lines()
                    .iter()
                    .map(|line| DiffLine {
                        kind: match line.change {
                            tmrw_core::Change::Added => DiffKind::Added,
                            tmrw_core::Change::Removed => DiffKind::Removed,
                        },
                        text: line.text.clone(),
                    })
                    .collect(),
            });
            self.edits.insert(id.to_owned(), diff);
        }
        let step = Step {
            id: id.to_owned(),
            kind,
            title,
            heading,
            summary: None,
            added,
            removed,
            status: StepStatus::Running,
            body,
        };
        self.waiting = Some(Waiting {
            what: self.status.clone(),
            since: now as i64,
        });
        if let Some(index) = self.add_block(Block::Step { step }, out) {
            self.calls.insert(id.to_owned(), index);
        }
        out.push(DetailChange::WaitingSet { waiting: None });
        self.waiting = None;
    }

    fn tool_progress(&mut self, id: &str, lines: &[String], out: &mut Vec<DetailChange>) {
        self.update_step(id, out, |step| {
            step.body = vec![BodyPart::Terminal {
                lines: terminal(lines.iter().map(String::as_str)),
            }];
        });
    }

    fn bash_diff(&mut self, id: &str, diff: &tmrw_core::BashEditDiff, out: &mut Vec<DetailChange>) {
        self.update_step(id, out, |step| {
            for file in diff.files() {
                let lines = file
                    .hunks()
                    .iter()
                    .flat_map(|hunk| hunk.lines())
                    .filter_map(|line| {
                        let kind = match line.chars().next()? {
                            '+' => DiffKind::Added,
                            '-' => DiffKind::Removed,
                            _ => return None,
                        };
                        Some(DiffLine {
                            kind,
                            text: line[1..].to_owned(),
                        })
                    })
                    .collect();
                step.body.push(BodyPart::Diff {
                    hunk: file.path().to_owned(),
                    lines,
                });
            }
        });
    }

    fn tool_result(
        &mut self,
        id: &str,
        content: &ToolContent,
        is_error: bool,
        refusal: Option<&Refusal>,
        out: &mut Vec<DetailChange>,
    ) {
        let text = content_text(content);
        let edit = self.edits.remove(id);
        let report = (!is_error).then(|| TestReport::read(&text)).flatten();
        if !is_error {
            if let Some(diff) = &edit {
                self.recap.edited(diff);
                let file = self.files.entry(diff.path().to_owned()).or_default();
                file.0 += diff.added() as u32;
                file.1 += diff.removed() as u32;
                out.push(DetailChange::FilesSet {
                    files: self.changed_files(),
                });
            }
            if let Some(report) = &report {
                self.recap.tested(report);
            }
        }
        let summary = report
            .as_ref()
            .map(|r| format!("{} passed, {} failed", r.passed(), r.failed()))
            .or_else(|| (!text.is_empty()).then(|| format!("{} lines", text.lines().count())));
        self.update_step(id, out, |step| {
            step.status = if is_error {
                StepStatus::Failed
            } else {
                StepStatus::Done
            };
            step.summary = summary;
            if let Some(refusal) = refusal {
                step.body.push(BodyPart::Refused {
                    by: refusal_source(refusal).into(),
                    detail: refusal_detail(refusal),
                });
            } else if step.kind == StepKind::Bash || is_error {
                step.body
                    .retain(|part| !matches!(part, BodyPart::Terminal { .. }));
                step.body.push(BodyPart::Terminal {
                    lines: terminal(text.lines()),
                });
            }
        });
        if self.state == SessionState::Waiting {
            self.state = SessionState::Working;
            self.status = "working".into();
            self.waiting = None;
            self.clear_asks(out);
            out.push(DetailChange::WaitingSet { waiting: None });
            out.push(DetailChange::HeadSet { head: self.head() });
        }
    }

    fn end_turn(&mut self, usage: &Usage, now: u64, out: &mut Vec<DetailChange>) {
        self.close_thinking(out);
        let cost = usage
            .cost_usd(&self.identity.model)
            .unwrap_or(self.turn_cost);
        let recap = Recap {
            files: self.recap.file_count() as u32,
            tests: self.recap.tests().map(|(passed, failed)| {
                if failed == 0 {
                    format!("{passed} tests pass")
                } else {
                    format!("{failed} tests fail out of {}", passed + failed)
                }
            }),
            secs: now.saturating_sub(self.turn_started) as u32,
            cost: money(cost),
            proofs: self.recap.proofs().to_vec(),
        };
        if let Some(turn) = self.turns.back_mut() {
            turn.recap = Some(recap.clone());
            out.push(DetailChange::RecapSet {
                turn: turn.id.clone(),
                recap,
            });
        }
        self.fail_running(out);
        self.state = SessionState::Done;
        self.status = "done".into();
        self.waiting = None;
        self.clear_asks(out);
        out.push(DetailChange::WaitingSet { waiting: None });
        out.push(DetailChange::HeadSet { head: self.head() });
    }

    fn interrupted(&mut self, interruption: &Interruption, out: &mut Vec<DetailChange>) {
        self.fail_running(out);
        self.add_block(
            Block::Interrupted {
                kept_results: interruption.results(),
                cut_calls: interruption.cut().len() as u32,
                edited: interruption.edits().to_vec(),
                background: interruption.background(),
            },
            out,
        );
        self.state = SessionState::Paused;
        self.status = "interrompu".into();
        self.waiting = None;
        self.clear_asks(out);
        out.push(DetailChange::WaitingSet { waiting: None });
        out.push(DetailChange::HeadSet { head: self.head() });
    }

    fn context_report(&mut self, report: &tmrw_core::ContextReport, out: &mut Vec<DetailChange>) {
        let k = |tokens: u64| (tokens / 1000) as u32;
        let parts = &report.parts;
        let used = report.measured.unwrap_or_else(|| parts.total());
        let pins = std::mem::take(&mut self.context.pins);
        self.context = ContextMap {
            pins,
            total_k: k(report.window),
            free_k: k(report.window.saturating_sub(used)),
            compaction_k: k(report.quality),
            groups: std::iter::once(ContextGroup {
                name: "Contexte".into(),
                class: 0,
                items: [
                    ("System", parts.system),
                    ("Instructions", parts.instructions),
                    ("Tools", parts.tools),
                    ("History", parts.history),
                    ("Tool results", parts.tool_outputs),
                ]
                .into_iter()
                .map(|(name, tokens)| ContextItem {
                    name: name.into(),
                    k: k(tokens),
                })
                .collect(),
            })
            .chain((!report.plugins.is_empty()).then(|| {
                ContextGroup {
                    name: "Extensions".into(),
                    class: 1,
                    items: report
                        .plugins
                        .iter()
                        .map(|entry| ContextItem {
                            name: entry.plugin.clone(),
                            k: k(entry.tokens),
                        })
                        .collect(),
                }
            }))
            .collect(),
        };
        if let Some(pct) = (used * 100).checked_div(report.window) {
            self.context_pct = pct.min(100) as u8;
        }
        let cache = &report.cache;
        let total = cache.read + cache.written + cache.input;
        if let Some(pct) = (cache.read * 100).checked_div(total) {
            self.cache_pct = pct as u8;
        }
        out.push(DetailChange::ContextSet {
            context: self.context.clone(),
        });
        out.push(DetailChange::HeadSet { head: self.head() });
    }

    /// Appends a block to the current turn; its index.
    fn add_block(&mut self, block: Block, out: &mut Vec<DetailChange>) -> Option<usize> {
        let turn = self.turns.back_mut()?;
        turn.blocks.push(block.clone());
        let index = turn.blocks.len() - 1;
        out.push(DetailChange::BlockSet {
            turn: turn.id.clone(),
            index: index as u32,
            block,
        });
        Some(index)
    }

    fn update_step(&mut self, id: &str, out: &mut Vec<DetailChange>, edit: impl FnOnce(&mut Step)) {
        let Some(&index) = self.calls.get(id) else {
            return;
        };
        let Some(turn) = self.turns.back_mut() else {
            return;
        };
        if let Some(Block::Step { step }) = turn.blocks.get_mut(index) {
            edit(step);
            out.push(DetailChange::BlockSet {
                turn: turn.id.clone(),
                index: index as u32,
                block: Block::Step { step: step.clone() },
            });
        }
    }

    fn fail_running(&mut self, out: &mut Vec<DetailChange>) {
        let Some(turn) = self.turns.back_mut() else {
            return;
        };
        for (index, block) in turn.blocks.iter_mut().enumerate() {
            if let Block::Step { step } = block
                && step.status == StepStatus::Running
            {
                step.status = StepStatus::Failed;
                out.push(DetailChange::BlockSet {
                    turn: turn.id.clone(),
                    index: index as u32,
                    block: block.clone(),
                });
            }
        }
        self.calls.clear();
    }

    fn todos(&self) -> Vec<Todo> {
        self.plan
            .iter()
            .map(|step| Todo {
                text: step.text().to_owned(),
                state: match step.state() {
                    StepState::Done => SessionState::Done,
                    StepState::Running => SessionState::Working,
                    StepState::Pending => SessionState::Queued,
                },
                proofs: step.proofs().to_vec(),
            })
            .collect()
    }

    fn team(&self) -> Vec<Mate> {
        let delegated = self.plan.iter().filter_map(|step| {
            let agent = step.agent()?;
            Some(Mate {
                id: format!("step:{}", step.text()),
                name: agent.to_owned(),
                what: step.text().to_owned(),
                state: match step.state() {
                    StepState::Done => SessionState::Done,
                    StepState::Running => SessionState::Working,
                    StepState::Pending => SessionState::Queued,
                },
                time: step.took().map(|secs| format!("{secs} s")),
                role: "subagent".into(),
                parent: None,
            })
        });
        let spent = self.subagents.iter().map(|(model, tokens)| Mate {
            id: format!("model:{model}"),
            name: model.clone(),
            what: format!("{} k jetons", tokens / 1000),
            state: SessionState::Done,
            time: None,
            role: model.clone(),
            parent: None,
        });
        // A teammate's id is its session in the journal: the page opens it, read only.
        let teammates = self
            .tasks
            .iter()
            .filter(|task| task.kind == "teammate")
            .map(|task| Mate {
                id: task.id.clone(),
                name: task.name.clone(),
                what: task.label.clone(),
                state: task.state,
                time: None,
                role: "teammate".into(),
                parent: None,
            });
        delegated.chain(teammates).chain(spent).collect()
    }

    fn changed_files(&self) -> Vec<ChangedFile> {
        self.files
            .iter()
            .map(|(path, (added, removed))| ChangedFile {
                path: path.clone(),
                added: *added,
                removed: *removed,
            })
            .collect()
    }
}

/// The task a call launches in the background, before its result names it.
fn launched_task(
    name: &str,
    input: &serde_json::Value,
    now: u64,
) -> Option<tmrw_web_types::BackgroundTask> {
    let text = |key: &str| input.get(key).and_then(|v| v.as_str()).map(str::to_owned);
    let flag = input.get("run_in_background").and_then(|v| v.as_bool());
    let (kind, name, label) = match name {
        "Task" | "Agent" if text("team_name").is_some() && text("name").is_some() => (
            "teammate",
            text("name").unwrap_or_default(),
            text("description").unwrap_or_default(),
        ),
        "Task" | "Agent" if flag != Some(false) => (
            "agent",
            text("subagent_type")
                .filter(|agent| !agent.is_empty())
                .unwrap_or_else(|| "general-purpose".to_owned()),
            text("description").unwrap_or_default(),
        ),
        "Bash" if flag == Some(true) => {
            let command = text("command").unwrap_or_default();
            let label = text("description").unwrap_or_else(|| command.clone());
            ("command", command, label)
        }
        _ => return None,
    };
    Some(tmrw_web_types::BackgroundTask {
        id: String::new(),
        kind: kind.into(),
        name,
        label,
        state: SessionState::Working,
        started_at: now as i64,
        ended_at: None,
        report: String::new(),
        doing: None,
        tool: None,
        seen_at: Some(now as i64),
        asking: None,
    })
}

/// The id a background launch names in its result.
fn launched_id(text: &str) -> Option<String> {
    ["agentId: ", "with ID: "].iter().find_map(|marker| {
        let rest = &text[text.find(marker)? + marker.len()..];
        let id: String = rest
            .chars()
            .take_while(|ch| !ch.is_whitespace() && !matches!(ch, '.' | ',' | ')'))
            .collect();
        (!id.is_empty()).then_some(id)
    })
}

fn permission(id: &str, question: &tmrw_tools::Question) -> tmrw_web_types::Permission {
    use tmrw_tools::Topic;
    let mut p = tmrw_web_types::Permission {
        id: id.to_owned(),
        agent: question.agent.clone(),
        tool: question.tool.clone(),
        kind: String::new(),
        summary: String::new(),
        reason: String::new(),
        rule: None,
        caution: None,
        irreversible: false,
        plan: None,
        file: None,
    };
    match &question.topic {
        Topic::Call {
            summary,
            reason,
            rule,
            caution,
        } => {
            p.kind = "call".into();
            p.summary = summary.clone();
            p.reason = reason.clone();
            p.rule = rule.clone();
            p.irreversible = caution.as_ref().is_some_and(|c| c.irreversible);
            p.caution = caution.as_ref().map(|c| c.note.clone());
        }
        Topic::EnterPlan => p.kind = "enter_plan".into(),
        Topic::ExitPlan { plan, file } => {
            p.kind = "exit_plan".into();
            p.plan = plan.clone();
            p.file = file.clone();
        }
        Topic::Inquiry(_) => {}
    }
    p
}

fn event_session(event: &Event) -> Option<&SessionId> {
    // Every variant carries its session first, and serde names it the same way; the nodes of the
    // task graph belong to the engine, not to a session.
    macro_rules! session {
        ($($variant:ident),* $(,)?) => {
            match event {
                $(Event::$variant { session_id, .. } => Some(session_id),)*
                Event::BackgroundResult { session_id, .. }
                | Event::BackgroundStopped { session_id, .. }
                | Event::WorktreesCleaned { session_id, .. }
                | Event::Insights { session_id, .. }
                | Event::Title { session_id, .. }
                | Event::History { session_id, .. }
                | Event::Commands { session_id, .. }
                | Event::TaskEstimated { session_id, .. } => Some(session_id),
                Event::TaskCreated { .. }
                | Event::TaskStarted { .. }
                | Event::TaskFinished { .. }
                | Event::TaskParked { .. } => None,
            }
        };
    }
    session!(
        TextDelta,
        ThinkingDelta,
        FastModeChanged,
        TurnStarted,
        MessageStart,
        BlockDone,
        AssistantMessage,
        ToolCall,
        ToolProgress,
        ToolResult,
        BashEditDiff,
        Security,
        TurnEnd,
        ExecutorTurn,
        CacheTurn,
        Context,
        ContextChanged,
        ContextDecision,
        PermissionRequest,
        PermissionWithdrawn,
        InboundHeld,
        DecisionParked,
        DecisionSettled,
        AccountSwitch,
        ModelFallback,
        Compacted,
        Chapter,
        ChapterAbandoned,
        CompactionFailed,
        PromptStopped,
        SkillForked,
        Subtask,
        HookWarning,
        SubagentUsage,
        SubagentActivity,
        AgentTranscript,
        AgentWritten,
        Cost,
        Quota,
        Stagnation,
        WorktreeConflict,
        Plan,
        Proof,
        Progress,
        Findings,
        Checkout,
        Waiting,
        Queue,
        Delivered,
        Undone,
        Rewound,
        Diff,
        Review,
        TurnSnapshot,
        Interrupted,
        MissionView,
        AsideAnswer,
        Recap,
        RemotePrompt,
        Error,
    )
}

/// The kind of a call and its raw detail, which shows in grey under its title.
fn describe(activity: &Activity) -> (StepKind, String) {
    match activity {
        Activity::Running { command, .. } => (StepKind::Bash, format!("`{command}`")),
        Activity::Reading { path } => (StepKind::Read, format!("`{path}`")),
        Activity::Searching { pattern } => (StepKind::Grep, format!("`{pattern}`")),
        Activity::Editing { path } => (StepKind::Edit, format!("`{path}`")),
        Activity::Fetching { url } => (StepKind::Other, format!("`{url}`")),
        Activity::Delegating { agent, task } => (StepKind::Other, format!("{agent}: {task}")),
        Activity::Using { .. } => (StepKind::Other, String::new()),
    }
}

fn content_text(content: &ToolContent) -> String {
    match content {
        ToolContent::Text(text) => text.clone(),
        ToolContent::Blocks(blocks) => blocks
            .iter()
            .filter_map(|block| match block {
                ResultBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

/// The last lines of an output.
fn terminal<'a>(lines: impl Iterator<Item = &'a str>) -> Vec<TermLine> {
    let all: Vec<&str> = lines.collect();
    all[all.len().saturating_sub(OUTPUT_LINES)..]
        .iter()
        .map(|line| TermLine {
            kind: TermKind::Plain,
            text: (*line).to_owned(),
        })
        .collect()
}

fn refusal_source(refusal: &Refusal) -> &'static str {
    match refusal {
        Refusal::Rule { .. } => "rule",
        Refusal::Hook => "hook",
        Refusal::Sandbox => "sandbox",
        Refusal::Person => "person",
        Refusal::PromptTool => "prompt_tool",
        Refusal::Mode => "mode",
        Refusal::Unanswered => "unanswered",
        Refusal::Judge { .. } => "judge",
        Refusal::Policy => "policy",
    }
}

fn refusal_detail(refusal: &Refusal) -> Option<String> {
    match refusal {
        Refusal::Rule { rule, file } => Some(match file {
            Some(file) => format!("{rule} · {}", file.display()),
            None => rule.clone(),
        }),
        Refusal::Judge { reason } => Some(reason.clone()),
        _ => None,
    }
}

fn quota_pace(pace: &WindowPace) -> QuotaPace {
    QuotaPace {
        window: pace.window().label().to_owned(),
        used_pct: pace.used().percent(),
        expected_pct: pace.expected().percent(),
        reset: pace.reset() as i64,
        limit_at: pace.limit_before_reset().map(|at| at as i64),
    }
}

fn money(usd: f64) -> String {
    format!("${usd:.2}")
}

/// What the user is told when `/rewind` put the files back over another commit of their git.
fn head_moved_notice(moved: &tmrw_core::HeadMoved) -> String {
    format!(
        "Le HEAD git a changé depuis ce point ({} → {}) : les fichiers sont revenus quand même, à \
         vérifier avec `git status`.",
        short(&moved.from),
        short(&moved.to)
    )
}

fn short(commit: &str) -> &str {
    commit.get(..8).unwrap_or(commit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tmrw_provider::{Message, Role};

    fn identity(id: &str) -> SessionIdentity {
        SessionIdentity {
            id: SessionId(id.into()),
            title: "lead".into(),
            project: "/p".into(),
            account: String::new(),
            model: String::new(),
            host: String::new(),
            worktree: String::new(),
            journal: String::new(),
            permission: PermissionMode::Ask,
            started_at: 0,
            classifier: None,
            version: String::new(),
        }
    }

    #[test]
    fn a_teammate_is_named_in_the_team_and_its_page_reads_its_journal() {
        let mut lead = SessionProjection::new(identity("lead"));
        let session_id = SessionId("lead".into());
        lead.apply(
            &Event::TurnStarted {
                session_id: session_id.clone(),
                at: 1,
            },
            1,
        );
        lead.apply(
            &Event::ToolCall {
                session_id: session_id.clone(),
                id: "c1".into(),
                name: "Agent".into(),
                input: json!({"name": "helper", "team_name": "essai", "description": "relit", "prompt": "relis"}),
            },
            1,
        );
        lead.apply(
            &Event::ToolResult {
                session_id,
                id: "c1".into(),
                content: "Async agent launched successfully.\nagentId: a7 (internal ID)".into(),
                is_error: false,
                refusal: None,
                masked: 0,
            },
            2,
        );
        let team = lead.detail().team;
        let mate = team
            .iter()
            .find(|mate| mate.role == "teammate")
            .expect("teammate");
        assert_eq!((mate.id.as_str(), mate.name.as_str()), ("a7", "helper"));

        let messages = [
            Message {
                role: Role::User,
                content: vec![ContentBlock::Text {
                    text: "relis".into(),
                    citations: Default::default(),
                }],
            },
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::Text {
                    text: "relu".into(),
                    citations: Default::default(),
                }],
            },
        ];
        let page = SessionProjection::replay(identity("a7"), &messages, true).detail();
        assert_eq!(page.turns.len(), 1);
        assert_eq!(page.turns[0].user.text, "relis");
        assert!(
            page.turns[0]
                .blocks
                .iter()
                .any(|block| matches!(block, Block::Text { text } if text == "relu")),
            "{:?}",
            page.turns[0].blocks
        );
    }
}
