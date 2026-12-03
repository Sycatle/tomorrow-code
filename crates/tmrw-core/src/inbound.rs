//! The messages from other sessions that wait for the user's approval. The host that receives
//! one holds it here and shows it as [`crate::Event::InboundHeld`]; the client that shows the
//! dialog answers through [`InboundDesk::answer`], and the host that waits gets the outcome.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::oneshot;

/// What the user decided for a held message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InboundAnswer {
    Approve,
    /// Approve, and deliver what this sender writes to the session from now on.
    Always,
    Refuse,
}

/// What became of a held message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Approved,
    Refused,
    Expired,
}

#[derive(Debug, Default)]
struct Held {
    waiting: HashMap<String, (String, oneshot::Sender<InboundAnswer>)>,
    /// `(session, sender)` pairs the user chose to always deliver.
    always: HashSet<(String, String)>,
}

/// The held messages of a process, by id.
#[derive(Debug, Default)]
pub struct InboundDesk {
    held: Mutex<Held>,
    next: AtomicU64,
}

impl InboundDesk {
    /// Whether the user chose to always deliver `sender`'s messages to `session`.
    pub fn trusts(&self, session: &str, sender: &str) -> bool {
        self.lock()
            .always
            .contains(&(session.to_owned(), sender.to_owned()))
    }

    /// Holds a message of `sender` for `session`: its id, and what becomes of it within
    /// `expiry`.
    pub fn hold(
        &self,
        session: &str,
        sender: &str,
        expiry: Duration,
    ) -> (String, impl Future<Output = Outcome> + use<>) {
        let id = format!("inbound-{}", self.next.fetch_add(1, Ordering::Relaxed) + 1);
        let (reply, answer) = oneshot::channel();
        self.lock()
            .waiting
            .insert(id.clone(), (format!("{session}\n{sender}"), reply));
        let wait = async move {
            match tokio::time::timeout(expiry, answer).await {
                Ok(Ok(InboundAnswer::Approve | InboundAnswer::Always)) => Outcome::Approved,
                Ok(_) => Outcome::Refused,
                Err(_) => Outcome::Expired,
            }
        };
        (id, wait)
    }

    /// The user's answer to the held message `id`; one already settled is ignored.
    pub fn answer(&self, id: &str, answer: InboundAnswer) {
        let mut held = self.lock();
        let Some((key, reply)) = held.waiting.remove(id) else {
            return;
        };
        if answer == InboundAnswer::Always {
            if let Some((session, sender)) = key.split_once('\n') {
                held.always.insert((session.to_owned(), sender.to_owned()));
            }
        }
        let _ = reply.send(answer);
    }

    /// Forgets `id`: its time ran out.
    pub fn drop_held(&self, id: &str) {
        self.lock().waiting.remove(id);
    }

    fn lock(&self) -> MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
