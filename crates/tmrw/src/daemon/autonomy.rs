//! The executor of the task graph: on a beat, it settles the nodes that run (done, failed, parked
//! for a lost heartbeat, relaunched when no session lives), then starts the ready nodes of kind
//! PR that the admission control lets in, one fresh session each, and tells the clients.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tmrw_config::Probe;
use tmrw_context::AgentRole;
use tmrw_core::{
    Admission, Estimate, Event, GoalPlan, InboxEntry, InboxKind, InboxState, Load, Mechanics,
    Method, MethodPhase, Router, SessionId, SupervisorBrief, SupervisorDecision, SupervisorEvent,
    WindowPace,
};
use tmrw_provider::AccountRegistry;
use tmrw_store::{
    Criterion, Journal, LedgerEntry, LedgerKind, MissionLedger, NewNode, NodeId, NodeKind,
    NodeState, TaskGraph, TaskNode, TaskRun,
};
use tmrw_worktree::{Request, WorktreeSettings, Worktrees, repository};
use tokio::sync::broadcast;

use super::federation::Federation;
use super::jobs::{Card, JobState, Jobs, Launch};
use super::pilot::Pilots;
use super::planning::Planning;
use super::review::{self, ATTEMPTS, Verdict};

/// The pause between two looks at the graph.
const BEAT: Duration = Duration::from_secs(5);
/// The provider whose windows pace the engine.
/// The model of the planner sessions: the strong one.
/// The model of the supervisor sessions.
const SUPERVISOR_MODEL: &str = "opus";
/// The title of a supervision node starts with this, then the id of the PR node it looks at.
const SUPERVISION_OF: &str = "supervision of node ";
const PACED_PROVIDER: &str = "anthropic";
/// The task list is required in autonomous work: the node goes back to its executor while a task
/// of it is open.
const TASK_LIST: &str = "\n\nKeep a task list: before you edit, add the steps with TaskCreate, and mark each one with TaskUpdate as you go. Before you stop, every task is completed.";

pub(super) struct Executor {
    journal: PathBuf,
    graph: TaskGraph,
    jobs: Arc<Jobs>,
    events: broadcast::Sender<String>,
    admission: Admission,
    /// The folder nodes without a worktree of their own run in; its disk is the one measured.
    root: PathBuf,
    registry: AccountRegistry,
    /// Why each ready node waits, as the clients read it.
    waits: BTreeMap<NodeId, String>,
    /// The worktree and branch made for a node that starts, until the graph holds them.
    places: BTreeMap<NodeId, (String, String)>,
    pilots: Pilots,
    /// The method of the plugins, or the built-in one: which skill each phase calls.
    method: Method,
    /// The proof and boundary commands a plugin brings.
    mechanics: Mechanics,
    /// The hosts that take the PR nodes the local machine has no room for.
    federation: Federation,
    /// The fast guard profile: a node whose proofs are green merges without the cold reviewer.
    fast: bool,
    /// The model of each role of the engine.
    models: tmrw_core::RoleModels,
    /// The queue « after the reopening »: the account the next item starts on.
    quota: Option<Arc<super::quota::Steward>>,
    /// The account the nodes start on while the default one is full.
    account: Option<String>,
}

/// When a reversible recommendation filed at `now` applies by itself, as one a session parks.
fn due(now: i64) -> i64 {
    now.saturating_add(i64::try_from(tmrw_core::DEFAULT_DELAY.as_millis()).unwrap_or(i64::MAX))
}

impl Executor {
    /// Sets the guard profile (`fast` or `safe`).
    pub(super) fn with_profile(mut self, profile: &str) -> Self {
        self.fast = profile != "safe";
        self
    }

    /// Sets the models of the roles (`executorModel`, `strongModel`).
    pub(super) fn with_models(mut self, models: tmrw_core::RoleModels) -> Self {
        self.models = models;
        self
    }

    /// Removes the build cache of the worktrees no running node uses, when the disk is short.
    fn free_build_caches(&self) {
        let busy: Vec<_> = self
            .graph
            .running()
            .into_iter()
            .filter_map(|node| node.worktree.clone())
            .collect();
        for node in self.graph.nodes() {
            let Some(tree) = node
                .worktree
                .as_deref()
                .filter(|tree| !busy.iter().any(|b| b == tree))
            else {
                continue;
            };
            let target = PathBuf::from(tree).join("target");
            if target.is_dir() {
                let _ = std::fs::remove_dir_all(target);
            }
        }
    }
}

