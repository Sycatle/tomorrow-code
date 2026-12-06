//! The backlog pilot: with a source of tickets (the backlog file, or the GitHub issues
//! `tickets.source` names) and an objective, the open tickets are given to the planner, the
//! independent ones in parallel (no declared dependency, no file known to both) up to the free
//! places of the project. It stops only on an exception (a question that waits, two failures in a
//! row on an item, an irreversible action submitted to the person, the quota) and says why; it
//! never creates a ticket of its own. The last PR of a backlog item checks its box in its own diff;
//! the last PR of an issue closes it. Each project the daemon knows has its own pilot, rooted at
//! its folder.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use tmrw_core::{InboxEntry, InboxKind};
use tmrw_store::{NewNode, NodeKind, NodeState, TaskGraph, TaskNode};
use tmrw_work::{BacklogFile, GithubSource, Snapshot, Ticket, TicketSource};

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

    /// Why this pilot stops: a question or an irreversible action of its project that waits
    /// (`pending`), an item that failed twice in a row, the quota (`quota`).
    fn stop(&self, graph: &TaskGraph, pending: &[InboxEntry], quota: Option<&str>) -> Option<Stop> {
        let root = self.root.to_string_lossy();
        let mine = pending.iter().filter(|entry| entry.project == root);
        if mine
            .clone()
            .any(|entry| matches!(entry.kind, InboxKind::Question | InboxKind::Framing))
        {
            return Some(Stop::Question);
        }
        if mine.clone().any(|entry| !entry.reversible) {
            return Some(Stop::Irreversible);
        }
        let mut tails: BTreeMap<&str, (u32, &str)> = BTreeMap::new();
        for node in graph.nodes().filter(|node| self.files(node)) {
            let Some(ticket) = node.ticket.as_deref() else {
                continue;
            };
            let tail = tails.entry(ticket).or_insert((0, ""));
            *tail = match node.state {
                NodeState::Failed => (tail.0 + 1, node.title.as_str()),
                _ => (0, ""),
            };
        }
        if let Some((_, title)) = tails.values().find(|(failed, _)| *failed >= FAILURES) {
            return Some(Stop::Failures(
                title
                    .split(" (objective:")
                    .next()
                    .unwrap_or(title)
                    .to_owned(),
            ));
        }
        quota.map(|reason| Stop::Quota(reason.to_owned()))
    }

    /// Files the planner nodes of the next independent items, up to `places` items in flight,
    /// among the items of the objectives `runs` lets go on (by their name); `go` files the next
    /// one whatever the mode, the person asked for it.
    async fn advance(
        &mut self,
        graph: &mut TaskGraph,
        runs: impl Fn(&str) -> bool,
        places: usize,
        go: bool,
    ) -> Result<(), tmrw_store::Error> {
        let mut busy: BTreeSet<String> = BTreeSet::new();
        let mut filed: BTreeMap<String, NodeState> = BTreeMap::new();
        for node in graph.nodes().filter(|node| self.files(node)) {
            let Some(ticket) = node.ticket.clone() else {
                continue;
            };
            if !matches!(node.state, NodeState::Done | NodeState::Failed) {
                busy.insert(ticket.clone());
            }
            filed.insert(ticket, node.state);
        }
        let free = if go {
            1
        } else {
            places.saturating_sub(busy.len())
        };
        if free == 0 {
            return Ok(());
        }
        let Some((id, snapshot)) = self.read().await else {
            return Ok(());
        };
        let reference = |ticket: &Ticket| format!("{id}#{}", ticket.reference());
        let open: Vec<&Ticket> = snapshot
            .tickets()
            .iter()
            .filter(|ticket| !ticket.is_delivered())
            .filter(|ticket| go || ticket.objective().is_some_and(&runs))
            .collect();
        let in_flight: Vec<Item> = open
            .iter()
            .filter(|ticket| busy.contains(&reference(ticket)))
            .map(|ticket| Item::of(ticket))
            .collect();
        // An item merged whose box this checkout does not show checked yet waits; one that failed
        // once is filed again.
        let waiting: Vec<&Ticket> = open
            .iter()
            .copied()
            .filter(|ticket| {
                filed
                    .get(&reference(ticket))
                    .is_none_or(|state| *state == NodeState::Failed)
            })
            .collect();
        let items: Vec<Item> = waiting.iter().map(|ticket| Item::of(ticket)).collect();
        for index in independent(&items, &in_flight, free) {
            let next = waiting[index];
            graph.add(NewNode {
                kind: NodeKind::Plan,
                title: format!(
                    "{} (objective: {})",
                    next.title(),
                    next.objective().unwrap_or_default()
                ),
                ticket: Some(reference(next)),
                depends_on: vec![],
                branch: None,
                worktree: None,
            })?;
        }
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

/// What the pilots read at each beat.
pub(super) struct Lane<'a> {
    /// Whether the objective (project, name) goes on.
    pub(super) runs: &'a (dyn Fn(&Path, &str) -> bool + Sync),
    /// The items of a project that may be in flight at once.
    pub(super) places: &'a (dyn Fn(&Path) -> usize + Sync),
    /// Whether the person asked for the next item of a project.
    pub(super) go: &'a (dyn Fn(&Path) -> bool + Sync),
    /// The decisions that wait, of every project.
    pub(super) pending: &'a [InboxEntry],
    /// Why the quota stops the pilots, when it does.
    pub(super) quota: Option<&'a str>,
}

