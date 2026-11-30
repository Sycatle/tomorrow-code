//! The one thread that writes the journal (ADR 0003). Sessions send it their rows through a
//! bounded channel and wait for the commit; it takes what has queued up meanwhile and commits it in
//! one transaction, so that many sessions cost one fsync-free WAL commit rather than one each.

use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use futures::future::BoxFuture;
use rusqlite::{Connection, params};
use tmrw_core::SessionId;
use tmrw_provider::{AccountSwitch, Message, Role};
use tokio::sync::{mpsc, oneshot};

use crate::{Error, connect, now_ms};

/// Rows waiting for the thread; a session that finds it full waits for room.
const CAPACITY: usize = 1024;
/// Rows of one transaction at most.
const MAX_BATCH: usize = 512;

/// Clones share the thread, which ends once the last one is dropped and the queue is written.
#[derive(Clone)]
pub struct Writer {
    tx: mpsc::Sender<Pending>,
    /// Why the thread stopped writing, until the host takes it.
    error: Arc<Mutex<Option<String>>>,
}

struct Pending {
    op: Op,
    /// Sent once the row is committed, or dropped by a thread that stopped writing.
    done: oneshot::Sender<()>,
}

enum Op {
    Child {
        id: String,
        parent: String,
    },
    Message {
        session: String,
        role: &'static str,
        content: String,
    },
    Switch {
        session: String,
        switch: AccountSwitch,
    },
}

impl Writer {
    /// Opens the journal at `path` and starts its thread.
    pub fn start(path: impl AsRef<Path>) -> Result<Self, Error> {
        let mut conn = connect(path.as_ref())?;
        let (tx, mut rx) = mpsc::channel::<Pending>(CAPACITY);
        let error = Arc::new(Mutex::new(None));
        let failed = error.clone();
        std::thread::Builder::new()
            .name("tmrw-journal".into())
            .spawn(move || {
                let mut stopped = false;
                while let Some(first) = rx.blocking_recv() {
                    let mut batch = vec![first];
                    while batch.len() < MAX_BATCH {
                        match rx.try_recv() {
                            Ok(next) => batch.push(next),
                            Err(_) => break,
                        }
                    }
                    if !stopped && let Err(err) = commit(&mut conn, &batch) {
                        stopped = true;
                        *failed.lock().unwrap_or_else(PoisonError::into_inner) =
                            Some(err.to_string());
                    }
                    for pending in batch {
                        let _ = pending.done.send(());
                    }
                }
            })?;
        Ok(Self { tx, error })
    }

    /// Why the journal stopped recording, once. Nothing is written after the first failure.
    pub fn take_error(&self) -> Option<String> {
        self.error
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    fn send(&self, op: Op) -> BoxFuture<'static, ()> {
        let tx = self.tx.clone();
        Box::pin(async move {
            let (done, committed) = oneshot::channel();
            if tx.send(Pending { op, done }).await.is_ok() {
                let _ = committed.await;
            }
        })
    }

    fn fail(&self, error: Error) -> BoxFuture<'static, ()> {
        let mut slot = self.error.lock().unwrap_or_else(PoisonError::into_inner);
        slot.get_or_insert_with(|| error.to_string());
        Box::pin(async {})
    }
}

fn commit(conn: &mut Connection, batch: &[Pending]) -> Result<(), Error> {
    let tx = conn.transaction()?;
    for pending in batch {
        match &pending.op {
            // The child lives in the directory of its parent.
            Op::Child { id, parent } => {
                tx.prepare_cached(
                    "INSERT OR IGNORE INTO sessions (id, cwd, created_at, parent_id)
                     SELECT ?1, cwd, ?2, id FROM sessions WHERE id = ?3",
                )?
                .execute(params![id, now_ms(), parent])?;
            }
            Op::Message {
                session,
                role,
                content,
            } => {
                tx.prepare_cached(
                    "INSERT INTO messages (session_id, role, content, created_at)
                     VALUES (?1, ?2, ?3, ?4)",
                )?
                .execute(params![session, role, content, now_ms()])?;
            }
            Op::Switch { session, switch } => {
                tx.prepare_cached(
                    "INSERT INTO account_switches
                     (session_id, provider, from_account, to_account, reason, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                )?
                .execute(params![
                    session,
                    switch.provider,
                    switch.from,
                    switch.to,
                    switch.reason,
                    now_ms()
                ])?;
            }
        }
    }
    tx.commit()?;
    Ok(())
}

impl tmrw_core::Journal for Writer {
    fn append(&self, session: &SessionId, message: &Message) -> BoxFuture<'static, ()> {
        // Serialized on the session's task: the thread only inserts.
        let content = match serde_json::to_string(&message.content) {
            Ok(content) => content,
            Err(error) => return self.fail(error.into()),
        };
        self.send(Op::Message {
            session: session.0.clone(),
            role: match message.role {
                Role::User => "user",
                Role::Assistant => "assistant",
            },
            content,
        })
    }

    fn open_child(&self, session: &SessionId, parent: &SessionId) -> BoxFuture<'static, ()> {
        self.send(Op::Child {
            id: session.0.clone(),
            parent: parent.0.clone(),
        })
    }

    fn account_switch(
        &self,
        session: &SessionId,
        switch: &AccountSwitch,
    ) -> BoxFuture<'static, ()> {
        self.send(Op::Switch {
            session: session.0.clone(),
            switch: switch.clone(),
        })
    }
}
