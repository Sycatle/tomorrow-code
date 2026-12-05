//! The backlog pilot: with a source of tickets (the backlog file, or the GitHub issues
//! `tickets.source` names) and an objective, the first open ticket is given to the planner, and the
//! next one only starts when every PR of the previous one is merged green. It stops on any node
//! that is not done (failed, parked, waiting for a decision of the inbox) and never creates a
//! ticket of its own. The last PR of a backlog item checks its box in its own diff; the last PR of
//! an issue closes it. Each project the daemon knows has its own pilot, rooted at its folder.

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

struct Pilot {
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
    fn new(root: PathBuf) -> Self {
        Self {
            root,
            file: None,
            github: None,
        }
    }

    /// Files the planner node of the next item when the previous one is delivered, among the
    /// items of the objectives `runs` lets go on (by their name).
    async fn advance(
        &mut self,
        graph: &mut TaskGraph,
        runs: impl Fn(&str) -> bool,
    ) -> Result<(), tmrw_store::Error> {
        if graph
            .nodes()
            .any(|node| self.files(node) && node.state != NodeState::Done)
        {
            return Ok(());
        }
        let Some((id, snapshot)) = self.read().await else {
            return Ok(());
        };
        let merged: Vec<String> = graph
            .nodes()
            .filter(|node| self.files(node))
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
    fn checking(&self, pr: &TaskNode, graph: &TaskGraph) -> Option<String> {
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

    /// A node this pilot filed: its ticket comes from the backlog file or GitHub issues of its
    /// project.
    fn files(&self, node: &TaskNode) -> bool {
        node.ticket
            .as_deref()
            .is_some_and(|ticket| self.owns(ticket))
    }

    /// Whether `ticket` comes from a source of this pilot's project: a backlog file under its
    /// folder, or the GitHub repository its `tickets.source` names.
    fn owns(&self, ticket: &str) -> bool {
        if let Some(rest) = ticket.strip_prefix(SOURCE) {
            return rest
                .split_once('#')
                .is_some_and(|(file, _)| Path::new(file).starts_with(&self.root));
        }
        ticket.strip_prefix(GITHUB).is_some_and(|rest| {
            super::tickets_source(&self.root)
                .github()
                .is_some_and(|repo| rest.split_once('#').is_some_and(|(of, _)| of == repo))
        })
    }
}

/// The pilots of the projects the daemon knows, each with its own root: the folders of
/// `projects.json`, whatever folder the daemon runs in.
#[derive(Default)]
pub(super) struct Pilots {
    pilots: Vec<Pilot>,
}

impl Pilots {
    /// Follows the projects of `roots`: a new one gets its pilot, a removed one loses it.
    pub(super) fn refresh(&mut self, roots: &[String]) {
        self.pilots
            .retain(|pilot| roots.iter().any(|root| Path::new(root) == pilot.root));
        for root in roots {
            if !self
                .pilots
                .iter()
                .any(|pilot| Path::new(root) == pilot.root)
            {
                self.pilots.push(Pilot::new(PathBuf::from(root)));
            }
        }
    }

    /// Advances the pilot of each project; `runs` says whether the objective (project, name)
    /// goes on.
    pub(super) async fn advance(
        &mut self,
        graph: &mut TaskGraph,
        runs: impl Fn(&Path, &str) -> bool,
    ) -> Result<(), tmrw_store::Error> {
        for pilot in &mut self.pilots {
            let root = pilot.root.clone();
            pilot.advance(graph, |name| runs(&root, name)).await?;
        }
        Ok(())
    }

    /// The folder of the project `ticket` belongs to, when a pilot filed it.
    pub(super) fn root_of(&self, ticket: &str) -> Option<&Path> {
        self.pilots
            .iter()
            .find(|pilot| pilot.owns(ticket))
            .map(|pilot| pilot.root.as_path())
    }

    pub(super) fn checking(&self, pr: &TaskNode, graph: &TaskGraph) -> Option<String> {
        let ticket = pr.ticket.as_deref()?;
        self.pilots
            .iter()
            .find(|pilot| pilot.owns(ticket))?
            .checking(pr, graph)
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

    #[test]
    fn each_project_has_its_pilot_and_owns_its_tickets() {
        let mut pilots = Pilots::default();
        pilots.refresh(&["/a".to_owned(), "/b".to_owned()]);
        assert_eq!(
            pilots.root_of("backlog:/b/docs/backlog.md#fp:0123456789abcdef"),
            Some(Path::new("/b"))
        );
        assert_eq!(pilots.root_of("backlog:/ab/docs/backlog.md##1"), None);
        pilots.refresh(&["/a".to_owned()]);
        assert_eq!(pilots.root_of("backlog:/b/docs/backlog.md##1"), None);
        assert_eq!(
            pilots.root_of("backlog:/a/docs/backlog.md##1"),
            Some(Path::new("/a"))
        );
    }
}