/// The pilots of the projects the daemon knows, each with its own root: the folders of
/// `projects.json`, whatever folder the daemon runs in.
#[derive(Default)]
pub(super) struct Pilots {
    pilots: Vec<Pilot>,
    /// The stop of each project whose pilot stopped, as last told.
    stops: BTreeMap<PathBuf, Stop>,
}

/// How many failures in a row of the same item stop the pilot.
const FAILURES: u32 = 2;

/// Why the pilot of a project stopped filing items. The person reads it in the status line and the
/// inbox; it goes on by itself once the cause is gone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Stop {
    Question,
    Failures(String),
    Irreversible,
    Quota(String),
}

impl Stop {
    pub(super) fn reason(&self) -> String {
        match self {
            Self::Question => "pilot stopped: a question waits for you".to_owned(),
            Self::Failures(title) => format!("pilot stopped: \"{title}\" failed twice in a row"),
            Self::Irreversible => {
                "pilot stopped: an irreversible action waits for your decision".to_owned()
            }
            Self::Quota(why) => format!("pilot stopped: quota, {why}"),
        }
    }
}

/// What the pilot knows of an item to tell whether it is independent of the others: its key
/// (`P2` of `P2. Title`) and the text that may name other keys and files.
struct Item {
    key: Option<String>,
    text: String,
}

impl Item {
    fn of(ticket: &Ticket) -> Self {
        Self::new(ticket.title(), ticket.untrusted_body().unwrap_or_default())
    }

    fn new(title: &str, body: &str) -> Self {
        let key = title
            .split_once(". ")
            .map(|(key, _)| key.trim())
            .filter(|key| {
                !key.is_empty()
                    && key.len() <= 8
                    && !key.contains(' ')
                    && key.chars().any(|c| c.is_ascii_digit())
            })
            .map(str::to_owned);
        let text = format!("{title}\n{body}");
        let text = match &key {
            Some(key) => text.replacen(&format!("{key}."), "", 1),
            None => text,
        };
        Self { key, text }
    }

    /// Whether the item names `key` as a word.
    fn names(&self, key: &str) -> bool {
        self.text
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .any(|word| word == key)
    }

    /// The files it names between backticks.
    fn files(&self) -> BTreeSet<&str> {
        self.text
            .split('`')
            .skip(1)
            .step_by(2)
            .filter(|code| !code.contains(' ') && (code.contains('/') || code.contains('.')))
            .map(|code| code.trim_end_matches('/'))
            .collect()
    }
}