impl Executor {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        journal: PathBuf,
        graph: TaskGraph,
        jobs: Arc<Jobs>,
        events: broadcast::Sender<String>,
        admission: Admission,
        registry: AccountRegistry,
        method: Method,
        mechanics: Mechanics,
        federation: Federation,
    ) -> Self {
        Self {
            journal,
            graph,
            jobs,
            events,
            admission,
            pilots: Pilots::default(),
            root: std::env::current_dir().unwrap_or_default(),
            registry,
            waits: BTreeMap::new(),
            places: BTreeMap::new(),
            method,
            mechanics,
            federation,
            fast: true,
            models: tmrw_core::RoleModels::default(),
            quota: None,
            account: None,
        }
    }

    pub(super) fn with_quota(mut self, quota: Option<Arc<super::quota::Steward>>) -> Self {
        self.quota = quota;
        self
    }

    pub(super) async fn run(mut self) {
        loop {
            // The routines of the scheduler file their nodes through their own connection: read
            // the journal again, as it stands.
            if let Ok(graph) = TaskGraph::open(&self.journal) {
                self.graph = graph;
            }
            self.federation.refresh().await;
            let trees = self
                .graph
                .running()
                .into_iter()
                .filter_map(|node| Some((node.id.0, PathBuf::from(node.worktree.clone()?))))
                .collect();
            self.federation.bring_back(&trees).await;
            self.settle();
            let journal = self.journal.clone();
            let _ = Planning::new(&mut self.graph, &journal).open_answered();
            let (root, registry) = (self.root.clone(), self.registry.clone());
            let load = tokio::task::spawn_blocking(move || sample(&root, &registry))
                .await
                .unwrap_or_default();
            self.settle_merges();
            let data = self
                .journal
                .parent()
                .unwrap_or(Path::new("."))
                .to_path_buf();
            let file = super::autopilot::ModesFile::new(&data);
            let modes = file.load();
            self.pilots
                .refresh(&super::projects::ProjectList::new(&data).paths());
            let minute = super::autopilot::minute_now();
            let pending = Journal::open(&self.journal)
                .and_then(|journal| journal.inbox_pending(0, 500))
                .map(|page| page.entries)
                .unwrap_or_default();
            let quota = load
                .windows
                .iter()
                .find(|pace| pace.limit_before_reset().is_some())
                .map(|pace| {
                    format!(
                        "the {} window reaches its limit before the reset",
                        pace.window().label()
                    )
                });
            let ceiling = self.admission.ceiling();
            let key = |root: &Path| root.display().to_string();
            let lane = super::pilot::Lane {
                runs: &|root, name| modes.runs(&super::objectives::id(&key(root), name), minute),
                places: &|root| {
                    super::web::share_of(&data, root)
                        .map_or(ceiling, |share| share.places().min(ceiling))
                },
                go: &|root| modes.asked(&key(root)),
                pending: &pending,
                quota: quota.as_deref(),
            };
            if let Ok(changed) = self.pilots.advance(&mut self.graph, &lane).await {
                for (root, stop) in changed {
                    let reason = stop.as_ref().map(super::pilot::Stop::reason);
                    let _ = file.set_stop(&key(&root), reason.as_deref());
                    if let Some(reason) = reason {
                        self.notice_stop(&root, &reason);
                    }
                }
            }
            for root in self.pilots.roots() {
                if modes.asked(&key(&root)) {
                    let _ = file.set_go(&key(&root), false);
                }
            }
            self.start_ready(&load).await;
            tokio::time::sleep(BEAT).await;
        }
    }

    fn publish(&self, event: &Event) {
        let line = json!({ "jsonrpc": "2.0", "method": "task", "params": event });
        let _ = self.events.send(line.to_string());
    }

    /// Settles the nodes a session carries, and wakes the parked ones whose session answers again.
    fn settle(&mut self) {
        let mut cards = self.jobs.list();
        cards.extend(self.federation.cards());
        let carried: Vec<TaskNode> = self
            .graph
            .nodes()
            .filter(|node| {
                matches!(
                    node.kind,
                    NodeKind::Pr | NodeKind::Plan | NodeKind::Review | NodeKind::Supervision
                )
            })
            .filter(|node| matches!(node.state, NodeState::Running | NodeState::Parked))
            .cloned()
            .collect();
        for node in carried {
            let card = node
                .session_id
                .as_ref()
                .and_then(|id| cards.iter().find(|card| card.id == *id));
            let result = match (node.state, card) {
                (NodeState::Running, None) => self.launch(&node),
                (NodeState::Running, Some(card)) => self.follow(&node, card),
                (_, Some(card))
                    if !matches!(card.state, JobState::Unresponsive | JobState::Exited) =>
                {
                    self.resume(&node)
                }
                _ => Ok(()),
            };
            if let Err(error) = result {
                self.publish(&Event::TaskParked {
                    node: node.id.0,
                    reason: error.to_string(),
                });
            }
        }
    }

    /// A running node whose session ended or went quiet.
    fn follow(&mut self, node: &TaskNode, card: &Card) -> Result<(), tmrw_store::Error> {
        match card.state {
            JobState::Exited => {
                let mut success = card.crashes == 0;
                if success && node.kind == NodeKind::Plan {
                    success = self.take_plan(node);
                }
                if node.kind == NodeKind::Review {
                    return self.judge(node, card, success);
                }
                if node.kind == NodeKind::Supervision {
                    return self.supervise(node, card, success);
                }
                if success && node.kind == NodeKind::Pr {
                    return self.guard(node, card);
                }
                self.graph.finish(
                    node.id,
                    success,
                    TaskRun {
                        node: node.id,
                        session_id: card.id.clone(),
                        issue: if success {
                            "exited".to_owned()
                        } else {
                            "crash loop".to_owned()
                        },
                        cost_micro_usd: None,
                        proofs: vec![],
                    },
                )?;
                self.publish(&Event::TaskFinished {
                    node: node.id.0,
                    success,
                });
            }
            JobState::Unresponsive => {
                self.graph.park(node.id)?;
                self.publish(&Event::TaskParked {
                    node: node.id.0,
                    reason: "no heartbeat".to_owned(),
                });
            }
            _ => {}
        }
        Ok(())
    }

    /// The questions an executor parked that still wait, one after the other.
    fn unanswered(pending: &[tmrw_core::InboxEntry]) -> String {
        pending
            .iter()
            .filter(|entry| entry.kind == tmrw_core::InboxKind::Question)
            .flat_map(|entry| {
                entry.question["questions"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|question| question["question"].as_str().map(str::to_owned))
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>()
            .join(" / ")
    }

    fn mission_of(node: &TaskNode) -> String {
        node.ticket
            .clone()
            .unwrap_or_else(|| format!("node-{}", node.id.0))
    }

    fn run_of(node: &TaskNode, session: &str, issue: &str) -> TaskRun {
        TaskRun {
            node: node.id,
            session_id: session.to_owned(),
            issue: issue.to_owned(),
            cost_micro_usd: None,
            proofs: vec![],
        }
    }

    /// The executor of a PR ended: its proof commands run, then a cold reviewer is filed. A red
    /// proof sends its report to a new executor instead.
    fn guard(&mut self, node: &TaskNode, card: &Card) -> Result<(), tmrw_store::Error> {
        let mission = Self::mission_of(node);
        let ledger = MissionLedger::open(&self.journal)?;
        let worktree = node
            .worktree
            .as_ref()
            .map_or_else(|| self.root_of(node), PathBuf::from);
        let file = review::side_file(&self.journal, "mission-report", node.id.0);
        if let Some(report) = std::fs::read_to_string(&file)
            .ok()
            .and_then(|text| serde_json::from_str::<tmrw_store::MissionReport>(&text).ok())
        {
            ledger.file_report(&mission, &card.id, &report)?;
            let _ = std::fs::remove_file(&file);
        }
        // The executor got stuck, or asked what nobody answered: the supervisor looks at it, once
        // per PR, before anything else is judged.
        if !self.supervised(node.id) {
            let journal = tmrw_store::Journal::open(&self.journal)?;
            if let Some(stuck) = journal.stagnations(&card.id)?.pop() {
                let reason = format!("the executor was stuck: {}", stuck.reason());
                let event = SupervisorEvent::Stagnation { stuck };
                return self.call_supervisor(node, &card.id, event, &reason);
            }
            let asked = Self::unanswered(&journal.inbox_pending_of(&card.id)?);
            if !asked.is_empty() {
                let reason = format!("the executor asked: {asked}");
                let event = SupervisorEvent::ExecutorQuestion { question: asked };
                return self.call_supervisor(node, &card.id, event, &reason);
            }
        }
        // The task list is required in autonomous work: a task left open sends the node back.
        let open = tmrw_store::Journal::open(&self.journal)
            .map(|journal| crate::session::open_tasks(&journal, &card.id))
            .unwrap_or_default();
        if !open.is_empty() {
            return self.retry(
                node,
                card,
                &format!(
                    "Your task list still has open tasks: finish them, or mark them completed if they are done or no longer apply:\n{}",
                    open.join("\n")
                ),
            );
        }
        let failed = review::run_proofs(&ledger, &mission, &worktree)?;
        if !failed.is_empty() {
            let report = failed
                .iter()
                .map(|criterion| format!("- {}: {} (proof failed)", criterion.id, criterion.text))
                .collect::<Vec<_>>()
                .join("\n");
            return self.retry(node, card, &format!("The proof commands failed:\n{report}"));
        }
        if !self.supervised(node.id)
            && let Some((spent, limit)) = self.budget_use(node)
            && spent * 5.0 >= limit * 4.0
        {
            let event = SupervisorEvent::BudgetAt80 {
                spent_usd: format!("{spent:.2}"),
                limit_usd: format!("{limit:.2}"),
            };
            return self.call_supervisor(node, &card.id, event, "Budget at 80 %");
        }
        let base = review::merge_base(&worktree).unwrap_or_else(|| review::BASE.to_owned());
        if let Some(command) = review::first_failing(&self.mechanics.proofs(&base), &worktree) {
            return self.retry(
                node,
                card,
                &format!("The plugin's proof failed: `{command}`"),
            );
        }
        if self.fast {
            for criterion in ledger.criteria(&mission)? {
                if criterion.proof_command.is_none() {
                    ledger.record_proof(&mission, &criterion.id, true)?;
                }
            }
            if let Some(why) = review::merge_hold(&worktree, &self.mechanics, true) {
                return self.ask_merge(node, &mission, why);
            }
            return self.merge(node, &card.id);
        }
        let reviewer = self.graph.add(NewNode {
            kind: NodeKind::Review,
            title: review::review_title(node.id.0, &node.title),
            ticket: node.ticket.clone(),
            depends_on: vec![],
            branch: node.branch.clone(),
            worktree: node.worktree.clone(),
        })?;
        self.graph.wait_for_decision(node.id)?;
        self.publish(&Event::TaskStarted {
            node: reviewer.0,
            session_id: SessionId(card.id.clone()),
        });
        Ok(())
    }

    /// A reviewer ended: `ok` merges the PR (or asks a person when it adds a dependency), `block`
    /// sends the review to a new executor.
    fn judge(
        &mut self,
        node: &TaskNode,
        card: &Card,
        success: bool,
    ) -> Result<(), tmrw_store::Error> {
        let text = std::fs::read_to_string(review::side_file(&self.journal, "review", node.id.0))
            .unwrap_or_default();
        let verdict = if success {
            Verdict::of(&text)
        } else {
            Verdict::Block
        };
        self.graph.finish(
            node.id,
            success,
            Self::run_of(
                node,
                &card.id,
                if verdict == Verdict::Ok {
                    "ok"
                } else {
                    "block"
                },
            ),
        )?;
        let Some(pr) =
            review::reviewed(&node.title).and_then(|id| self.graph.node(NodeId(id)).cloned())
        else {
            return Ok(());
        };
        let mission = Self::mission_of(&pr);
        let ledger = MissionLedger::open(&self.journal)?;
        ledger.engine_fact(
            &mission,
            &format!("cold review of node {}: {verdict:?}", pr.id.0),
        )?;
        if verdict == Verdict::Block {
            let body = if text.is_empty() {
                "The reviewer gave no verdict.".to_owned()
            } else {
                text
            };
            return self.retry(&pr, card, &format!("The cold reviewer blocked:\n{body}"));
        }
        let worktree = pr.worktree.as_ref().map(PathBuf::from).unwrap_or_default();
        let failed = review::run_proofs(&ledger, &mission, &worktree)?;
        if !failed.is_empty() {
            let report = failed
                .iter()
                .map(|criterion| format!("- {}: {} (proof failed)", criterion.id, criterion.text))
                .collect::<Vec<_>>()
                .join("\n");
            return self.retry(
                &pr,
                card,
                &format!("Delivery refused, a proof is red:\n{report}"),
            );
        }
        for criterion in ledger.criteria(&mission)? {
            if criterion.proof_command.is_none() {
                ledger.record_proof(&mission, &criterion.id, true)?;
            }
        }
        if let Some(why) = review::merge_hold(&worktree, &self.mechanics, false) {
            return self.ask_merge(&pr, &mission, why);
        }
        self.merge(&pr, &card.id)
    }

    /// Sends the report to a new executor, within the attempts a PR gets.
    fn retry(&mut self, pr: &TaskNode, card: &Card, report: &str) -> Result<(), tmrw_store::Error> {
        let met = MissionLedger::open(&self.journal)?
            .criteria(&Self::mission_of(pr))?
            .iter()
            .filter(|criterion| criterion.passes)
            .count();
        let failures = review::Failures::of(&self.journal, pr.id.0).settle(met);
        if failures >= ATTEMPTS && !self.supervised(pr.id) {
            let event = SupervisorEvent::AttemptsExhausted { attempts: failures };
            return self.call_supervisor(pr, &card.id, event, report);
        }
        if failures >= ATTEMPTS {
            self.graph.finish(
                pr.id,
                false,
                Self::run_of(pr, &card.id, "attempts exhausted"),
            )?;
            self.publish(&Event::TaskFinished {
                node: pr.id.0,
                success: false,
            });
            return Ok(());
        }
        std::fs::write(review::side_file(&self.journal, "report", pr.id.0), report)?;
        self.graph.requeue(pr.id)
    }

    /// Whether the supervisor already looked at `pr`: it is called once per PR.
    fn supervised(&self, pr: NodeId) -> bool {
        let title = format!("{SUPERVISION_OF}{}", pr.0);
        self.graph.nodes().any(|node| {
            node.kind == NodeKind::Supervision && node.title.lines().next() == Some(&title)
        })
    }

    /// The attempts are spent: a fresh supervisor session reads a bounded brief and answers with
    /// one action; the PR waits for it.
    fn call_supervisor(
        &mut self,
        pr: &TaskNode,
        session: &str,
        event: SupervisorEvent,
        report: &str,
    ) -> Result<(), tmrw_store::Error> {
        let mission = Self::mission_of(pr);
        let ledger = MissionLedger::open(&self.journal)?;
        let mut attempts: Vec<String> = self
            .graph
            .runs(pr.id)?
            .iter()
            .map(|run| format!("session {}: {}", run.session_id, run.issue))
            .collect();
        attempts.push(report.replace('\n', " "));
        let brief = SupervisorBrief {
            event,
            node: format!(
                "{} ({})",
                pr.title.lines().next().unwrap_or_default(),
                pr.state.name()
            ),
            model: "sonnet".to_owned(),
            attempts,
            failed_proofs: ledger
                .criteria(&mission)?
                .into_iter()
                .filter(|criterion| !criterion.passes)
                .map(|criterion| format!("{}: {}", criterion.id, criterion.text))
                .collect(),
            ledger: ledger
                .entries(&mission)?
                .into_iter()
                .map(|entry| entry.text)
                .collect(),
        };
        std::fs::write(
            review::side_file(&self.journal, "supervised-event", pr.id.0),
            serde_json::to_string(&brief.event).unwrap_or_default(),
        )?;
        self.graph.add(NewNode {
            kind: NodeKind::Supervision,
            title: format!("{SUPERVISION_OF}{}\n\n{}", pr.id.0, brief.render()),
            ticket: pr.ticket.clone(),
            depends_on: vec![],
            branch: None,
            worktree: None,
        })?;
        self.graph.wait_for_decision(pr.id)?;
        self.publish(&Event::TaskParked {
            node: pr.id.0,
            reason: format!("supervisor called after session {}", session),
        });
        Ok(())
    }

    /// A supervisor ended: its decision goes to the ledger and to the journal, then applies to
    /// the PR it looked at.
    fn supervise(
        &mut self,
        node: &TaskNode,
        card: &Card,
        success: bool,
    ) -> Result<(), tmrw_store::Error> {
        let text =
            std::fs::read_to_string(review::side_file(&self.journal, "supervision", node.id.0))
                .unwrap_or_default();
        let decision = SupervisorDecision::parse(&text).ok().filter(|_| success);
        self.graph.finish(
            node.id,
            decision.is_some(),
            Self::run_of(
                node,
                &card.id,
                decision.as_ref().map_or("unread", |d| d.action()),
            ),
        )?;
        let Some(pr) = node
            .title
            .lines()
            .next()
            .and_then(|line| line.strip_prefix(SUPERVISION_OF))
            .and_then(|id| id.trim().parse().ok())
            .and_then(|id| self.graph.node(NodeId(id)).cloned())
        else {
            return Ok(());
        };
        let mission = Self::mission_of(&pr);
        let event = std::fs::read_to_string(review::side_file(
            &self.journal,
            "supervised-event",
            pr.id.0,
        ))
        .ok()
        .and_then(|text| serde_json::from_str::<SupervisorEvent>(&text).ok())
        .unwrap_or(SupervisorEvent::AttemptsExhausted { attempts: ATTEMPTS });
        let Some(decision) = decision else {
            self.graph.finish(
                pr.id,
                false,
                Self::run_of(&pr, &card.id, "attempts exhausted"),
            )?;
            self.publish(&Event::TaskFinished {
                node: pr.id.0,
                success: false,
            });
            return Ok(());
        };
        let line = decision.ledger_line(&event);
        MissionLedger::open(&self.journal)?.append(
            &mission,
            &LedgerEntry {
                kind: LedgerKind::Decision,
                text: line.clone(),
                source: "supervisor".to_owned(),
            },
        )?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_millis() as i64);
        let journal = Journal::open(&self.journal)?;
        match decision {
            SupervisorDecision::Retry { instruction } => {
                std::fs::write(
                    review::side_file(&self.journal, "report", pr.id.0),
                    instruction,
                )?;
                self.graph.requeue(pr.id)?;
            }
            SupervisorDecision::RaiseModel => {
                std::fs::write(
                    review::side_file(&self.journal, "model", pr.id.0),
                    SupervisorDecision::raised("sonnet"),
                )?;
                self.graph.requeue(pr.id)?;
            }
            SupervisorDecision::Split { reason } => {
                self.graph.add(NewNode {
                    kind: NodeKind::Plan,
                    title: format!(
                        "Split node {} ({}): {reason}",
                        pr.id.0,
                        pr.title.lines().next().unwrap_or_default()
                    ),
                    ticket: pr.ticket.clone(),
                    depends_on: vec![],
                    branch: None,
                    worktree: None,
                })?;
                self.graph
                    .finish(pr.id, false, Self::run_of(&pr, &card.id, "split"))?;
                self.publish(&Event::TaskFinished {
                    node: pr.id.0,
                    success: false,
                });
            }
            SupervisorDecision::Park {
                question,
                recommendation,
            } => {
                journal.record_inbox(&InboxEntry {
                    id: crate::session::uuid(),
                    session: SessionId(pr.session_id.clone().unwrap_or_default()),
                    project: self.root_of(&pr).to_string_lossy().into_owned(),
                    kind: InboxKind::Framing,
                    question: json!({ "text": question, "mission": mission }),
                    recommendation: Some(json!(recommendation)),
                    reversible: true,
                    due_at: Some(due(now)),
                    state: InboxState::Pending,
                    answer: None,
                    settled_by: None,
                    created_at: now,
                    updated_at: now,
                })?;
                self.publish(&Event::TaskParked {
                    node: pr.id.0,
                    reason: question,
                });
            }
        }
        Ok(())
    }

    fn merge(&mut self, pr: &TaskNode, session: &str) -> Result<(), tmrw_store::Error> {
        let worktree = pr.worktree.as_ref().map(PathBuf::from).unwrap_or_default();
        match review::merge(&worktree) {
            Ok(()) => {
                MissionLedger::open(&self.journal)?.engine_fact(
                    &Self::mission_of(pr),
                    &format!("PR of node {} merged", pr.id.0),
                )?;
                self.graph
                    .finish(pr.id, true, Self::run_of(pr, session, "merged"))?;
                if let Err(why) = review::fast_forward(&self.root_of(pr)) {
                    self.notice(pr, &format!("Merged, but the checkout was not updated: {why}. Update it so the autopilot sees the box checked."))?;
                }
                self.publish(&Event::TaskFinished {
                    node: pr.id.0,
                    success: true,
                });
            }
            Err(reason) if !self.supervised(pr.id) => {
                let event = SupervisorEvent::MergeConflict {
                    files: vec![reason.clone()],
                };
                self.call_supervisor(pr, session, event, &reason)?;
            }
            Err(reason) => {
                self.graph.wait_for_decision(pr.id)?;
                self.publish(&Event::TaskParked {
                    node: pr.id.0,
                    reason,
                });
            }
        }
        Ok(())
    }

    /// Tells the person something about `pr` through the inbox, with nothing to decide.
    fn notice(&self, pr: &TaskNode, text: &str) -> Result<(), tmrw_store::Error> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_millis() as i64);
        Journal::open(&self.journal)?
            .record_inbox(&InboxEntry {
                id: crate::session::uuid(),
                session: SessionId(pr.session_id.clone().unwrap_or_default()),
                project: self.root_of(pr).to_string_lossy().into_owned(),
                kind: InboxKind::Notice,
                question: json!({ "notice": text }),
                recommendation: None,
                reversible: true,
                due_at: None,
                state: InboxState::Pending,
                answer: None,
                settled_by: None,
                created_at: now,
                updated_at: now,
            })
            .map(|_| ())
    }

    /// Tells the person through the inbox why the pilot of `root` stopped.
    fn notice_stop(&self, root: &Path, reason: &str) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_millis() as i64);
        let _ = Journal::open(&self.journal).and_then(|journal| {
            journal.record_inbox(&InboxEntry {
                id: crate::session::uuid(),
                session: SessionId(String::new()),
                project: root.to_string_lossy().into_owned(),
                kind: InboxKind::Notice,
                question: json!({ "notice": reason }),
                recommendation: None,
                reversible: true,
                due_at: None,
                state: InboxState::Pending,
                answer: None,
                settled_by: None,
                created_at: now,
                updated_at: now,
            })
        });
    }

    /// Files the merge of `pr` as a decision of the inbox; the node waits for the answer.
    fn ask_merge(
        &mut self,
        pr: &TaskNode,
        mission: &str,
        why: &str,
    ) -> Result<(), tmrw_store::Error> {
        let id = crate::session::uuid();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_millis() as i64);
        Journal::open(&self.journal)?.record_inbox(&InboxEntry {
            id: id.clone(),
            session: SessionId(pr.session_id.clone().unwrap_or_default()),
            project: self.root_of(pr).to_string_lossy().into_owned(),
            kind: InboxKind::Merge,
            question: json!({
                "text": format!("Merge the PR of \"{}\"? It {why}.", pr.title.lines().next().unwrap_or_default()),
                "mission": mission,
            }),
            recommendation: Some(json!("merge")),
            reversible: false,
            due_at: None,
            state: InboxState::Pending,
            answer: None,
            settled_by: None,
            created_at: now,
            updated_at: now,
        })?;
        std::fs::write(review::side_file(&self.journal, "merge", pr.id.0), id)?;
        self.graph.wait_for_decision(pr.id)?;
        Ok(())
    }

    /// The PR nodes whose merge a person decided: merged now.
    fn settle_merges(&mut self) {
        let waiting: Vec<(TaskNode, String)> = self
            .graph
            .nodes()
            .filter(|node| node.kind == NodeKind::Pr && node.state == NodeState::WaitingDecision)
            .filter_map(|node| {
                let id =
                    std::fs::read_to_string(review::side_file(&self.journal, "merge", node.id.0))
                        .ok()?;
                Some((node.clone(), id))
            })
            .collect();
        let Ok(journal) = Journal::open(&self.journal) else {
            return;
        };
        for (node, question) in waiting {
            let answered = journal
                .inbox_entry(&question)
                .ok()
                .flatten()
                .is_some_and(|entry| {
                    matches!(entry.state, InboxState::Settled | InboxState::Applied)
                });
            if answered {
                let _ = std::fs::remove_file(review::side_file(&self.journal, "merge", node.id.0));
                let session = node.session_id.clone().unwrap_or_default();
                let _ = self.merge(&node, &session);
            }
        }
    }

    /// Where the answer of the planner session of `node` is written.
    fn plan_file(&self, node: NodeId) -> PathBuf {
        self.journal.with_file_name(format!("plan-{}.json", node.0))
    }

    /// Reads the plan the finished planner session wrote and makes its nodes; false when it does
    /// not read, which fails the node.
    fn take_plan(&mut self, node: &TaskNode) -> bool {
        let file = self.plan_file(node.id);
        let Some(plan) = std::fs::read_to_string(&file)
            .ok()
            .and_then(|text| GoalPlan::parse(&text).ok())
        else {
            return false;
        };
        let mission = node
            .ticket
            .clone()
            .unwrap_or_else(|| format!("plan-{}", node.id.0));
        let (journal, session) = (
            self.journal.clone(),
            node.session_id.clone().unwrap_or_default(),
        );
        let project = self.root_of(node).to_string_lossy().into_owned();
        let made = Planning::new(&mut self.graph, &journal)
            .materialize(&plan, &mission, &session, &project)
            .is_ok();
        if made {
            self.journal_estimate(&plan, &session, node.ticket.as_deref());
        }
        made
    }

    /// Estimates the plan from what the journal counted, journals the calculation, announces it;
    /// past the budget the ticket has left, a decision goes to the inbox.
    fn journal_estimate(&self, plan: &GoalPlan, session: &str, ticket: Option<&str>) {
        let Ok(journal) = tmrw_store::Journal::open(&self.journal) else {
            return;
        };
        let tallies = journal.route_cells().unwrap_or_default();
        let mut candidates: Vec<_> = tallies
            .iter()
            .map(|tally| (tally.cell.model.clone(), tally.cell.effort))
            .collect();
        candidates.dedup();
        let Some(estimate) = Estimate::of(plan, &Router::default(), &candidates, &tallies) else {
            return;
        };
        let _ = journal.record_route_decision(session, &estimate.journaled());
        let remaining = ticket.and_then(|ticket| self.remaining_budget(&journal, ticket));
        let over_budget = estimate.exceeds(remaining);
        self.publish(&Event::TaskEstimated {
            session_id: SessionId(session.to_owned()),
            announcement: estimate.announcement(),
            over_budget,
        });
        if over_budget {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_millis() as i64);
            let _ = journal.record_inbox(&InboxEntry {
                id: crate::session::uuid(),
                session: SessionId(session.to_owned()),
                project: self.root_of_ticket(ticket).to_string_lossy().into_owned(),
                kind: InboxKind::Budget,
                question: json!({
                    "text": format!(
                        "{}; ${:.2} left of the budget. Launch anyway?",
                        estimate.announcement(),
                        remaining.unwrap_or_default()
                    ),
                }),
                recommendation: Some(json!("hold")),
                reversible: true,
                due_at: Some(due(now)),
                state: InboxState::Pending,
                answer: None,
                settled_by: None,
                created_at: now,
                updated_at: now,
            });
        }
    }

    /// The budget the ticket sets (`budget:<usd>` label) less what its sessions already cost.
    /// The spent and the limit in dollars of the ticket budget of `node`.
    fn budget_use(&self, node: &TaskNode) -> Option<(f64, f64)> {
        let journal = tmrw_store::Journal::open(&self.journal).ok()?;
        let remaining = self.remaining_budget(&journal, node.ticket.as_deref()?)?;
        let backlog = super::backlog_of(&self.root_of_ticket(node.ticket.as_deref()))?;
        let source = tmrw_work::TicketSource::id(&backlog).to_owned();
        let reference = ticket_reference(node.ticket.as_deref()?, &source)?;
        let limit = journal
            .ticket_budget_usd(&source, reference.as_str())
            .ok()??;
        Some((limit - remaining, limit))
    }

    fn remaining_budget(&self, journal: &tmrw_store::Journal, ticket: &str) -> Option<f64> {
        let backlog = super::backlog_of(&self.root_of_ticket(Some(ticket)))?;
        let source = tmrw_work::TicketSource::id(&backlog).to_owned();
        let reference = ticket_reference(ticket, &source)?;
        let limit = journal
            .ticket_budget_usd(&source, reference.as_str())
            .ok()??;
        let earlier = journal
            .ticket_sessions(&source, reference.as_str(), 500)
            .unwrap_or_default();
        let spent = journal
            .sessions_cost(&earlier)
            .map_or(0, |cost| cost.cost_micro_usd);
        Some(limit - spent as f64 / 1e6)
    }

    /// A parked node whose session beats again runs again.
    fn resume(&mut self, node: &TaskNode) -> Result<(), tmrw_store::Error> {
        if let Some(session) = &node.session_id {
            self.graph.start(node.id, session, None, None)?;
        }
        Ok(())
    }

    async fn start_ready(&mut self, load: &Load) {
        if let Some(quota) = &self.quota {
            let now = super::quota::now();
            let rooms = super::quota::rooms(self.registry.path(), now);
            match quota.pick(&rooms, now) {
                Ok(account) => self.account = account,
                Err(reopens) => {
                    let wait = format!("the usage windows are full: resumes at {}", hour(reopens));
                    for node in self.graph.ready() {
                        self.waits.insert(node.id, wait.clone());
                    }
                    return;
                }
            }
        }
        // The ceiling counts the places of this machine; the nodes on a host have theirs there.
        let mut running = self
            .graph
            .running()
            .len()
            .saturating_sub(self.federation.placed());
        let ready: Vec<TaskNode> = self
            .graph
            .ready()
            .into_iter()
            .filter(|node| {
                matches!(
                    node.kind,
                    NodeKind::Pr | NodeKind::Plan | NodeKind::Review | NodeKind::Supervision
                )
            })
            .cloned()
            .collect();
        self.waits
            .retain(|id, _| ready.iter().any(|node| node.id == *id));
        for node in ready {
            if let Err(wait) = self.admission.admit(running, load) {
                if load.free_disk_mb.is_some_and(|mb| mb < 30 * 1024) {
                    self.free_build_caches();
                }
                if node.kind == NodeKind::Pr && self.place_remote(&node).await {
                    self.waits.remove(&node.id);
                } else {
                    self.waits.insert(node.id, wait.to_string());
                }
                continue;
            }
            self.waits.remove(&node.id);
            if node.kind == NodeKind::Pr && node.worktree.is_none() {
                self.place(&node).await;
            }
            match self.launch(&node) {
                Ok(()) => running += 1,
                Err(error) => self.publish(&Event::TaskParked {
                    node: node.id.0,
                    reason: error.to_string(),
                }),
            }
        }
    }

    /// Makes the worktree of a PR node that has none, a warm one when the pool has one.
    async fn place(&mut self, node: &TaskNode) {
        let Some((repository, _)) = repository(&self.root_of(node)).await else {
            return;
        };
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let service = Worktrees::new(
            tmrw_hooks::Hooks::default(),
            WorktreeSettings::load(&repository, home.as_deref()),
        );
        let name = format!("pr-{}", node.id.0);
        let branch = format!("pr/{}", node.id.0);
        if let Ok(made) = service
            .create(Request {
                owner: &name,
                session: &name,
                launch: &repository,
                name: &name,
                branch: &branch,
                what: "worktree",
                pooled: true,
            })
            .await
        {
            self.places.insert(
                node.id,
                (
                    made.path.display().to_string(),
                    made.branch.unwrap_or(branch),
                ),
            );
        }
    }

    /// Starts `node` on a fresh session, in its worktree, linked to its ticket so that the ticket
    /// budget applies to it.
    fn launch(&mut self, node: &TaskNode) -> Result<(), tmrw_store::Error> {
        self.federation.forget(node.id);
        let id = crate::session::uuid();
        let place = self.places.remove(&node.id);
        let cwd = Self::cwd_of(node, place.as_ref(), &self.root_of(node));
        let launch = self.spec(node, &id, cwd);
        if let Err(error) = self.jobs.spawn(launch) {
            self.publish(&Event::TaskParked {
                node: node.id.0,
                reason: error.message().to_owned(),
            });
            return Ok(());
        }
        let (path, branch) = place.unzip();
        self.graph
            .start(node.id, &id, path.as_deref(), branch.as_deref())?;
        self.publish(&Event::TaskStarted {
            node: node.id.0,
            session_id: SessionId(id),
        });
        Ok(())
    }
}

