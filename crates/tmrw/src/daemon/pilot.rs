//! The backlog pilot: with a source of tickets (the backlog file, or the GitHub issues
//! `tickets.source` names) and an objective, the first open ticket is given to the planner, and the
//! next one only starts when every PR of the previous one is merged green. It stops on any node
//! that is not done (failed, parked, waiting for a decision of the inbox) and never creates a
//! ticket of its own. The last PR of a backlog item checks its box in its own diff; the last PR of
//! an issue closes it.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use tmrw_store::{NewNode, NodeKind, NodeState, TaskGraph, TaskNode};
use tmrw_work::{BacklogFile, GithubSource, Snapshot, TicketSource};

/// What the ticket of a node starts with when it comes from a backlog file.
const SOURCE: &str = "backlog:";
/// What the ticket of a node starts with when it comes from GitHub issues.
const GITHUB: &str = "github:";
/// How long a reading of the GitHub issues stands before the pilot reads them again.
const GITHUB_EVERY: Duration = Duration::from_secs(60);

pub(super) struct Pilot {
    root: PathBuf,
    file: Option<BacklogFile>,
    github: Option<Remote>,
}

/// The GitHub source the pilot follows, with its last reading.
struct Remote {
    source: GithubSource,
    repo: String,
    last: Option<(Instant, Snapshot)>,
}

impl Pilot {
    pub(super) fn new(root: PathBuf) -> Self {
        Self {
            root,
            file: None,
            github: None,
        }
    }

    /// Files the planner node of the next item when the previous one is delivered, among the
    /// items of the objectives `runs` lets go on (by their name).
    pub(super) async fn advance(
        &mut self,
        graph: &mut TaskGraph,
        runs: impl Fn(&str) -> bool,
    ) -> Result<(), tmrw_store::Error> {
        if graph
            .nodes()
            .any(|node| Self::piloted(node) && node.state != NodeState::Done)
        {
            return Ok(());
        }
        let Some((id, snapshot)) = self.read().await else {
            return Ok(());
        };
        let merged: Vec<String> = graph
            .nodes()
            .filter(|node| Self::piloted(node))
            .filter_map(|node| node.ticket.clone())
            .collect();
        let Some(next) = snapshot
            .tickets()
            .iter()
            .filter(|ticket| ticket.objective().is_some_and(&runs))
            .find(|ticket| !ticket.is_delivered())
        else {
            return Ok(());
        };
        let ticket = format!("{id}#{}", next.reference());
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
        let last = !graph.nodes().any(|other| {
            other.id != pr.id
                && other.kind == NodeKind::Pr
                && other.ticket.as_deref() == Some(ticket)
                && other.state != NodeState::Done
        });
        if !last {
            return None;
        }
        if let Some(issue) = ticket
            .strip_prefix(GITHUB)
            .and_then(|rest| rest.split_once('#'))
            .map(|(_, issue)| issue)
        {
            return Some(format!(
                "\n\nThis is the last PR of its GitHub issue: write `Closes {issue}` in the description of the pull request, so that its merge closes the issue."
            ));
        }
        let (source, _) = ticket.rsplit_once('#')?;
        let file = Path::new(source.strip_prefix(SOURCE)?);
        let file = file.strip_prefix(&self.root).unwrap_or(file);
        Some(format!(
            "\n\nThis is the last PR of its backlog item: in the same diff, check the box of the item in `{}` (`- [ ]` becomes `- [x]`).",
            file.display()
        ))
    }

    /// The id and the tickets of the source `tickets.source` names: its GitHub issues (read at
    /// most once a minute), else its backlog file.
    async fn read(&mut self) -> Option<(String, Snapshot)> {
        let setting = super::tickets_source(&self.root);
        let Some(repo) = setting.github() else {
            self.github = None;
            if self.file.is_none() {
                self.file = BacklogFile::locate(&self.root, setting.backlog());
            }
            let file = self.file.as_mut()?;
            return Some((file.id().to_owned(), file.read().ok()?));
        };
        if self
            .github
            .as_ref()
            .is_none_or(|remote| remote.repo != repo)
        {
            self.github = Some(Remote {
                source: GithubSource::new(repo),
                repo: repo.to_owned(),
                last: None,
            });
        }
        let remote = self.github.as_mut()?;
        let stale = remote
            .last
            .as_ref()
            .is_none_or(|(at, _)| at.elapsed() >= GITHUB_EVERY);
        if stale && let Ok(snapshot) = remote.source.snapshot().await {
            remote.last = Some((Instant::now(), snapshot));
        }
        let (_, snapshot) = remote.last.as_ref()?;
        Some((remote.source.id().to_owned(), snapshot.clone()))
    }

    /// A node the pilot filed: its ticket comes from a backlog file or GitHub issues.
    fn piloted(node: &TaskNode) -> bool {
        node.ticket
            .as_deref()
            .is_some_and(|ticket| ticket.starts_with(SOURCE) || ticket.starts_with(GITHUB))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_pr_of_an_issue_closes_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut graph = TaskGraph::open(dir.path().join("journal.db")).unwrap();
        let id = graph
            .add(NewNode {
                kind: NodeKind::Pr,
                title: "Router".into(),
                ticket: Some("github:me/project##12".into()),
                depends_on: vec![],
                branch: None,
                worktree: None,
            })
            .unwrap();
        let pr = graph.nodes().find(|node| node.id == id).unwrap().clone();
        let line = Pilot::new(dir.path().to_path_buf())
            .checking(&pr, &graph)
            .unwrap();
        assert!(line.contains("`Closes #12`"), "{line}");
    }
}
