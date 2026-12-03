//! The merge queue of `/batch`: the green pull requests of the units are merged one at a time
//! (squash, rebased on the up-to-date base, proofs replayed). A unit past the decision frontier
//! goes to the inbox instead. A conflict starts a resolution agent in a fresh context on the
//! unit's worktree, then proofs and reviewer; a failure sends the unit back to its supervisor.
//! Two units that change the same file are both told.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// A unit waiting to be merged: its graph node, its worktree and the files its diff touches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedUnit {
    pub node: i64,
    pub worktree: String,
    pub files: BTreeSet<String>,
}

/// What a rebase on the up-to-date base left behind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rebase {
    Clean,
    Conflict(Vec<String>),
}

/// What became of a unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Landing {
    Merged,
    /// Past the decision frontier: a decision goes to the inbox.
    Inbox,
    /// The resolution, the proofs or the reviewer failed: back to the supervisor.
    Returned(String),
}

/// The git, agent and inbox work the queue asks for; the daemon provides it.
#[allow(async_fn_in_trait)]
pub trait MergeHost {
    /// True when merging the unit stays inside the decision frontier.
    fn within_frontier(&self, unit: &QueuedUnit) -> bool;
    async fn rebase(&mut self, unit: &QueuedUnit) -> Rebase;
    /// Runs the resolution agent, in a fresh context, on the unit's worktree.
    async fn resolve(&mut self, unit: &QueuedUnit, conflicts: &[String]) -> bool;
    async fn proofs(&mut self, unit: &QueuedUnit) -> bool;
    async fn review(&mut self, unit: &QueuedUnit) -> bool;
    async fn squash_merge(&mut self, unit: &QueuedUnit) -> Result<(), String>;
    /// Tells a unit that `other` changes the same `files`.
    fn notify_overlap(&mut self, unit: i64, other: i64, files: &[String]);
}

/// The units waiting, merged one at a time in the order they turned green.
#[derive(Debug, Default)]
pub struct MergeQueue {
    waiting: VecDeque<QueuedUnit>,
}

impl MergeQueue {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.waiting.len()
    }

    pub fn is_empty(&self) -> bool {
        self.waiting.is_empty()
    }

    /// Queues a green unit; each waiting unit sharing files with it is told, and so is it.
    pub fn push(&mut self, unit: QueuedUnit, host: &mut impl MergeHost) {
        for other in &self.waiting {
            let shared: Vec<String> = unit.files.intersection(&other.files).cloned().collect();
            if !shared.is_empty() {
                host.notify_overlap(unit.node, other.node, &shared);
                host.notify_overlap(other.node, unit.node, &shared);
            }
        }
        self.waiting.push_back(unit);
    }

    /// Lands every waiting unit, one after the other, and tells what became of each.
    pub async fn drain(&mut self, host: &mut impl MergeHost) -> BTreeMap<i64, Landing> {
        let mut landed = BTreeMap::new();
        while let Some(unit) = self.waiting.pop_front() {
            let landing = Self::land(&unit, host).await;
            landed.insert(unit.node, landing);
        }
        landed
    }

    async fn land(unit: &QueuedUnit, host: &mut impl MergeHost) -> Landing {
        if !host.within_frontier(unit) {
            return Landing::Inbox;
        }
        if let Rebase::Conflict(files) = host.rebase(unit).await {
            if !host.resolve(unit, &files).await {
                return Landing::Returned("the conflict resolution failed".into());
            }
            if !host.review(unit).await {
                return Landing::Returned("the reviewer blocked the resolution".into());
            }
        }
        if !host.proofs(unit).await {
            return Landing::Returned("the proofs failed after the rebase".into());
        }
        match host.squash_merge(unit).await {
            Ok(()) => Landing::Merged,
            Err(error) => Landing::Returned(error),
        }
    }
}
