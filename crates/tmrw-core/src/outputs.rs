//! The tool results of a session as the model gets them (ADR 0018): within their budget, or cut,
//! with the full output kept in the journal under a reference `Read` and `Grep` resolve.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use tmrw_context::{BYTES_PER_TOKEN, Bounded, ToolOutputBudget};
use tmrw_provider::ToolContent;
use tmrw_tools::{OutputArchive, OutputLimit, OutputShelf};

use crate::aside::Asides;
use crate::{Journal, SessionId};

/// Bounds the results of the tools of one session, and lets its tools read back what was cut.
pub(crate) struct ToolOutputs {
    session: SessionId,
    budget: Arc<ToolOutputBudget>,
    journal: Option<Arc<dyn Journal>>,
    /// What the tools read the outputs through; only a session with a journal keeps any.
    shelf: Option<OutputShelf>,
    /// What writes the summary of a result that was cut, when the budget asks for one.
    summaries: Option<Asides>,
    /// The results cut, and the bytes the cut took off them: tools of one turn may run at once.
    cuts: AtomicU64,
    cut_bytes: AtomicU64,
}

impl ToolOutputs {
    pub(crate) fn new(
        session: SessionId,
        budget: Arc<ToolOutputBudget>,
        journal: Option<Arc<dyn Journal>>,
        asides: Option<Asides>,
    ) -> Self {
        let shelf = journal.as_ref().map(|journal| {
            let archive = Arc::new(SessionArchive {
                session: session.clone(),
                journal: journal.clone(),
            });
            OutputShelf::new(archive, budget.limit_bytes("Read"))
        });
        Self {
            session,
            budget: budget.clone(),
            journal,
            shelf,
            summaries: asides.filter(|_| budget.summarizes()),
            cuts: AtomicU64::new(0),
            cut_bytes: AtomicU64::new(0),
        }
    }

    pub(crate) fn shelf(&self) -> Option<&OutputShelf> {
        self.shelf.as_ref()
    }

    /// The result of `tool` as the model gets it. Text over its budget is kept whole in the
    /// journal and replaced by a preview and the reference; what is shown is what the journal
    /// records as the message, so a resume replays the same bytes. Blocks (references to tools) are
    /// not text a tool prints and stay as they are.
    ///
    /// `bound` comes from [`OutputRoom::of`]: the budget, shrunk once the conversation is past
    /// its quality zone, where each token that enters is read at every turn that follows, or
    /// the room the context has left.
    ///
    /// A call that asked for a large result knowingly ([`OutputLimit::Context`]) is bounded by
    /// the room the context has left instead.
    pub(crate) async fn bound(
        &self,
        tool: &str,
        content: ToolContent,
        bound: Bound,
    ) -> ToolContent {
        let ToolContent::Text(text) = content else {
            return content;
        };
        let bounded = match bound {
            Bound::Scaled(scale) => self.budget.bound_scaled(tool, text, scale),
            // Never less than a call without `allow_large` would get.
            Bound::Room(bytes) => self
                .budget
                .bound_within(text, bytes.max(self.budget.limit_bytes(tool))),
        };
        match bounded {
            Bounded::Whole(text) => ToolContent::Text(text),
            Bounded::Cut(cut) => {
                let reference = match &self.journal {
                    Some(journal) => {
                        journal
                            .store_output(&self.session, cut.full().to_owned())
                            .await
                    }
                    None => None,
                };
                let summary = match (&self.summaries, reference) {
                    (Some(asides), Some(_)) => asides.summarize(cut.full()).await,
                    _ => None,
                };
                let shown = cut.message_with(reference, summary.as_deref());
                self.cuts.fetch_add(1, Ordering::Relaxed);
                self.cut_bytes.fetch_add(
                    cut.full().len().saturating_sub(shown.len()) as u64,
                    Ordering::Relaxed,
                );
                ToolContent::Text(shown)
            }
        }
    }

    /// What the bounds kept out of the context so far.
    pub(crate) fn summary(&self) -> BoundedOutputs {
        BoundedOutputs {
            count: self.cuts.load(Ordering::Relaxed),
            saved_tokens: self.cut_bytes.load(Ordering::Relaxed) / BYTES_PER_TOKEN,
        }
    }
}

/// What the conversation leaves to the results of the tool calls of one turn.
#[derive(Debug, Clone, Copy)]
pub(crate) struct OutputRoom {
    /// The share of its budget a result gets.
    scale: f64,
    /// The bytes before the window is full, at the ratio of bytes to tokens the session measured.
    bytes: u64,
}

impl OutputRoom {
    pub(crate) fn new(scale: f64, bytes: u64) -> Self {
        Self { scale, bytes }
    }

    /// The room shared by `calls` calls that run at once and each ask for the room of the
    /// context.
    pub(crate) fn shared(self, calls: usize) -> Self {
        Self {
            bytes: self.bytes / calls.max(1) as u64,
            ..self
        }
    }

    /// The room once a result of `bytes` bytes has entered.
    pub(crate) fn spent(self, bytes: u64) -> Self {
        Self {
            bytes: self.bytes.saturating_sub(bytes),
            ..self
        }
    }

    /// The bound of a result whose call asked for `limit`. A large result takes half the room
    /// at most: the reply and the turns after it need the rest.
    pub(crate) fn of(self, limit: OutputLimit) -> Bound {
        match limit {
            OutputLimit::Budget => Bound::Scaled(self.scale),
            OutputLimit::Unscaled => Bound::Scaled(1.0),
            OutputLimit::Context => {
                Bound::Room(usize::try_from(self.bytes / 2).unwrap_or(usize::MAX))
            }
        }
    }
}

/// What bounds one tool result.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Bound {
    /// The budget of the tool, shrunk by this share.
    Scaled(f64),
    /// This many bytes, whatever the budget of the tool.
    Room(usize),
}

/// The tool results of a session that were cut to their budget.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoundedOutputs {
    /// Results shown cut, whole in the journal.
    pub count: u64,
    /// Tokens, estimated from the bytes, that those results would have taken in the context
    /// beyond what the model was shown.
    pub saved_tokens: u64,
}

/// The outputs that one session kept in its journal.
struct SessionArchive {
    session: SessionId,
    journal: Arc<dyn Journal>,
}

impl OutputArchive for SessionArchive {
    fn read(&self, id: u64) -> BoxFuture<'static, Result<Option<String>, String>> {
        self.journal.read_output(&self.session, id)
    }

    fn chapter(&self, n: u32) -> BoxFuture<'static, Result<Option<String>, String>> {
        self.journal.read_chapter(&self.session, n)
    }
}
