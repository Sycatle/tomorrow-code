//! The one thread that writes the journal (ADR 0003). Sessions send it their rows through a
//! bounded channel and wait for the commit; it takes what has queued up meanwhile and commits it in
//! one transaction, so that many sessions cost one fsync-free WAL commit rather than one each.

use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use futures::future::BoxFuture;
use rusqlite::{Connection, params};
use tmrw_core::{ContextEdit, SessionId};
use tmrw_provider::{AccountSwitch, SharedMessage};
use tokio::sync::{mpsc, oneshot};

use crate::{Error, connect, edit_json, now_ms, role_name};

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
        message: SharedMessage,
    },
    Switch {
        session: String,
        switch: AccountSwitch,
    },
    Edit {
        session: String,
        edit: ContextEdit,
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

    /// Queues `op` now, and returns what resolves once it is committed. A session cancelled
    /// while it waits for the commit (an interrupt drops its turn) has queued the row all the
    /// same, so that what it already did to its conversation is in the journal. Only a full queue
    /// leaves the queuing to the returned future.
    fn send(&self, op: Op) -> BoxFuture<'static, ()> {
        let (done, committed) = oneshot::channel();
        match self.tx.try_send(Pending { op, done }) {
            Ok(()) => Box::pin(async move {
                let _ = committed.await;
            }),
            Err(mpsc::error::TrySendError::Full(pending)) => {
                let tx = self.tx.clone();
                Box::pin(async move {
                    if tx.send(pending).await.is_ok() {
                        let _ = committed.await;
                    }
                })
            }
            Err(mpsc::error::TrySendError::Closed(_)) => Box::pin(async {}),
        }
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
            Op::Message { session, message } => {
                tx.prepare_cached(
                    "INSERT INTO messages (session_id, role, content, created_at)
                     VALUES (?1, ?2, ?3, ?4)",
                )?
                .execute(params![
                    session,
                    role_name(message.role()),
                    message.content_json(),
                    now_ms()
                ])?;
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
            // The count is taken at commit, in the order of the queue: the messages sent before
            // the edit are in, the ones after are not.
            Op::Edit { session, edit } => {
                tx.prepare_cached(
                    "INSERT INTO context_edits (session_id, after_messages, edit, created_at)
                     VALUES (?1, (SELECT COUNT(*) FROM messages WHERE session_id = ?1), ?2, ?3)",
                )?
                .execute(params![session, edit_json(edit), now_ms()])?;
            }
        }
    }
    tx.commit()?;
    Ok(())
}

impl tmrw_core::Journal for Writer {
    fn append(&self, session: &SessionId, message: &SharedMessage) -> BoxFuture<'static, ()> {
        // The message is serialized already: the thread inserts the bytes it shares.
        self.send(Op::Message {
            session: session.0.clone(),
            message: message.clone(),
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

    fn edit(&self, session: &SessionId, edit: &ContextEdit) -> BoxFuture<'static, ()> {
        self.send(Op::Edit {
            session: session.0.clone(),
            edit: edit.clone(),
        })
    }
}