impl Executor {
    /// The folder of the project `node` works for: the one whose pilot filed its ticket, else
    /// the folder the daemon runs in.
    fn root_of(&self, node: &TaskNode) -> PathBuf {
        self.root_of_ticket(node.ticket.as_deref())
    }

    fn root_of_ticket(&self, ticket: Option<&str>) -> PathBuf {
        ticket
            .and_then(|ticket| self.pilots.root_of(ticket))
            .map_or_else(|| self.root.clone(), Path::to_path_buf)
    }

    fn cwd_of(
        node: &TaskNode,
        place: Option<&(String, String)>,
        root: &std::path::Path,
    ) -> PathBuf {
        node.worktree
            .clone()
            .or_else(|| place.map(|(path, _)| path.clone()))
            .map_or_else(|| root.to_path_buf(), PathBuf::from)
    }

    /// Gives a ready PR node to a host with room: the session runs there, its worktree stays here.
    async fn place_remote(&mut self, node: &TaskNode) -> bool {
        if node.worktree.is_none() && !self.places.contains_key(&node.id) {
            self.place(node).await;
        }
        let place = self.places.get(&node.id).cloned();
        let cwd = Self::cwd_of(node, place.as_ref(), &self.root_of(node));
        let id = crate::session::uuid();
        let launch = self.spec(node, &id, cwd.clone());
        if !self.federation.place(node.id, &cwd, launch).await {
            return false;
        }
        self.places.remove(&node.id);
        let (path, branch) = place.unzip();
        let started = self
            .graph
            .start(node.id, &id, path.as_deref(), branch.as_deref());
        if started.is_ok() {
            self.publish(&Event::TaskStarted {
                node: node.id.0,
                session_id: SessionId(id),
            });
        }
        true
    }

