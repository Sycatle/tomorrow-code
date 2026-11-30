use std::collections::VecDeque;
use std::sync::Mutex;

use crate::Blocked;

/// The most refusals kept: the oldest go first. A session that tries a host in a loop would
/// otherwise grow the log without end.
const CAPACITY: usize = 1024;

/// A point in the log: [`BlockedLog::since`] returns what came after it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Mark(usize);

#[derive(Default)]
struct Entries {
    /// How many refusals were dropped to stay within the capacity.
    dropped: usize,
    kept: VecDeque<Blocked>,
}

/// The connections the proxy refused, for the whole session.
#[derive(Default)]
pub(crate) struct BlockedLog(Mutex<Entries>);

impl BlockedLog {
    pub fn record(&self, blocked: Blocked) {
        let mut entries = self.0.lock().expect("the lock is never poisoned");
        entries.kept.push_back(blocked);
        if entries.kept.len() > CAPACITY {
            entries.kept.pop_front();
            entries.dropped += 1;
        }
    }

    /// The end of the log as it is now.
    pub fn mark(&self) -> Mark {
        let entries = self.0.lock().expect("the lock is never poisoned");
        Mark(entries.dropped + entries.kept.len())
    }

    /// The hosts refused since `mark`, each once.
    pub fn since(&self, mark: Mark) -> Vec<Blocked> {
        let entries = self.0.lock().expect("the lock is never poisoned");
        let skip = mark.0.saturating_sub(entries.dropped);
        let mut seen = Vec::<Blocked>::new();
        for entry in entries.kept.iter().skip(skip) {
            if !seen
                .iter()
                .any(|known| known.host == entry.host && known.port == entry.port)
            {
                seen.push(entry.clone());
            }
        }
        seen
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blocked(host: &str, port: u16) -> Blocked {
        Blocked {
            host: host.into(),
            port,
            reason: "no".into(),
        }
    }

    #[test]
    fn a_mark_returns_what_was_refused_after_it_once_per_host() {
        let log = BlockedLog::default();
        log.record(blocked("a.org", 80));
        let mark = log.mark();
        assert!(log.since(mark).is_empty());
        log.record(blocked("b.org", 80));
        log.record(blocked("b.org", 80));
        log.record(blocked("b.org", 443));
        assert_eq!(
            log.since(mark),
            [blocked("b.org", 80), blocked("b.org", 443)]
        );
        assert_eq!(log.since(Mark::default()).len(), 3);
    }

    #[test]
    fn the_log_stays_within_its_capacity_and_marks_stay_valid() {
        let log = BlockedLog::default();
        let early = log.mark();
        for index in 0..CAPACITY + 10 {
            log.record(blocked("loop.org", index as u16));
        }
        let mark = log.mark();
        log.record(blocked("late.org", 1));
        assert_eq!(log.0.lock().unwrap().kept.len(), CAPACITY);
        assert_eq!(log.since(mark), [blocked("late.org", 1)]);
        assert_eq!(log.since(early).len(), CAPACITY);
    }
}
