//! The one thread that writes the journal (ADR 0003). Sessions send it their rows through a
//! bounded channel and wait for the commit; it takes what has queued up meanwhile and commits it in
//! one transaction, so that many sessions cost one fsync-free WAL commit rather than one each.

use std::cell::Cell;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use futures::future::BoxFuture;
use rusqlite::{Connection, TransactionBehavior, params};
use tmrw_core::{
    CellTally, ContextEdit, ContextParts, Decision, InboxEntry, InboxPage, InboxStore,
    JournaledEdit, JournaledMessage, RouteDecision, SecurityEvent, SessionId, StepOutcome, Stuck,
    SubagentEnd, chapter_text,
};
use tmrw_provider::{AccountSwitch, CacheTurn, SharedMessage, Usage};
use tokio::sync::{mpsc, oneshot};

use crate::inbox::insert_inbox;
use crate::route::{insert_memory_write, insert_route_decision, insert_step_outcome};
use crate::stagnation::insert_stagnation;
use crate::work::{insert_plugin_usage, insert_turn_usage};
use crate::{
    Error, Journal, connect, edit_json, insert_cache_turn, insert_decision, insert_permission_mode,
    insert_prompt_version, insert_security, insert_subagent_end, now_ms, role_name,
};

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
    /// The file of the journal, which the reads of a full output open on their own connection.
    path: Arc<Path>,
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
    Output {
        session: String,
        content: String,
        /// Sent the number of the row once it is committed; dropped if it never is.
        reply: Cell<Option<oneshot::Sender<u64>>>,
    },
    TurnUsage {
        session: String,
        model: String,
        usage: Usage,
        parts: ContextParts,
    },
    PluginUsage {
        session: String,
        plugins: Vec<tmrw_core::PluginTokens>,
    },
    CacheTurn {
        session: String,
        turn: CacheTurn,
    },
    PromptVersion {
        session: String,
        version: String,
    },
    Decision {
        session: String,
        decision: Decision,
        /// Sent the number of the row once it is committed; dropped if it never is.
        reply: Cell<Option<oneshot::Sender<u64>>>,
    },
    Security {
        session: String,
        event: SecurityEvent,
    },
    Stagnation {
        session: String,
        stuck: Stuck,
    },
    SubagentEnd {
        session: String,
        end: SubagentEnd,
    },
    PermissionMode {
        session: String,
        mode: String,
    },
    Inbox {
        entry: Box<InboxEntry>,
    },
    StepOutcome {
        session: String,
        outcome: StepOutcome,
    },
    MemoryWritten {
        session: String,
        file: String,
        motif: String,
    },
    RouteDecision {
        session: String,
        decision: RouteDecision,
        /// Sent the number of the row once it is committed; dropped if it never is.
        reply: Cell<Option<oneshot::Sender<u64>>>,
    },
    /// Writes nothing: resolves once what is queued before it is committed.
    Barrier,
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
        Ok(Self {
            tx,
            error,
            path: path.as_ref().into(),
        })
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
    // Immediate: the write lock is taken first, under the busy timeout. A deferred transaction
    // whose first statement reads (`INSERT … SELECT`) gets `SQLITE_BUSY` at once when another
    // connection wrote since its snapshot.
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // The numbers of the outputs, sent once the transaction holds: a row that is not committed
    // has no reference.
    let mut numbered = Vec::new();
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
                     VALUES (?1, (SELECT COUNT(*) FROM messages WHERE session_id = ?1) + ?4,
                             ?2, ?3)",
                )?
                .execute(params![
                    session,
                    edit_json(edit),
                    now_ms(),
                    crate::inherited(&tx, session)?
                ])?;
            }
            Op::Output {
                session,
                content,
                reply,
            } => {
                tx.prepare_cached(
                    "INSERT INTO tool_outputs (session_id, content, created_at)
                     VALUES (?1, ?2, ?3)",
                )?
                .execute(params![session, content, now_ms()])?;
                if let Some(reply) = reply.take() {
                    numbered.push((reply, u64::try_from(tx.last_insert_rowid()).unwrap_or(0)));
                }
            }
            Op::TurnUsage {
                session,
                model,
                usage,
                parts,
            } => insert_turn_usage(&tx, session, model, usage, parts)?,
            Op::PluginUsage { session, plugins } => insert_plugin_usage(&tx, session, plugins)?,
            Op::CacheTurn { session, turn } => insert_cache_turn(&tx, session, turn)?,
            Op::PromptVersion { session, version } => {
                insert_prompt_version(&tx, session, version)?;
            }
            Op::Decision {
                session,
                decision,
                reply,
            } => {
                insert_decision(&tx, session, decision)?;
                if let Some(reply) = reply.take() {
                    numbered.push((reply, u64::try_from(tx.last_insert_rowid()).unwrap_or(0)));
                }
            }
            Op::Security { session, event } => insert_security(&tx, session, event)?,
            Op::Stagnation { session, stuck } => insert_stagnation(&tx, session, stuck)?,
            Op::SubagentEnd { session, end } => insert_subagent_end(&tx, session, end)?,
            // Counted at commit, as an edit is.
            Op::PermissionMode { session, mode } => insert_permission_mode(&tx, session, mode)?,
            Op::Inbox { entry } => insert_inbox(&tx, entry)?,
            // Counted at commit, as an edit is.
            Op::StepOutcome { session, outcome } => insert_step_outcome(&tx, session, outcome)?,
            Op::MemoryWritten {
                session,
                file,
                motif,
            } => insert_memory_write(&tx, session, file, motif)?,
            Op::RouteDecision {
                session,
                decision,
                reply,
            } => {
                insert_route_decision(&tx, session, decision)?;
                if let Some(reply) = reply.take() {
                    numbered.push((reply, u64::try_from(tx.last_insert_rowid()).unwrap_or(0)));
                }
            }
            Op::Barrier => {}
        }
    }
    tx.commit()?;
    for (reply, number) in numbered {
        let _ = reply.send(number);
    }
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

    fn subagent_end(&self, session: &SessionId, end: &SubagentEnd) -> BoxFuture<'static, ()> {
        self.send(Op::SubagentEnd {
            session: session.0.clone(),
            end: end.clone(),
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

    fn store_output(
        &self,
        session: &SessionId,
        content: String,
    ) -> BoxFuture<'static, Option<u64>> {
        let (reply, number) = oneshot::channel();
        let committed = self.send(Op::Output {
            session: session.0.clone(),
            content,
            reply: Cell::new(Some(reply)),
        });
        Box::pin(async move {
            committed.await;
            number.await.ok()
        })
    }

    /// Read on a connection of its own, off the thread that writes: what a session reads back is
    /// committed already, since it holds the number the commit gave.
    fn read_output(
        &self,
        session: &SessionId,
        id: u64,
    ) -> BoxFuture<'static, Result<Option<String>, String>> {
        let (reply, read) = oneshot::channel();
        let (path, session) = (self.path.clone(), session.0.clone());
        let spawned = std::thread::Builder::new()
            .name("tmrw-journal-read".into())
            .spawn(move || {
                let read = Journal::open(&path)
                    .and_then(|journal| journal.output(&session, id))
                    .map_err(|err| err.to_string());
                let _ = reply.send(read);
            });
        Box::pin(async move {
            spawned.map_err(|err| err.to_string())?;
            read.await
                .map_err(|_| "the journal did not answer".to_owned())?
        })
    }

    /// Read like an output, on a connection of its own: the subagent it resumes ended, so every
    /// row it holds is committed.
    fn read_history(
        &self,
        session: &SessionId,
    ) -> BoxFuture<'static, Result<Option<(Vec<JournaledMessage>, Vec<JournaledEdit>)>, String>>
    {
        let (reply, read) = oneshot::channel();
        let (path, session) = (self.path.clone(), session.0.clone());
        let spawned = std::thread::Builder::new()
            .name("tmrw-journal-read".into())
            .spawn(move || {
                let read = Journal::open(&path)
                    .and_then(|journal| {
                        let messages = journal.messages(&session)?;
                        let edits = journal.context_edits(&session)?;
                        Ok((!messages.is_empty()).then_some((messages, edits)))
                    })
                    .map_err(|err| err.to_string());
                let _ = reply.send(read);
            });
        Box::pin(async move {
            spawned.map_err(|err| err.to_string())?;
            read.await
                .map_err(|_| "the journal did not answer".to_owned())?
        })
    }

    /// Read like an output, on a connection of its own: the chapter that a summary names ended
    /// before it, so every row it holds is committed.
    fn read_chapter(
        &self,
        session: &SessionId,
        n: u32,
    ) -> BoxFuture<'static, Result<Option<String>, String>> {
        let (reply, read) = oneshot::channel();
        let (path, session) = (self.path.clone(), session.0.clone());
        let spawned = std::thread::Builder::new()
            .name("tmrw-journal-read".into())
            .spawn(move || {
                let read = Journal::open(&path)
                    .map_err(|err| err.to_string())
                    .and_then(|journal| {
                        let messages = journal.messages(&session).map_err(|err| err.to_string())?;
                        let edits = journal
                            .context_edits(&session)
                            .map_err(|err| err.to_string())?;
                        chapter_text(&messages, &edits, n)
                    });
                let _ = reply.send(read);
            });
        Box::pin(async move {
            spawned.map_err(|err| err.to_string())?;
            read.await
                .map_err(|_| "the journal did not answer".to_owned())?
        })
    }

    fn turn_usage(
        &self,
        session: &SessionId,
        model: &str,
        usage: &Usage,
        parts: &ContextParts,
    ) -> BoxFuture<'static, ()> {
        self.send(Op::TurnUsage {
            session: session.0.clone(),
            model: model.to_owned(),
            usage: *usage,
            parts: *parts,
        })
    }

    fn plugin_usage(
        &self,
        session: &SessionId,
        plugins: &[tmrw_core::PluginTokens],
    ) -> BoxFuture<'static, ()> {
        if plugins.is_empty() {
            return Box::pin(async {});
        }
        self.send(Op::PluginUsage {
            session: session.0.clone(),
            plugins: plugins.to_vec(),
        })
    }

    fn cache_turn(&self, session: &SessionId, turn: &CacheTurn) -> BoxFuture<'static, ()> {
        self.send(Op::CacheTurn {
            session: session.0.clone(),
            turn: *turn,
        })
    }

    fn prompt_version(&self, session: &SessionId, version: &str) -> BoxFuture<'static, ()> {
        self.send(Op::PromptVersion {
            session: session.0.clone(),
            version: version.to_owned(),
        })
    }

    fn decision(
        &self,
        session: &SessionId,
        decision: &Decision,
    ) -> BoxFuture<'static, Option<u64>> {
        let (reply, number) = oneshot::channel();
        let committed = self.send(Op::Decision {
            session: session.0.clone(),
            decision: decision.clone(),
            reply: Cell::new(Some(reply)),
        });
        Box::pin(async move {
            committed.await;
            number.await.ok()
        })
    }

    fn step_outcome(&self, session: &SessionId, outcome: &StepOutcome) -> BoxFuture<'static, ()> {
        self.send(Op::StepOutcome {
            session: session.0.clone(),
            outcome: outcome.clone(),
        })
    }

    fn memory_written(
        &self,
        session: &SessionId,
        file: &str,
        motif: &str,
    ) -> BoxFuture<'static, ()> {
        self.send(Op::MemoryWritten {
            session: session.0.clone(),
            file: file.to_owned(),
            motif: motif.to_owned(),
        })
    }

    fn route_decision(
        &self,
        session: &SessionId,
        decision: &RouteDecision,
    ) -> BoxFuture<'static, Option<u64>> {
        let (reply, number) = oneshot::channel();
        let committed = self.send(Op::RouteDecision {
            session: session.0.clone(),
            decision: decision.clone(),
            reply: Cell::new(Some(reply)),
        });
        Box::pin(async move {
            committed.await;
            number.await.ok()
        })
    }

    fn route_cells(&self) -> BoxFuture<'static, Vec<CellTally>> {
        let (reply, read) = oneshot::channel();
        let path = self.path.clone();
        let spawned = std::thread::Builder::new()
            .name("tmrw-journal-read".into())
            .spawn(move || {
                let cells = Journal::open(&path)
                    .and_then(|journal| journal.route_cells())
                    .unwrap_or_default();
                let _ = reply.send(cells);
            });
        Box::pin(async move {
            if spawned.is_err() {
                return Vec::new();
            }
            read.await.unwrap_or_default()
        })
    }

    fn stagnation(&self, session: &SessionId, stuck: &Stuck) -> BoxFuture<'static, ()> {
        self.send(Op::Stagnation {
            session: session.0.clone(),
            stuck: stuck.clone(),
        })
    }

    fn security(&self, session: &SessionId, event: &SecurityEvent) -> BoxFuture<'static, ()> {
        self.send(Op::Security {
            session: session.0.clone(),
            event: event.clone(),
        })
    }

    fn permission_mode(&self, session: &SessionId, mode: &str) -> BoxFuture<'static, ()> {
        self.send(Op::PermissionMode {
            session: session.0.clone(),
            mode: mode.to_owned(),
        })
    }

    fn flush(&self) -> BoxFuture<'static, ()> {
        self.send(Op::Barrier)
    }
}