    /// How a session for `node` starts in `cwd`.
    fn spec(&self, node: &TaskNode, id: &str, cwd: PathBuf) -> Launch {
        let mut args: Vec<String> = node
            .ticket
            .iter()
            .flat_map(|ticket| ["--ticket".to_owned(), ticket.clone()])
            .collect();
        if let Some(account) = &self.account {
            args.push(format!("--account={account}"));
        }
        let mut prompt = node.title.clone();
        if node.kind == NodeKind::Plan {
            args.extend([
                "-p".to_owned(),
                "--model".to_owned(),
                self.models.tier(tmrw_core::Role::Planner, 0).model,
                "--json-schema".to_owned(),
                GoalPlan::schema().to_string(),
                "-o".to_owned(),
                self.plan_file(node.id).to_string_lossy().into_owned(),
            ]);
            prompt = format!(
                "{}{}{}",
                AgentRole::planner().render(),
                self.directive(MethodPhase::Frame),
                node.title
            );
        }
        match node.kind {
            NodeKind::Supervision => {
                args.extend([
                    "-p".to_owned(),
                    "--model".to_owned(),
                    SUPERVISOR_MODEL.to_owned(),
                    "--json-schema".to_owned(),
                    SupervisorDecision::schema().to_string(),
                    "-o".to_owned(),
                    review::side_file(&self.journal, "supervision", node.id.0)
                        .to_string_lossy()
                        .into_owned(),
                ]);
            }
            NodeKind::Pr => {
                // What the person decided for the ticket in the inbox, after an escalation.
                let consigne = node.ticket.as_deref().and_then(|ticket| {
                    let data = self.journal.parent()?;
                    super::consignes::Consignes::new(data).take(ticket)
                });
                let model = consigne
                    .as_ref()
                    .and_then(|consigne| consigne.model.clone())
                    .or_else(|| {
                        std::fs::read_to_string(review::side_file(
                            &self.journal,
                            "model",
                            node.id.0,
                        ))
                        .ok()
                    })
                    .unwrap_or_else(|| {
                        let failures = review::Failures::of(&self.journal, node.id.0).count();
                        self.models.tier(tmrw_core::Role::Executor, failures).model
                    });
                args.extend(["--model".to_owned(), model]);
                prompt = self.executor_prompt(node, &cwd);
                if let Some(consigne) = consigne {
                    prompt.push_str("\n\n## Instruction of the person for this ticket\n");
                    prompt.push_str(&consigne.text);
                }
            }
            NodeKind::Review => {
                let criteria = self.criteria(node);
                args.extend([
                    "-p".to_owned(),
                    "-o".to_owned(),
                    review::side_file(&self.journal, "review", node.id.0)
                        .to_string_lossy()
                        .into_owned(),
                ]);
                prompt = format!(
                    "{}{}",
                    self.directive(MethodPhase::Review),
                    review::reviewer_prompt(&node.title, &criteria)
                );
            }
            _ => {}
        }
        Launch {
            id: id.to_owned(),
            name: node.title.lines().next().map(str::to_owned),
            cwd,
            exe: std::env::current_exe().unwrap_or_default(),
            args,
            prompt: Some(prompt),
            env: std::env::vars()
                .filter(|(name, _)| name != "TMRW_JOB_ID")
                .collect(),
            resume_from: None,
        }
    }

