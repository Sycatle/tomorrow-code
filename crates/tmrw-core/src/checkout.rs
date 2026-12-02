//! Where the working copy of a session stands: its worktree, its branch and what changed, as the
//! host reads it from git. The session tells it when it opens and after each turn, so the screen
//! never asks git itself.

use std::sync::Arc;

use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::{Event, SessionId};

/// The working copy of a session, at one moment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checkout {
    worktree: String,
    branch: Option<String>,
    ahead: u32,
    changed: u32,
}

impl Checkout {
    /// The worktree named after its folder, on `branch` (`None` when detached), `ahead` commits
    /// in front of its upstream, with `changed` files changed or untracked (in that order).
    pub fn new(worktree: String, branch: Option<String>, ahead: u32, changed: u32) -> Self {
        Self {
            worktree,
            branch,
            ahead,
            changed,
        }
    }

    /// The name of the folder of the worktree.
    pub fn worktree(&self) -> &str {
        &self.worktree
    }

    /// The branch; `None` when the head is detached.
    pub fn branch(&self) -> Option<&str> {
        self.branch.as_deref()
    }

    /// The commits in front of the upstream.
    pub fn ahead(&self) -> u32 {
        self.ahead
    }

    /// The files changed or untracked.
    pub fn changed(&self) -> u32 {
        self.changed
    }
}

/// What reads the working copy of the sessions: git, on the host.
pub trait Repository: Send + Sync {
    /// Where the working copy stands now; `None` out of a repository.
    fn checkout(&self) -> BoxFuture<'static, Option<Checkout>>;
}

/// Tells the host of one session where its working copy stands, away from the loop of the
/// session: reading git never holds a prompt back.
pub(crate) struct CheckoutWatch {
    repository: Arc<dyn Repository>,
    session: SessionId,
    events: mpsc::Sender<Event>,
}

impl CheckoutWatch {
    pub(crate) fn new(
        repository: Arc<dyn Repository>,
        session: SessionId,
        events: mpsc::Sender<Event>,
    ) -> Self {
        Self {
            repository,
            session,
            events,
        }
    }

    /// Reads the working copy and tells it with [`Event::Checkout`]. Two refreshes close together
    /// may be told out of order: each read is a moment of the working copy, not a history.
    pub(crate) fn refresh(&self) {
        let read = self.repository.checkout();
        let session_id = self.session.clone();
        let events = self.events.clone();
        tokio::spawn(async move {
            if let Some(checkout) = read.await {
                // Nobody listens any more: the session ends on its own.
                let _ = events
                    .send(Event::Checkout {
                        session_id,
                        checkout,
                    })
                    .await;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixed;

    impl Repository for Fixed {
        fn checkout(&self) -> BoxFuture<'static, Option<Checkout>> {
            Box::pin(async { Some(Checkout::new("slot-1".into(), Some("main".into()), 2, 3)) })
        }
    }

    #[tokio::test]
    async fn a_refresh_tells_the_checkout_of_the_session() {
        let (events, mut received) = mpsc::channel(4);
        let watch = CheckoutWatch::new(Arc::new(Fixed), SessionId("s".into()), events);

        watch.refresh();

        assert_eq!(
            received.recv().await,
            Some(Event::Checkout {
                session_id: SessionId("s".into()),
                checkout: Checkout::new("slot-1".into(), Some("main".into()), 2, 3),
            })
        );
    }
}
