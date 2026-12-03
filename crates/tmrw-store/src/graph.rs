//! The durable graph of tasks (P4-1): the nodes the engine plans, runs and reviews, their
//! dependencies and their runs. Rows are only inserted: a node is the rows of its changes, the last
//! of which is where it stands. [`TaskGraph`] keeps the projection in memory and rebuilds it from
//! the journal at start, which is how a run survives a cut. No model is called here.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use rusqlite::{Connection, params};

use crate::{Error, connect, now_ms};

/// Created with the rest of the schema, version 19.
pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS task_node_events (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    node_id INTEGER NOT NULL,
    kind TEXT NOT NULL,
    title TEXT NOT NULL,
    ticket TEXT,
    state TEXT NOT NULL,
    attempt INTEGER NOT NULL,
    worktree TEXT,
    branch TEXT,
    session_id TEXT,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS task_node_events_by_node ON task_node_events(node_id, seq);
CREATE TRIGGER IF NOT EXISTS task_node_events_no_update BEFORE UPDATE ON task_node_events
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TRIGGER IF NOT EXISTS task_node_events_no_delete BEFORE DELETE ON task_node_events
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TABLE IF NOT EXISTS task_edges (
    node_id INTEGER NOT NULL,
    depends_on INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (node_id, depends_on)
);
CREATE TRIGGER IF NOT EXISTS task_edges_no_update BEFORE UPDATE ON task_edges
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TRIGGER IF NOT EXISTS task_edges_no_delete BEFORE DELETE ON task_edges
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TABLE IF NOT EXISTS task_runs (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    node_id INTEGER NOT NULL,
    session_id TEXT NOT NULL,
    issue TEXT NOT NULL,
    cost_micro_usd INTEGER,
    proofs TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS task_runs_by_node ON task_runs(node_id, seq);
CREATE TRIGGER IF NOT EXISTS task_runs_no_update BEFORE UPDATE ON task_runs
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TRIGGER IF NOT EXISTS task_runs_no_delete BEFORE DELETE ON task_runs
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TABLE IF NOT EXISTS task_cards (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    node_id INTEGER NOT NULL,
    card TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS task_cards_by_node ON task_cards(node_id, seq);
CREATE TRIGGER IF NOT EXISTS task_cards_no_update BEFORE UPDATE ON task_cards
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TRIGGER IF NOT EXISTS task_cards_no_delete BEFORE DELETE ON task_cards
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
";

/// The nodes one rebuild reads, at most: the projection stays bounded.
const MAX_NODES: i64 = 10_000;

/// The identity of a node: the place of its first row in the journal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NodeId(pub i64);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeKind {
    Plan,
    Pr,
    Review,
    Supervision,
    /// A routine of the scheduler that came due: one run of it.
    Routine,
}

impl NodeKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Plan => "plan",
            Self::Pr => "pr",
            Self::Review => "review",
            Self::Supervision => "supervision",
            Self::Routine => "routine",
        }
    }

    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "plan" => Self::Plan,
            "pr" => Self::Pr,
            "review" => Self::Review,
            "supervision" => Self::Supervision,
            "routine" => Self::Routine,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeState {
    Pending,
    Ready,
    Running,
    WaitingDecision,
    Done,
    Failed,
    Parked,
}

impl NodeState {
    pub fn name(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Ready => "ready",
            Self::Running => "running",
            Self::WaitingDecision => "waiting_decision",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Parked => "parked",
        }
    }

    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "pending" => Self::Pending,
            "ready" => Self::Ready,
            "running" => Self::Running,
            "waiting_decision" => Self::WaitingDecision,
            "done" => Self::Done,
            "failed" => Self::Failed,
            "parked" => Self::Parked,
            _ => return None,
        })
    }
}