    fn directive(&self, phase: MethodPhase) -> String {
        self.method.directive(phase).unwrap_or_default()
    }

    fn criteria(&self, node: &TaskNode) -> Vec<Criterion> {
        MissionLedger::open(&self.journal)
            .and_then(|ledger| ledger.criteria(&Self::mission_of(node)))
            .unwrap_or_default()
    }

    /// The task of a fresh executor: its role with scope, criteria and ledger, then the report
    /// of the attempt before it when there was one.
    fn executor_prompt(&self, node: &TaskNode, cwd: &std::path::Path) -> String {
        let criteria = self
            .criteria(node)
            .iter()
            .map(|criterion| match &criterion.proof_command {
                Some(command) => format!("- {} (proof: `{command}`)", criterion.text),
                None => format!("- {}", criterion.text),
            })
            .collect::<Vec<_>>()
            .join("\n");
        let ledger = MissionLedger::open(&self.journal)
            .and_then(|ledger| ledger.markdown(&Self::mission_of(node)))
            .unwrap_or_default();
        let mut prompt = format!(
            "{}{}{}{}",
            AgentRole::executor(&node.title, &criteria, &ledger).render(),
            self.directive(MethodPhase::Deliver),
            self.directive(MethodPhase::Verify),
            node.title
        );
        prompt.push_str(&self.pilots.checking(node, &self.graph).unwrap_or_default());
        prompt.push_str(TASK_LIST);
        prompt.push_str(&Self::milestone(cwd));
        prompt.push_str(&format!(
            "\n\nBefore you stop, write your report as JSON {{\"facts\": [], \"decisions\": [], \"dead_ends\": []}} to `{}`.",
            review::side_file(&self.journal, "mission-report", node.id.0).display()
        ));
        let report = review::side_file(&self.journal, "report", node.id.0);
        if let Ok(text) = std::fs::read_to_string(&report) {
            prompt.push_str("\n\n## Report of the previous attempt\n");
            prompt.push_str(&text);
        }
        prompt
    }
}

