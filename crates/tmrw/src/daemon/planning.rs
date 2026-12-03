//! The plan of a goal becomes nodes: one PR node per planned PR with its edges, a gate node per
//! question that waits in the inbox, and the criteria of each PR in the registry of the mission.
//! A PR that waits for no question starts without them; the answer of a question finishes its
//! gate, which makes the dependents ready.

use std::path::Path;

use tmrw_core::{GoalPlan, InboxEntry, InboxKind, InboxState, SessionId};
use tmrw_store::{
    Criterion, Journal, MissionLedger, NewNode, NodeId, NodeKind, NodeState, TaskGraph, TaskRun,
};

/// The ticket of a gate node: `question:<inbox id>`.
const GATE: &str = "question:";

pub(super) struct Planning<'a> {
    graph: &'a mut TaskGraph,
    journal: &'a Path,
}

impl<'a> Planning<'a> {
    pub(super) fn new(graph: &'a mut TaskGraph, journal: &'a Path) -> Self {
        Self { graph, journal }
    }

    /// Creates the nodes of `plan` for the mission `mission`, run by the session `session`, and
    /// sends its questions to the inbox in one batch.
    pub(super) fn materialize(
        &mut self,
        plan: &GoalPlan,
        mission: &str,
        session: &str,
        project: &str,
    ) -> Result<(), tmrw_store::Error> {
        let (journal, ledger) = (
            Journal::open(self.journal)?,
            MissionLedger::open(self.journal)?,
        );
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_millis() as i64);
        let mut gates = std::collections::BTreeMap::new();
        for question in &plan.questions {
            let id = crate::session::uuid();
            journal.record_inbox(&InboxEntry {
                id: id.clone(),
                session: SessionId(session.to_owned()),
                project: project.to_owned(),
                kind: InboxKind::Framing,
                question: serde_json::json!({ "text": question.question, "mission": mission }),
                recommendation: Some(serde_json::json!(question.recommendation)),
                reversible: true,
                due_at: None,
                state: InboxState::Pending,
                answer: None,
                settled_by: None,
                created_at: now,
                updated_at: now,
            })?;
            let gate = self.graph.add(NewNode {
                kind: NodeKind::Plan,
                title: question.question.clone(),
                ticket: Some(format!("{GATE}{id}")),
                depends_on: vec![],
                branch: None,
                worktree: None,
            })?;
            self.graph.wait_for_decision(gate)?;
            gates.insert(question.key.as_str(), gate);
        }
        let mut nodes = std::collections::BTreeMap::new();
        for pr in plan
            .order()
            .map_err(|error| tmrw_store::Error::Io(std::io::Error::other(error)))?
        {
            let depends_on = pr
                .depends_on
                .iter()
                .map(|key| nodes[key.as_str()])
                .chain(pr.after_questions.iter().map(|key| gates[key.as_str()]))
                .collect();
            let id = self.graph.add(NewNode {
                kind: NodeKind::Pr,
                title: tmrw_core::NodeCard::of(pr).as_str().to_owned(),
                ticket: Some(mission.to_owned()),
                depends_on,
                branch: None,
                worktree: None,
            })?;
            nodes.insert(pr.key.as_str(), id);
            for (n, criterion) in pr.criteria.iter().enumerate() {
                ledger.set_criterion(
                    mission,
                    &Criterion {
                        id: format!("{}-{}", pr.key, n + 1),
                        text: criterion.text.clone(),
                        proof_command: criterion.proof_command.clone(),
                        passes: false,
                    },
                )?;
            }
        }
        Ok(())
    }

    /// Finishes the gates whose question has its answer: the nodes that waited for them are ready.
    pub(super) fn open_answered(&mut self) -> Result<(), tmrw_store::Error> {
        let waiting: Vec<(NodeId, String)> = self
            .graph
            .nodes()
            .filter(|node| node.kind == NodeKind::Plan && node.state == NodeState::WaitingDecision)
            .filter_map(|node| {
                Some((
                    node.id,
                    node.ticket.as_ref()?.strip_prefix(GATE)?.to_owned(),
                ))
            })
            .collect();
        if waiting.is_empty() {
            return Ok(());
        }
        let journal = Journal::open(self.journal)?;
        for (node, question) in waiting {
            let answered = journal.inbox_entry(&question)?.is_some_and(|entry| {
                matches!(entry.state, InboxState::Settled | InboxState::Applied)
            });
            if answered {
                self.graph.finish(
                    node,
                    true,
                    TaskRun {
                        node,
                        session_id: question,
                        issue: "answered".to_owned(),
                        cost_micro_usd: None,
                        proofs: vec![],
                    },
                )?;
            }
        }
        Ok(())
    }
}