/// A node as the last of its rows says it stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskNode {
    pub id: NodeId,
    pub kind: NodeKind,
    pub title: String,
    /// The ticket it works for, `source#reference`.
    pub ticket: Option<String>,
    pub state: NodeState,
    /// How many times it was started.
    pub attempt: u32,
    pub worktree: Option<String>,
    pub branch: Option<String>,
    /// The session that runs it now, or ran it last.
    pub session_id: Option<String>,
}

/// How a run of a node ended, with its cost and the proofs it left.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskRun {
    pub node: NodeId,
    pub session_id: String,
    pub issue: String,
    pub cost_micro_usd: Option<i64>,
    pub proofs: Vec<String>,
}

/// Where a node starts: its kind, title, ticket and the nodes it waits for.
#[derive(Debug, Clone)]
pub struct NewNode {
    pub kind: NodeKind,
    pub title: String,
    pub ticket: Option<String>,
    pub depends_on: Vec<NodeId>,
    /// The worktree and branch the node runs in, when they are made before it starts.
    pub worktree: Option<String>,
    pub branch: Option<String>,
}

/// The graph of tasks, written to the journal and projected in memory.
pub struct TaskGraph {
    conn: Connection,
    nodes: BTreeMap<NodeId, TaskNode>,
    deps: BTreeMap<NodeId, BTreeSet<NodeId>>,
}

