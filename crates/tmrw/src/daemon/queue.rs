//! The queue of sessions of the daemon: beyond the ceiling of agent places, a session waits here
//! in the order it will start, until a place frees (spec 2-web, § 3.7).

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

/// The places of agents when `maxConcurrent` sets none.
pub(super) const DEFAULT_CAP: usize = 8;

/// A session asked for while every place was taken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Queued {
    pub id: String,
    pub project: String,
    pub text: String,
    pub args: Vec<String>,
    /// When it was queued, in seconds since the epoch.
    pub at: u64,
}

/// Places a project or a group keeps for its own sessions, within the ceiling of the daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Share {
    places: usize,
    folders: Vec<PathBuf>,
}

impl Share {
    pub fn new(places: usize, folders: Vec<PathBuf>) -> Self {
        Self { places, folders }
    }

    /// How many sessions it holds at once.
    pub fn places(&self) -> usize {
        self.places
    }

    /// Whether one more session fits, the sessions running in `cwds`.
    pub fn has_room<'a>(&self, cwds: impl IntoIterator<Item = &'a Path>) -> bool {
        let taken = cwds
            .into_iter()
            .filter(|cwd| self.folders.iter().any(|folder| cwd.starts_with(folder)))
            .count();
        taken < self.places
    }
}

/// The sessions waiting for a place, first to start first.
pub(super) struct SessionQueue {
    cap: usize,
    waiting: Mutex<VecDeque<Queued>>,
}

impl SessionQueue {
    pub fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            waiting: Mutex::new(VecDeque::new()),
        }
    }

    fn waiting(&self) -> MutexGuard<'_, VecDeque<Queued>> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether a session may start now, `running` taking their places, with none ahead of it.
    pub fn has_room(&self, running: usize) -> bool {
        running < self.cap && self.waiting().is_empty()
    }

    pub fn push(&self, queued: Queued) {
        self.waiting().push_back(queued);
    }

    /// The first session waiting that `may` start, when `running` leaves a place.
    pub fn next(&self, running: usize, may: impl Fn(&Queued) -> bool) -> Option<Queued> {
        if running >= self.cap {
            return None;
        }
        let mut waiting = self.waiting();
        let index = waiting.iter().position(may)?;
        waiting.remove(index)
    }

    /// Takes session `id` out of the queue, to start it beyond the ceiling.
    pub fn take(&self, id: &str) -> Option<Queued> {
        let mut waiting = self.waiting();
        let index = waiting.iter().position(|queued| queued.id == id)?;
        waiting.remove(index)
    }

    /// Moves session `id` one place up; false when it is not queued.
    pub fn move_up(&self, id: &str) -> bool {
        let mut waiting = self.waiting();
        match waiting.iter().position(|queued| queued.id == id) {
            Some(index) => {
                if index > 0 {
                    waiting.swap(index, index - 1);
                }
                true
            }
            None => false,
        }
    }

    /// The sessions waiting, in the order they will start.
    pub fn list(&self) -> Vec<Queued> {
        self.waiting().iter().cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queued(id: &str) -> Queued {
        Queued {
            id: id.into(),
            project: "/p".into(),
            text: String::new(),
            args: Vec::new(),
            at: 0,
        }
    }

    #[test]
    fn sessions_wait_beyond_the_cap_and_start_in_their_order() {
        let queue = SessionQueue::new(2);
        assert!(queue.has_room(1));
        assert!(!queue.has_room(2));
        queue.push(queued("a"));
        queue.push(queued("b"));
        queue.push(queued("c"));
        assert!(!queue.has_room(0), "none jumps the queue");
        assert!(queue.move_up("c"));
        assert!(!queue.move_up("z"));
        let order: Vec<String> = queue.list().into_iter().map(|q| q.id).collect();
        assert_eq!(order, ["a", "c", "b"]);
        assert_eq!(queue.next(2, |_| true), None);
        assert_eq!(
            queue.next(1, |q| q.id != "a").map(|q| q.id).as_deref(),
            Some("c")
        );
        queue.push(queued("c"));
        assert_eq!(queue.next(1, |_| true).map(|q| q.id).as_deref(), Some("a"));
        assert_eq!(queue.take("b").map(|q| q.id).as_deref(), Some("b"));
        assert_eq!(queue.list().len(), 1);
    }

    #[test]
    fn a_share_counts_the_sessions_of_its_folders_only() {
        let share = Share::new(
            2,
            vec![PathBuf::from("/w/dev/a"), PathBuf::from("/w/dev/b")],
        );
        let one = [Path::new("/w/dev/a/src"), Path::new("/w/other")];
        assert!(share.has_room(one));
        let two = [Path::new("/w/dev/a"), Path::new("/w/dev/b")];
        assert!(!share.has_room(two));
    }
}