/// The indexes of `items`, in order, that may start now beside `in_flight`, at most `free`: an
/// item waits when it names the key of an earlier open item or of one in flight (a declared
/// dependency), or a file an item started or in flight names.
fn independent(items: &[Item], in_flight: &[Item], free: usize) -> Vec<usize> {
    let mut chosen: Vec<usize> = Vec::new();
    let mut taken: BTreeSet<&str> = in_flight.iter().flat_map(Item::files).collect();
    for (index, item) in items.iter().enumerate() {
        if chosen.len() >= free {
            break;
        }
        let depends = items[..index]
            .iter()
            .chain(in_flight)
            .filter_map(|other| other.key.as_deref())
            .any(|key| item.names(key));
        let files = item.files();
        if depends || files.iter().any(|file| taken.contains(file)) {
            continue;
        }
        taken.extend(files);
        chosen.push(index);
    }
    chosen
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
    /// goes on, `places` how many items of a project may be in flight, `go` whether the person
    /// asked for its next item. A pilot that stops on `pending` or `quota` files nothing; the
    /// stops that changed are returned, `None` for a pilot that goes on again.
    pub(super) async fn advance(
        &mut self,
        graph: &mut TaskGraph,
        lane: &Lane<'_>,
    ) -> Result<Vec<(PathBuf, Option<Stop>)>, tmrw_store::Error> {
        let mut changed = Vec::new();
        for pilot in &mut self.pilots {
            let root = pilot.root.clone();
            let go = (lane.go)(&root);
            let stop = pilot.stop(graph, lane.pending, lane.quota);
            if self.stops.get(&root) != stop.as_ref() {
                match &stop {
                    Some(stop) => self.stops.insert(root.clone(), stop.clone()),
                    None => self.stops.remove(&root),
                };
                changed.push((root.clone(), stop.clone()));
            }
            if stop.is_some() && !go {
                continue;
            }
            let runs = |name: &str| (lane.runs)(&root, name);
            pilot.advance(graph, runs, (lane.places)(&root), go).await?;
        }
        Ok(changed)
    }

    /// The folders of the projects followed.
    pub(super) fn roots(&self) -> Vec<PathBuf> {
        self.pilots.iter().map(|pilot| pilot.root.clone()).collect()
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
    use tmrw_store::TaskRun;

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

    #[test]
    fn the_independent_items_start_together_up_to_the_free_places() {
        let items = [
            Item::new("A1. Router in `crates/a/x.rs`", ""),
            Item::new("A2. Wire the router of A1", ""),
            Item::new("A3. Rename in `crates/a/x.rs`", ""),
            Item::new("A4. Docs", "in `docs/b.md`"),
            Item::new("A5. Tests", ""),
        ];
        assert_eq!(independent(&items, &[], 3), vec![0, 3, 4]);
        assert_eq!(independent(&items, &[], 1), vec![0]);
        assert_eq!(independent(&items, &[], 9), vec![0, 3, 4]);
        let flight = [Item::new("B1. Same file", "`docs/b.md`")];
        assert_eq!(
            independent(&items[3..], &flight, 2),
            vec![1],
            "a file in flight waits"
        );
        let flight = [Item::new("A1. Router", "")];
        assert_eq!(independent(&items[1..2], &flight, 2), Vec::<usize>::new());
    }

    fn entry(project: &str, kind: InboxKind, reversible: bool) -> InboxEntry {
        InboxEntry {
            id: "e".into(),
            session: tmrw_core::SessionId("s".into()),
            project: project.into(),
            kind,
            question: serde_json::json!({}),
            recommendation: None,
            reversible,
            due_at: None,
            state: tmrw_core::InboxState::Pending,
            answer: None,
            settled_by: None,
            created_at: 0,
            updated_at: 0,
        }
    }

    #[test]
    fn the_pilot_stops_only_on_an_exception_and_says_why() {
        let dir = tempfile::tempdir().unwrap();
        let mut graph = TaskGraph::open(dir.path().join("journal.db")).unwrap();
        let pilot = Pilot::new(PathBuf::from("/p"));
        let mut file = |state: NodeState| {
            let id = graph
                .add(NewNode {
                    kind: NodeKind::Plan,
                    title: "A1. Router (objective: Lot)".into(),
                    ticket: Some("backlog:/p/docs/backlog.md#fp:1".into()),
                    depends_on: vec![],
                    branch: None,
                    worktree: None,
                })
                .unwrap();
            let run = TaskRun {
                node: id,
                session_id: "s".into(),
                issue: "crash loop".into(),
                cost_micro_usd: None,
                proofs: vec![],
            };
            if state == NodeState::Failed {
                graph.finish(id, false, run).unwrap();
            }
        };
        file(NodeState::Failed);
        drop(file);
        assert_eq!(
            pilot.stop(&graph, &[], None),
            None,
            "one failure is tried again"
        );
        let other = [entry("/q", InboxKind::Question, true)];
        assert_eq!(pilot.stop(&graph, &other, None), None, "another project");
        let question = [entry("/p", InboxKind::Question, true)];
        assert_eq!(pilot.stop(&graph, &question, None), Some(Stop::Question));
        let merge = [entry("/p", InboxKind::Merge, false)];
        assert_eq!(pilot.stop(&graph, &merge, None), Some(Stop::Irreversible));
        let quota = pilot.stop(&graph, &[], Some("the 5h window"));
        assert_eq!(quota, Some(Stop::Quota("the 5h window".into())));
        assert!(quota.unwrap().reason().contains("quota"));
        let mut graph = graph;
        let id = graph
            .add(NewNode {
                kind: NodeKind::Plan,
                title: "A1. Router (objective: Lot)".into(),
                ticket: Some("backlog:/p/docs/backlog.md#fp:1".into()),
                depends_on: vec![],
                branch: None,
                worktree: None,
            })
            .unwrap();
        let run = TaskRun {
            node: id,
            session_id: "s".into(),
            issue: "crash loop".into(),
            cost_micro_usd: None,
            proofs: vec![],
        };
        graph.finish(id, false, run).unwrap();
        let stop = pilot.stop(&graph, &[], None).unwrap();
        assert_eq!(stop, Stop::Failures("A1. Router".into()));
        assert!(stop.reason().contains("failed twice"), "{}", stop.reason());
    }
}
