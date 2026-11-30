//! Where the questions of a session wait for their answers.
//!
//! The session of the conversation owns one [`Desk`]. Its calls, and those of its subagents, ask
//! through it: the question leaves as an `Event::PermissionRequest` and the call resumes when
//! `Command::Permission` brings the answer back.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use futures::future::BoxFuture;
use tmrw_tools::{Answer, Approver, Question};
use tokio::sync::{mpsc, oneshot};

use crate::{Event, SessionId};

#[derive(Clone)]
pub(crate) struct Desk {
    shared: Arc<Shared>,
}

struct Shared {
    session: SessionId,
    events: mpsc::Sender<Event>,
    pending: Mutex<HashMap<String, oneshot::Sender<Answer>>>,
    next: AtomicU64,
}

impl Desk {
    pub(crate) fn new(session: SessionId, events: mpsc::Sender<Event>) -> Self {
        Self {
            shared: Arc::new(Shared {
                session,
                events,
                pending: Mutex::default(),
                next: AtomicU64::new(1),
            }),
        }
    }

    /// Gives `answer` to the call that waits for `id`. Nothing happens when none does.
    pub(crate) fn answer(&self, id: &str, answer: Answer) {
        let waiting = self.shared.pending().remove(id);
        if let Some(waiting) = waiting {
            // The call was cancelled meanwhile: nobody needs the answer.
            let _ = waiting.send(answer);
        }
    }
}

impl Shared {
    fn pending(&self) -> std::sync::MutexGuard<'_, HashMap<String, oneshot::Sender<Answer>>> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Forgets a question when its call is dropped, answered or not.
struct Waiting {
    shared: Arc<Shared>,
    id: String,
}

impl Drop for Waiting {
    fn drop(&mut self) {
        self.shared.pending().remove(&self.id);
    }
}

fn refused() -> Answer {
    Answer::Deny { instruction: None }
}

impl Approver for Desk {
    fn ask(&self, question: Question) -> BoxFuture<'static, Answer> {
        let shared = self.shared.clone();
        Box::pin(async move {
            let id = format!("perm-{}", shared.next.fetch_add(1, Ordering::Relaxed));
            let (answer, reply) = oneshot::channel();
            shared.pending().insert(id.clone(), answer);
            let _waiting = Waiting {
                shared: shared.clone(),
                id: id.clone(),
            };
            let request = Event::PermissionRequest {
                session_id: shared.session.clone(),
                id,
                question,
            };
            if shared.events.send(request).await.is_err() {
                return refused();
            }
            reply.await.unwrap_or_else(|_| refused())
        })
    }
}
