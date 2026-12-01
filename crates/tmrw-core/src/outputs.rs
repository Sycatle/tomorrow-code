//! The tool results of a session as the model gets them (ADR 0018): within their budget, or cut,
//! with the full output kept in the journal under a reference `Read` and `Grep` resolve.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use tmrw_context::{BYTES_PER_TOKEN, Bounded, ToolOutputBudget};
use tmrw_provider::ToolContent;
use tmrw_tools::{OutputArchive, OutputShelf};

use crate::{Journal, SessionId};

/// What a page of `Read` leaves of the budget of a result to the line that says where the next
/// page starts.
const PAGE_MARGIN: usize = 1024;

/// Bounds the results of the tools of one session, and lets its tools read back what was cut.
pub(crate) struct ToolOutputs {
    session: SessionId,
    budget: Arc<ToolOutputBudget>,
    journal: Option<Arc<dyn Journal>>,
    /// What the tools read the outputs through; only a session with a journal keeps any.
    shelf: Option<OutputShelf>,
    /// The results cut, and the bytes the cut took off them: tools of one turn may run at once.
    cuts: AtomicU64,
    cut_bytes: AtomicU64,
}

impl ToolOutputs {
    pub(crate) fn new(
        session: SessionId,
        budget: Arc<ToolOutputBudget>,
        journal: Option<Arc<dyn Journal>>,
    ) -> Self {
        let shelf = journal.as_ref().map(|journal| {
            let archive = Arc::new(SessionArchive {
                session: session.clone(),
                journal: journal.clone(),
            });
            OutputShelf::new(
                archive,
                budget.limit_bytes("Read").saturating_sub(PAGE_MARGIN),
            )
        });
        Self {
            session,
            budget,
            journal,
            shelf,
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
    /// `scale` shrinks the budget once the conversation is past its quality zone, where each
    /// token that enters is read at every turn that follows. `Read` is the exception: the pages
    /// of a cut output are read through it, at a size the shelf fixed, and a budget under it
    /// would cut them again, for ever.
    pub(crate) async fn bound(&self, tool: &str, content: ToolContent, scale: f64) -> ToolContent {
        let ToolContent::Text(text) = content else {
            return content;
        };
        let scale = if tool == "Read" { 1.0 } else { scale };
        match self.budget.bound_scaled(tool, text, scale) {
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
                let shown = cut.message(reference);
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
