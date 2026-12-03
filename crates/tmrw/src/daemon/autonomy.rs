//! The executor of the task graph: on a beat, it settles the nodes that run (done, failed, parked
//! for a lost heartbeat, relaunched when no session lives), then starts the ready nodes of kind
//! PR that the admission control lets in, one fresh session each, and tells the clients.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tmrw_config::Probe;
use tmrw_context::AgentRole;
use tmrw_core::{Admission, Estimate, Event, Load, GoalPlan, Router, SessionId, WindowPace};
use tmrw_provider::AccountRegistry;
use tmrw_store::{NodeId, NodeKind, NodeState, TaskGraph, TaskNode, TaskRun};
use tokio::sync::broadcast;

use super::jobs::{Card, JobState, Jobs, Launch};
use super::planning::Planning;

/// The pause between two looks at the graph.
const BEAT: Duration = Duration::from_secs(5);
/// The provider whose windows pace the engine.
/// The model of the planner sessions: the strong one.
const PLANNER_MODEL: &str = "opus";
const PACED_PROVIDER: &str = "anthropic";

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
}

impl Executor {
    pub(super) fn new(
        journal: PathBuf,
        graph: TaskGraph,
        jobs: Arc<Jobs>,
        events: broadcast::Sender<String>,
        admission: Admission,
        registry: AccountRegistry,
    ) -> Self {
        Self {
            journal,
            graph,
            jobs,
            events,
            admission,
            root: std::env::current_dir().unwrap_or_default(),
            registry,
            waits: BTreeMap::new(),
        }
    }

    pub(super) async fn run(mut self) {
        loop {
            // The routines of the scheduler file their nodes through their own connection: read
            // the journal again, as it stands.
            if let Ok(graph) = TaskGraph::open(&self.journal) {
                self.graph = graph;
            }
            self.settle();
            let journal = self.journal.clone();
            let _ = Planning::new(&mut self.graph, &journal).open_answered();
            let (root, registry) = (self.root.clone(), self.registry.clone());
            let load = tokio::task::spawn_blocking(move || sample(&root, &registry))
                .await
                .unwrap_or_default();
            self.start_ready(&load);
            tokio::time::sleep(BEAT).await;
        }
    }

    fn publish(&self, event: &Event) {
        let line = json!({ "jsonrpc": "2.0", "method": "task", "params": event });
        let _ = self.events.send(line.to_string());
    }

    /// Settles the nodes a session carries, and wakes the parked ones whose session answers again.
    fn settle(&mut self) {
        let cards = self.jobs.list();
        let carried: Vec<TaskNode> = self
            .graph
            .nodes()
            
            .filter(|node| matches!(node.kind, NodeKind::Pr | NodeKind::Plan))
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
        let mission = node.ticket.clone().unwrap_or_else(|| format!("plan-{}", node.id.0));
        let (journal, session) = (self.journal.clone(), node.session_id.clone().unwrap_or_default());
        let project = self.root.to_string_lossy().into_owned();
        let made = Planning::new(&mut self.graph, &journal)
            .materialize(&plan, &mission, &session, &project)
            .is_ok();
        if made {
            self.journal_estimate(&plan, &session);
        }
        made
    }

    /// Estimates the plan from what the journal counted, journals the calculation; no budget is
    /// known here, so no decision goes to the inbox yet.
    fn journal_estimate(&self, plan: &GoalPlan, session: &str) {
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
    }

    /// A parked node whose session beats again runs again.
    fn resume(&mut self, node: &TaskNode) -> Result<(), tmrw_store::Error> {
        if let Some(session) = &node.session_id {
            self.graph.start(node.id, session, None, None)?;
        }
        Ok(())
    }

    fn start_ready(&mut self, load: &Load) {
        let mut running = self.graph.running().len();
        let ready: Vec<TaskNode> = self
            .graph
            .ready()
            .into_iter()
            .filter(|node| matches!(node.kind, NodeKind::Pr | NodeKind::Plan))
            .cloned()
            .collect();
        self.waits
            .retain(|id, _| ready.iter().any(|node| node.id == *id));
        for node in ready {
            if let Err(wait) = self.admission.admit(running, load) {
                self.waits.insert(node.id, wait.to_string());
                continue;
            }
            self.waits.remove(&node.id);
            match self.launch(&node) {
                Ok(()) => running += 1,
                Err(error) => self.publish(&Event::TaskParked {
                    node: node.id.0,
                    reason: error.to_string(),
                }),
            }
        }
    }

    /// Starts `node` on a fresh session, in its worktree, linked to its ticket so that the ticket
    /// budget applies to it.
    fn launch(&mut self, node: &TaskNode) -> Result<(), tmrw_store::Error> {
        let id = crate::session::uuid();
        let cwd = node
            .worktree
            .as_ref()
            .map_or_else(|| self.root.clone(), PathBuf::from);
        let mut args: Vec<String> = node
            .ticket
            .iter()
            .flat_map(|ticket| ["--ticket".to_owned(), ticket.clone()])
            .collect();
        let mut prompt = node.title.clone();
        if node.kind == NodeKind::Plan {
            args.extend([
                "-p".to_owned(),
                "--model".to_owned(),
                PLANNER_MODEL.to_owned(),
                "--json-schema".to_owned(),
                GoalPlan::schema().to_string(),
                "-o".to_owned(),
                self.plan_file(node.id).to_string_lossy().into_owned(),
            ]);
            prompt = format!("{}{}", AgentRole::planner().render(), node.title);
        }
        let launch = Launch {
            id: id.clone(),
            name: node.title.lines().next().map(str::to_owned),
            cwd,
            exe: std::env::current_exe().unwrap_or_default(),
            args,
            prompt: Some(prompt),
            env: std::env::vars()
                .filter(|(name, _)| name != "TMRW_JOB_ID")
                .collect(),
            resume_from: None,
        };
        if let Err(error) = self.jobs.spawn(launch) {
            self.publish(&Event::TaskParked {
                node: node.id.0,
                reason: error.message().to_owned(),
            });
            return Ok(());
        }
        self.graph.start(node.id, &id, None, None)?;
        self.publish(&Event::TaskStarted {
            node: node.id.0,
            session_id: SessionId(id),
        });
        Ok(())
    }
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