impl TaskGraph {
    /// Opens the journal at `path` and rebuilds the graph from it.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, Error> {
        let mut graph = Self {
            conn: connect(path.as_ref())?,
            nodes: BTreeMap::new(),
            deps: BTreeMap::new(),
        };
        graph.rebuild()?;
        Ok(graph)
    }

    fn rebuild(&mut self) -> Result<(), Error> {
        self.nodes.clear();
        self.deps.clear();
        let mut statement = self.conn.prepare(
            "SELECT node_id, kind, title, ticket, state, attempt, worktree, branch, session_id
             FROM task_node_events WHERE node_id IN
                 (SELECT node_id FROM task_node_events WHERE node_id > 0 GROUP BY node_id
                  ORDER BY node_id DESC LIMIT ?1)
             ORDER BY seq",
        )?;
        let rows = statement.query_map([MAX_NODES], |row| {
            Ok((
                row.get::<_, String>(1)?,
                row.get::<_, String>(4)?,
                TaskNode {
                    id: NodeId(row.get(0)?),
                    kind: NodeKind::Plan,
                    title: row.get(2)?,
                    ticket: row.get(3)?,
                    state: NodeState::Pending,
                    attempt: row.get(5)?,
                    worktree: row.get(6)?,
                    branch: row.get(7)?,
                    session_id: row.get(8)?,
                },
            ))
        })?;
        for row in rows {
            let (kind, state, mut node) = row?;
            // A row of a later version (a kind or a state this one does not know) is left out.
            let (Some(kind), Some(state)) = (NodeKind::parse(&kind), NodeState::parse(&state))
            else {
                continue;
            };
            node.kind = kind;
            node.state = state;
            self.nodes.insert(node.id, node);
        }
        drop(statement);
        let mut statement = self
            .conn
            .prepare("SELECT node_id, depends_on FROM task_edges")?;
        let edges = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        for edge in edges {
            let (node, on): (i64, i64) = edge?;
            if self.nodes.contains_key(&NodeId(node)) {
                self.deps
                    .entry(NodeId(node))
                    .or_default()
                    .insert(NodeId(on));
            }
        }
        Ok(())
    }

    /// Adds a node, pending, with its dependencies.
    pub fn add(&mut self, new: NewNode) -> Result<NodeId, Error> {
        let tx = self.conn.transaction()?;
        let now = now_ms();
        tx.execute(
            "INSERT INTO task_node_events (node_id, kind, title, ticket, state, attempt, worktree, branch, created_at)
             VALUES (0, ?1, ?2, ?3, 'pending', 0, ?4, ?5, ?6)",
            params![new.kind.name(), new.title, new.ticket, new.worktree, new.branch, now],
        )?;
        let id = tx.last_insert_rowid();
        // The first row names the node by its own place.
        tx.execute(
            "INSERT INTO task_node_events (node_id, kind, title, ticket, state, attempt, worktree, branch, created_at)
             SELECT ?1, kind, title, ticket, state, attempt, worktree, branch, created_at
             FROM task_node_events WHERE seq = ?1",
            [id],
        )?;
        for on in &new.depends_on {
            tx.execute(
                "INSERT OR IGNORE INTO task_edges (node_id, depends_on, created_at)
                 VALUES (?1, ?2, ?3)",
                params![id, on.0, now],
            )?;
        }
        tx.commit()?;
        let id = NodeId(id);
        self.nodes.insert(
            id,
            TaskNode {
                id,
                kind: new.kind,
                title: new.title,
                ticket: new.ticket,
                state: NodeState::Pending,
                attempt: 0,
                worktree: new.worktree,
                branch: new.branch,
                session_id: None,
            },
        );
        self.deps.insert(id, new.depends_on.into_iter().collect());
        Ok(id)
    }

    pub fn node(&self, id: NodeId) -> Option<&TaskNode> {
        self.nodes.get(&id)
    }

    pub fn nodes(&self) -> impl Iterator<Item = &TaskNode> {
        self.nodes.values()
    }

    /// The nodes `id` waits for.
    pub fn depends_on(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        self.deps.get(&id).into_iter().flatten().copied()
    }

    /// The nodes that can start: pending or ready, with every dependency done, oldest first.
    pub fn ready(&self) -> Vec<&TaskNode> {
        self.nodes
            .values()
            .filter(|node| matches!(node.state, NodeState::Pending | NodeState::Ready))
            .filter(|node| {
                self.deps.get(&node.id).is_none_or(|deps| {
                    deps.iter().all(|dep| {
                        self.nodes
                            .get(dep)
                            .is_some_and(|d| d.state == NodeState::Done)
                    })
                })
            })
            .collect()
    }

    /// The nodes a cut left running: the engine resumes or parks them at start.
    pub fn running(&self) -> Vec<&TaskNode> {
        self.nodes
            .values()
            .filter(|node| node.state == NodeState::Running)
            .collect()
    }

    /// Starts a node on `session_id`, in the worktree and on the branch given.
    pub fn start(
        &mut self,
        id: NodeId,
        session_id: &str,
        worktree: Option<&str>,
        branch: Option<&str>,
    ) -> Result<(), Error> {
        self.change(id, |node| {
            node.state = NodeState::Running;
            node.attempt += 1;
            node.session_id = Some(session_id.to_string());
            if worktree.is_some() {
                node.worktree = worktree.map(str::to_string);
            }
            if branch.is_some() {
                node.branch = branch.map(str::to_string);
            }
        })
    }

    /// Ends a node: done, or failed, and files the run.
    pub fn finish(&mut self, id: NodeId, success: bool, run: TaskRun) -> Result<(), Error> {
        self.conn.execute(
            "INSERT INTO task_runs (node_id, session_id, issue, cost_micro_usd, proofs, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                id.0,
                run.session_id,
                run.issue,
                run.cost_micro_usd,
                serde_json::to_string(&run.proofs).expect("proofs are plain strings"),
                now_ms()
            ],
        )?;
        self.change(id, |node| {
            node.state = if success {
                NodeState::Done
            } else {
                NodeState::Failed
            };
        })
    }

    /// Sets a node aside, without ending it.
    pub fn park(&mut self, id: NodeId) -> Result<(), Error> {
        self.change(id, |node| node.state = NodeState::Parked)
    }

    /// A node that waits for a person's decision.
    pub fn wait_for_decision(&mut self, id: NodeId) -> Result<(), Error> {
        self.change(id, |node| node.state = NodeState::WaitingDecision)
    }

    /// Puts a node back in line, to start again.
    pub fn requeue(&mut self, id: NodeId) -> Result<(), Error> {
        self.change(id, |node| node.state = NodeState::Ready)
    }

    /// The runs of a node, oldest first.
    pub fn runs(&self, id: NodeId) -> Result<Vec<TaskRun>, Error> {
        let mut statement = self.conn.prepare_cached(
            "SELECT session_id, issue, cost_micro_usd, proofs FROM task_runs
             WHERE node_id = ?1 ORDER BY seq",
        )?;
        let rows = statement.query_map([id.0], |row| {
            Ok(TaskRun {
                node: id,
                session_id: row.get(0)?,
                issue: row.get(1)?,
                cost_micro_usd: row.get(2)?,
                proofs: serde_json::from_str(&row.get::<_, String>(3)?).unwrap_or_default(),
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Stores the card of a node: its only task instruction. A later card replaces the earlier.
    pub fn set_card(&mut self, id: NodeId, card: &str) -> Result<(), Error> {
        self.conn.execute(
            "INSERT INTO task_cards (node_id, card, created_at) VALUES (?1, ?2, ?3)",
            params![id.0, card, now_ms()],
        )?;
        Ok(())
    }

    /// The last card stored for a node.
    pub fn card(&self, id: NodeId) -> Result<Option<String>, Error> {
        let mut statement = self.conn.prepare_cached(
            "SELECT card FROM task_cards WHERE node_id = ?1 ORDER BY seq DESC LIMIT 1",
        )?;
        let mut rows = statement.query_map([id.0], |row| row.get(0))?;
        Ok(rows.next().transpose()?)
    }

    /// What the runs of a node cost so far, in millionths of a dollar; runs without a figure
    /// count for nothing.
    pub fn cost_micro_usd(&self, id: NodeId) -> Result<i64, Error> {
        Ok(self.conn.query_row(
            "SELECT COALESCE(SUM(cost_micro_usd), 0) FROM task_runs WHERE node_id = ?1",
            [id.0],
            |row| row.get(0),
        )?)
    }

    /// Writes the node as `edit` leaves it, then keeps it in the projection.
    fn change(&mut self, id: NodeId, edit: impl FnOnce(&mut TaskNode)) -> Result<(), Error> {
        let Some(mut node) = self.nodes.get(&id).cloned() else {
            return Ok(());
        };
        edit(&mut node);
        self.conn.execute(
            "INSERT INTO task_node_events
                 (node_id, kind, title, ticket, state, attempt, worktree, branch, session_id, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                id.0,
                node.kind.name(),
                node.title,
                node.ticket,
                node.state.name(),
                node.attempt,
                node.worktree,
                node.branch,
                node.session_id,
                now_ms()
            ],
        )?;
        self.nodes.insert(id, node);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(title: &str, depends_on: Vec<NodeId>) -> NewNode {
        NewNode {
            kind: NodeKind::Pr,
            title: title.into(),
            ticket: None,
            depends_on,
            worktree: None,
            branch: None,
        }
    }

    #[test]
    fn a_running_node_is_found_again_after_a_cut() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal.db");
        let (first, second) = {
            let mut graph = TaskGraph::open(&path).unwrap();
            let first = graph.add(node("a", vec![])).unwrap();
            let second = graph.add(node("b", vec![first])).unwrap();
            assert_eq!(graph.ready().len(), 1);
            graph.start(first, "s1", Some("/w"), Some("b1")).unwrap();
            (first, second)
        };
        let mut graph = TaskGraph::open(&path).unwrap();
        assert_eq!(graph.running()[0].id, first);
        assert_eq!(graph.node(first).unwrap().attempt, 1);
        assert!(graph.ready().is_empty());
        let run = TaskRun {
            node: first,
            session_id: "s1".into(),
            issue: "merged".into(),
            cost_micro_usd: Some(5),
            proofs: vec!["cargo test".into()],
        };
        graph.finish(first, true, run.clone()).unwrap();
        assert_eq!(graph.ready()[0].id, second);
        assert_eq!(graph.runs(first).unwrap(), vec![run]);
    }
}
