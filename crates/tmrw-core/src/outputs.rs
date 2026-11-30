//! The tool results of a session as the model gets them (ADR 0018): within their budget, or cut,
//! with the full output kept in the journal under a reference `Read` and `Grep` resolve.

use std::sync::Arc;

use futures::future::BoxFuture;
use tmrw_context::{Bounded, ToolOutputBudget};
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
        }
    }

    pub(crate) fn shelf(&self) -> Option<&OutputShelf> {
        self.shelf.as_ref()
    }

    /// The result of `tool` as the model gets it. Text over its budget is kept whole in the
    /// journal and replaced by a preview and the reference; what is shown is what the journal
    /// records as the message, so a resume replays the same bytes. Blocks (references to tools) are
    /// not text a tool prints and stay as they are.
    pub(crate) async fn bound(&self, tool: &str, content: ToolContent) -> ToolContent {
        let ToolContent::Text(text) = content else {
            return content;
        };
        match self.budget.bound(tool, text) {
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
                ToolContent::Text(cut.message(reference))
            }
        }
    }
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
}
