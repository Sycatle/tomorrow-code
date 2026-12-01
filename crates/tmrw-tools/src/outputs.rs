//! The full text of a tool result that was cut for the model, and of the chapters of the
//! conversation (ADR 0018).
//!
//! A result over its budget reaches the model as a preview and a reference, `output:<id>`; the
//! journal keeps the whole of it. A summary that continued the conversation names the chapter
//! before it, `chapter:<n>`, which the journal keeps whole too. `Read` and `Grep` take the
//! reference where they take a path, and read it through the [`OutputShelf`] the session set
//! around the call.

use std::fmt;
use std::sync::Arc;

use futures::future::BoxFuture;

const OUTPUT: &str = "output:";
const CHAPTER: &str = "chapter:";

tokio::task_local! {
    /// Where the outputs of the session that runs the call are kept. `tmrw-core` sets it around
    /// every tool call of a session that has a journal.
    pub static SHELF: OutputShelf;
}

/// The outputs one session kept.
pub trait OutputArchive: Send + Sync {
    /// The full output `id`; `None` when the session kept none by that id.
    fn read(&self, id: u64) -> BoxFuture<'static, Result<Option<String>, String>>;
    /// The text of chapter `n` of the conversation (ADR 0018); `None` when there is no such
    /// chapter, which is what an archive that keeps none says.
    fn chapter(&self, _n: u32) -> BoxFuture<'static, Result<Option<String>, String>> {
        Box::pin(async { Ok(None) })
    }
}

/// What `Read` and `Grep` read an `output:<id>` from.
#[derive(Clone)]
pub struct OutputShelf {
    archive: Arc<dyn OutputArchive>,
    /// The most bytes a result of `Read` keeps whole in the session.
    result_bytes: usize,
}

/// What a page of `Read` leaves of the budget of a result to the line that says where the next
/// page starts.
const PAGE_MARGIN: usize = 1024;

impl OutputShelf {
    /// `result_bytes` is the budget of a `Read` result in the session.
    pub fn new(archive: Arc<dyn OutputArchive>, result_bytes: usize) -> Self {
        Self {
            archive,
            result_bytes,
        }
    }

    /// The most bytes a page of `Read` may weigh, so that reading an output never yields a
    /// result that is cut again.
    pub(crate) fn page_bytes(&self) -> usize {
        self.result_bytes.saturating_sub(PAGE_MARGIN)
    }

    /// Whether a `Read` result of `bytes` bytes reaches the model whole.
    pub(crate) fn keeps_whole(&self, bytes: usize) -> bool {
        bytes <= self.result_bytes
    }

    /// The text of what `stored` points to, or why there is none.
    pub(crate) async fn text(stored: Stored) -> Result<String, String> {
        let Ok(archive) = SHELF.try_with(|shelf| shelf.archive.clone()) else {
            return Err(
                "This session keeps no tool outputs and no chapters: output:<id> and chapter:<n> \
                 cannot be read."
                    .into(),
            );
        };
        let read = match stored {
            Stored::Output(id) => archive.read(id),
            Stored::Chapter(n) => archive.chapter(n),
        };
        match read.await {
            Ok(Some(text)) => Ok(text),
            Ok(None) => Err(match stored {
                Stored::Output(_) => format!(
                    "There is no {stored} in this session. Only the outputs that a tool result \
                     named can be read."
                ),
                Stored::Chapter(_) => format!(
                    "There is no {stored} in this session. The chapters are those of the \
                     summaries that continued it, from chapter:1."
                ),
            }),
            Err(err) => Err(format!("Cannot read {stored}: {err}")),
        }
    }
}

/// What a reference of the journal points to: a tool output or a chapter of the conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stored {
    Output(u64),
    Chapter(u32),
}

impl fmt::Display for Stored {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Output(id) => write!(f, "{OUTPUT}{id}"),
            Self::Chapter(n) => write!(f, "{CHAPTER}{n}"),
        }
    }
}

/// The reference `path` is, `output:<id>` or `chapter:<n>`; `None` when it is neither. A prefix
/// that holds no number is an error: it can only be a reference gone wrong.
pub(crate) fn stored_ref(path: &str) -> Option<Result<Stored, String>> {
    if let Some(id) = path.strip_prefix(OUTPUT) {
        return Some(id.trim().parse().map(Stored::Output).map_err(|_| {
            format!("`{path}` is not an output reference: expected output:<number>")
        }));
    }
    let n = path.strip_prefix(CHAPTER)?;
    Some(
        n.trim()
            .parse()
            .map(Stored::Chapter)
            .map_err(|_| format!("`{path}` is not a chapter reference: expected chapter:<number>")),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reference_is_output_or_chapter_and_a_number() {
        assert_eq!(stored_ref("output:12"), Some(Ok(Stored::Output(12))));
        assert_eq!(stored_ref("chapter:2"), Some(Ok(Stored::Chapter(2))));
        assert!(matches!(stored_ref("output:x"), Some(Err(_))));
        assert!(matches!(stored_ref("output:"), Some(Err(_))));
        assert!(matches!(stored_ref("chapter:-1"), Some(Err(_))));
        assert_eq!(stored_ref("/tmp/output:12"), None);
        assert_eq!(stored_ref("src/main.rs"), None);
        assert_eq!(Stored::Chapter(3).to_string(), "chapter:3");
    }
}