impl Executor {
    /// The reset at the milestone: the git state the fresh session starts from, and the rule of
    /// one criterion per session, which commits then stops.
    fn milestone(cwd: &std::path::Path) -> String {
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .args(args)
                .current_dir(cwd)
                .output()
                .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned())
                .unwrap_or_default()
        };
        format!(
            "\n\n## Git state\n```\n{}\n```\nUncommitted:\n```\n{}\n```\n\n## Session rule\n\
Take the first criterion that does not pass, meet it, commit, then stop. The next criterion \
belongs to a fresh session: the journal is the memory, not this conversation.",
            git(&["log", "--oneline", "-5"]),
            git(&["status", "--short"])
        )
    }
}

/// `17:40`, the local hour of `at` (Unix seconds).
fn hour(at: u64) -> String {
    i64::try_from(at)
        .ok()
        .and_then(|at| jiff::Timestamp::from_second(at).ok())
        .map(|at| {
            at.to_zoned_datetime(jiff::tz::TimeZone::system())
                .strftime("%H:%M")
                .to_string()
        })
        .unwrap_or_default()
}

/// What the machine and the subscription say now.
fn sample(root: &std::path::Path, registry: &AccountRegistry) -> Load {
    let probe = Probe::new(root);
    let machine = probe.light();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let windows = registry
        .load()
        .ok()
        .and_then(|loaded| {
            loaded
                .default_of(PACED_PROVIDER)
                .and_then(|account| account.quota.clone())
        })
        .map(|quota| WindowPace::of(&quota, now))
        .unwrap_or_default();
    Load {
        cores: machine.cpus(),
        load: probe.load_average(),
        available_mb: machine.memory().map(|memory| memory.available_mb()),
        free_disk_mb: probe.disk().map(|disk| disk.free_mb()),
        windows,
    }
}

