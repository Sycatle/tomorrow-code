//! The mission of the engine as a session sees it: the task graph of the journal, read and
//! driven for the pause, resume and stop a person asks.

use std::path::PathBuf;

use futures::future::BoxFuture;
use tmrw_core::{Gesture, MissionBoard, MissionNode};
use tmrw_store::{NodeId, NodeState, TaskGraph, TaskNode, TaskRun};

/// The graph in the journal at `journal`, opened afresh for each call so it shows what the
/// engine of the daemon wrote last.
pub struct JournalMission {
    journal: PathBuf,
}

impl JournalMission {
    pub fn new(journal: PathBuf) -> Self {
        Self { journal }
    }
}

fn open(node: &TaskNode) -> bool {
    !matches!(node.state, NodeState::Done | NodeState::Failed)
}

fn stopped(node: &TaskNode) -> TaskRun {
    TaskRun {
        node: node.id,
        session_id: node.session_id.clone().unwrap_or_default(),
        issue: "stopped by the person".to_owned(),
        cost_micro_usd: None,
        proofs: vec![],
    }
}

fn view(journal: &PathBuf) -> Result<Vec<MissionNode>, String> {
    let graph = TaskGraph::open(journal).map_err(|error| error.to_string())?;
    Ok(graph
        .nodes()
        .map(|node| MissionNode {
            node: node.id.0,
            kind: node.kind.name().to_owned(),
            title: node.title.clone(),
            state: node.state.name().to_owned(),
            depends_on: graph.depends_on(node.id).map(|id| id.0).collect(),
            attempt: node.attempt,
            cost_micro_usd: graph
                .runs(node.id)
                .map(|runs| runs.iter().filter_map(|run| run.cost_micro_usd).sum())
                .unwrap_or(0),
        })
        .collect())
}

fn apply(journal: &PathBuf, target: Option<i64>, gesture: Gesture) -> Result<(), String> {
    let mut graph = TaskGraph::open(journal).map_err(|error| error.to_string())?;
    let nodes: Vec<TaskNode> = graph
        .nodes()
        .filter(|node| target.is_none_or(|id| node.id == NodeId(id)))
        .cloned()
        .collect();
    if target.is_some() && nodes.is_empty() {
        return Err(format!("no node {}", target.unwrap_or_default()));
    }
    for node in nodes {
        let done = match gesture {
            Gesture::Pause if open(&node) && node.state != NodeState::Parked => {
                graph.park(node.id)
            }
            Gesture::Resume if node.state == NodeState::Parked => graph.requeue(node.id),
            Gesture::Stop if open(&node) => graph.finish(node.id, false, stopped(&node)),
            _ => Ok(()),
        };
        done.map_err(|error| error.to_string())?;
    }
    Ok(())
}

impl MissionBoard for JournalMission {
    fn view(&self) -> BoxFuture<'static, Result<Vec<MissionNode>, String>> {
        let journal = self.journal.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || view(&journal))
                .await
                .map_err(|error| error.to_string())?
        })
    }

    fn apply(&self, node: Option<i64>, gesture: Gesture) -> BoxFuture<'static, Result<(), String>> {
        let journal = self.journal.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || apply(&journal, node, gesture))
                .await
                .map_err(|error| error.to_string())?
        })
    }
}