impl Writer {
    /// Runs `read` on a connection of its own, off the thread that writes: it sees what is
    /// committed.
    fn read<T: Send + 'static>(
        &self,
        read: impl FnOnce(&Journal) -> Result<T, Error> + Send + 'static,
    ) -> BoxFuture<'static, Result<T, String>> {
        let (reply, answer) = oneshot::channel();
        let path = self.path.clone();
        let spawned = std::thread::Builder::new()
            .name("tmrw-journal-read".into())
            .spawn(move || {
                let read = Journal::open(&path)
                    .and_then(|journal| read(&journal))
                    .map_err(|err| err.to_string());
                let _ = reply.send(read);
            });
        Box::pin(async move {
            spawned.map_err(|err| err.to_string())?;
            answer
                .await
                .map_err(|_| "the journal did not answer".to_owned())?
        })
    }

    /// Whether the thread stopped writing, without taking the reason the host reports.
    fn stopped(&self) -> bool {
        self.error
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some()
    }
}

/// The versions go through the thread that writes; the reads open their own connection.
impl InboxStore for Writer {
    fn record(&self, entry: &InboxEntry) -> BoxFuture<'static, Result<(), String>> {
        let committed = self.send(Op::Inbox {
            entry: Box::new(entry.clone()),
        });
        let writer = self.clone();
        Box::pin(async move {
            committed.await;
            match writer.stopped() {
                true => Err("the journal stopped writing".to_owned()),
                false => Ok(()),
            }
        })
    }

    fn entry(&self, id: &str) -> BoxFuture<'static, Result<Option<InboxEntry>, String>> {
        let id = id.to_owned();
        self.read(move |journal| journal.inbox_entry(&id))
    }

    fn pending(&self, after: u64, limit: usize) -> BoxFuture<'static, Result<InboxPage, String>> {
        self.read(move |journal| journal.inbox_pending(after, limit))
    }

    fn pending_of(
        &self,
        session: &SessionId,
    ) -> BoxFuture<'static, Result<Vec<InboxEntry>, String>> {
        let session = session.0.clone();
        self.read(move |journal| journal.inbox_pending_of(&session))
    }

    fn due(&self, now: i64, limit: usize) -> BoxFuture<'static, Result<Vec<InboxEntry>, String>> {
        self.read(move |journal| journal.inbox_due(now, limit))
    }
}