/// The reference of `ticket` in the backlog `source`: as a user cites it (`#87`, `fp:…`), or as
/// the pilot files it (`<source>#<reference>`).
fn ticket_reference(ticket: &str, source: &str) -> Option<tmrw_work::TicketRef> {
    let ticket = ticket.trim();
    let reference = ticket
        .strip_prefix(source)
        .and_then(|rest| rest.strip_prefix('#'))
        .unwrap_or(ticket);
    tmrw_work::TicketRef::parse(reference)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reversible_recommendation_of_the_engine_is_due_after_the_inbox_delay() {
        assert_eq!(due(1_000), 1_000 + 3_600_000);
    }

    #[test]
    fn the_questions_an_executor_parked_are_read_for_the_supervisor() {
        let entry = |kind, question: serde_json::Value| tmrw_core::InboxEntry {
            id: "e".to_owned(),
            session: SessionId("s".to_owned()),
            project: "/p".to_owned(),
            kind,
            question,
            recommendation: None,
            reversible: true,
            due_at: None,
            state: tmrw_core::InboxState::Pending,
            answer: None,
            settled_by: None,
            created_at: 0,
            updated_at: 0,
        };
        let pending = [
            entry(
                tmrw_core::InboxKind::Question,
                json!({"questions": [{"question": "SQLite ?"}, {"question": "Migrer ?"}]}),
            ),
            entry(tmrw_core::InboxKind::Notice, json!({"notice": "n"})),
        ];
        assert_eq!(Executor::unanswered(&pending), "SQLite ? / Migrer ?");
        assert_eq!(Executor::unanswered(&[]), "");
    }

    #[test]
    fn the_budget_of_a_ticket_reads_the_reference_the_pilot_files() {
        let source = "backlog:/p/docs/backlog.md";
        let reference = |ticket: &str| {
            ticket_reference(ticket, source).map(|reference| reference.as_str().to_owned())
        };
        assert_eq!(reference("#87").as_deref(), Some("#87"));
        assert_eq!(
            reference("backlog:/p/docs/backlog.md#fp:0123456789abcdef").as_deref(),
            Some("fp:0123456789abcdef")
        );
        assert_eq!(
            reference("backlog:/p/docs/backlog.md##12").as_deref(),
            Some("#12")
        );
        assert_eq!(reference("backlog:/autre.md#fp:0123456789abcdef"), None);
    }
}
