//! The full text of a tool result that was cut for the model (ADR 0018).
//!
//! A result over its budget reaches the model as a preview and a reference, `output:<id>`; the
//! journal keeps the whole of it. `Read` and `Grep` take the reference where they take a path, and
//! read it through the [`OutputShelf`] the session set around the call.

use std::sync::Arc;

use futures::future::BoxFuture;

const PREFIX: &str = "output:";

tokio::task_local! {
    /// Where the outputs of the session that runs the call are kept. `tmrw-core` sets it around
    /// every tool call of a session that has a journal.
    pub static SHELF: OutputShelf;
}

/// The outputs one session kept.
pub trait OutputArchive: Send + Sync {
    /// The full output `id`; `None` when the session kept none by that id.
    fn read(&self, id: u64) -> BoxFuture<'static, Result<Option<String>, String>>;
}

/// What `Read` and `Grep` read an `output:<id>` from.
#[derive(Clone)]
pub struct OutputShelf {
    archive: Arc<dyn OutputArchive>,
    /// The most bytes a page of `Read` may weigh, so that reading an output never yields a result
    /// that is cut again.
    page_bytes: usize,
}

impl OutputShelf {
    pub fn new(archive: Arc<dyn OutputArchive>, page_bytes: usize) -> Self {
        Self {
            archive,
            page_bytes,
        }
    }

    pub(crate) fn page_bytes(&self) -> usize {
        self.page_bytes
    }

    /// The text of the output `id`, or why there is none.
    pub(crate) async fn text(id: u64) -> Result<String, String> {
        let Ok(archive) = SHELF.try_with(|shelf| shelf.archive.clone()) else {
            return Err("This session keeps no tool outputs: output:<id> cannot be read.".into());
        };
        match archive.read(id).await {
            Ok(Some(text)) => Ok(text),
            Ok(None) => Err(format!(
                "There is no output:{id} in this session. Only the outputs that a tool result \
                 named can be read."
            )),
            Err(err) => Err(format!("Cannot read output:{id}: {err}")),
        }
    }
}

/// The id of an `output:<id>` reference; `None` when `path` is not one. An `output:` that holds no
/// number is an error: it can only be a reference gone wrong.
pub(crate) fn output_ref(path: &str) -> Option<Result<u64, String>> {
    let id = path.strip_prefix(PREFIX)?;
    Some(
        id.trim()
            .parse()
            .map_err(|_| format!("`{path}` is not an output reference: expected output:<number>")),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reference_is_output_and_a_number() {
        assert_eq!(output_ref("output:12"), Some(Ok(12)));
        assert!(matches!(output_ref("output:x"), Some(Err(_))));
        assert!(matches!(output_ref("output:"), Some(Err(_))));
        assert_eq!(output_ref("/tmp/output:12"), None);
        assert_eq!(output_ref("src/main.rs"), None);
    }
}
