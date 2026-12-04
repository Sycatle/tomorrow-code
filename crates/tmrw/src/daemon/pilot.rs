//! The backlog pilot: with a backlog file and an objective, the first unchecked item is given to
//! the planner, and the next one only starts when every PR of the previous one is merged green.
//! It stops on any node that is not done (failed, parked, waiting for a decision of the inbox) and
//! never creates a ticket of its own. The last PR of an item checks its box in its own diff.

use std::path::{Path, PathBuf};

use tmrw_store::{NewNode, NodeKind, NodeState, TaskGraph, TaskNode};
use tmrw_work::{BacklogFile, TicketSource};

/// What the ticket of a node starts with when it comes from a backlog file.
const SOURCE: &str = "backlog:";

pub(super) struct Pilot {
    root: PathBuf,
    file: Option<BacklogFile>,
}

impl Pilot {
    pub(super) fn new(root: PathBuf) -> Self {
        Self { root, file: None }
    }

    /// Files the planner node of the next item when the previous one is delivered, among the
    /// items of the objectives `runs` lets go on (by their name).
    pub(super) fn advance(
        &mut self,
        graph: &mut TaskGraph,
        runs: impl Fn(&str) -> bool,
    ) -> Result<(), tmrw_store::Error> {
        if self.file.is_none() {
            self.file = BacklogFile::locate(&self.root, None);
        }
        let Some(file) = self.file.as_mut() else {
            return Ok(());
        };
        let mut merged = Vec::new();
        for node in graph.nodes().filter(|node| Self::of_backlog(node)) {
            if node.state != NodeState::Done {
                return Ok(());
            }
            merged.extend(node.ticket.clone());
        }
        let Ok(snapshot) = file.read() else {
            return Ok(());
        };
        let Some(next) = snapshot
            .tickets()
            .iter()
            .filter(|ticket| ticket.objective().is_some_and(&runs))
            .find(|ticket| !ticket.is_delivered())
        else {
            return Ok(());
        };
        let ticket = format!("{}#{}", file.id(), next.reference());
        if merged.contains(&ticket) {
            // Merged, but this checkout does not show the box checked yet.
            return Ok(());
        }
        graph.add(NewNode {
            kind: NodeKind::Plan,
            title: format!(
                "{} (objective: {})",
                next.title(),
                next.objective().unwrap_or_default()
            ),
            ticket: Some(ticket),
            depends_on: vec![],
            branch: None,
            worktree: None,
        })?;
        Ok(())
    }

    /// The line added to the task of the executor of `pr` when it is the last PR of its item.
    pub(super) fn checking(&self, pr: &TaskNode, graph: &TaskGraph) -> Option<String> {
        let ticket = pr.ticket.as_deref()?;
        let (source, _) = ticket.rsplit_once('#')?;
        let file = Path::new(source.strip_prefix(SOURCE)?);
        let last = !graph.nodes().any(|other| {
            other.id != pr.id
                && other.kind == NodeKind::Pr
                && other.ticket.as_deref() == Some(ticket)
                && other.state != NodeState::Done
        });
        last.then(|| {
            let file = file.strip_prefix(&self.root).unwrap_or(file);
            format!(
                "\n\nThis is the last PR of its backlog item: in the same diff, check the box of the item in `{}` (`- [ ]` becomes `- [x]`).",
                file.display()
            )
        })
    }

    fn of_backlog(node: &TaskNode) -> bool {
        node.ticket
            .as_deref()
            .is_some_and(|ticket| ticket.starts_with(SOURCE))
    }
}
