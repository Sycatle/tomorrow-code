//! The edits a session makes to what it sends the model (ADR 0007). The journal keeps every
//! message whole; an edit is a journaled event that changes the projection of it, and a resume
//! replays the edits over the messages, in order, to rebuild what the model last saw.

use serde::{Deserialize, Serialize};
use tmrw_provider::ContentBlock;

/// What set a compaction off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompactTrigger {
    /// The conversation reached the threshold of the window.
    Auto,
    /// `Command::Compact`.
    Manual,
}

/// A change of the projection. The positions are those of the projected conversation at the
/// moment of the edit, which a replay has reached by the same edits before it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContextEdit {
    /// The big text outputs of the tools in the first `upto` messages are replaced by a stub that
    /// names the call, which the journal still holds whole.
    ///
    /// The outputs of the calls in `keep` stay whole: the Router spared them.
    Mask {
        upto: usize,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        keep: Vec<String>,
    },
    /// The conversation is replaced by the project context block if it has one, the summary, and
    /// the last `kept` messages as they were.
    Compact {
        summary: String,
        kept: usize,
        trigger: CompactTrigger,
        tokens_before: u64,
        tokens_after: u64,
    },
    /// The conversation is replaced by the project context block if it has one, the opaque
    /// items the provider wrote of it (`blocks`, OpenAI's compaction), and the last `kept`
    /// messages less what the items stand for: in each one, the blocks up to its last item of
    /// compaction. The items are sent back as they are, and the reasoning that follows them
    /// stays valid, which a summary of the client would not keep. How long the provider
    /// honors them is not known: the journal holds what they replaced whole.
    Opaque {
        blocks: Vec<ContentBlock>,
        kept: usize,
        trigger: CompactTrigger,
        tokens_before: u64,
        tokens_after: u64,
    },
    /// A fact the person pinned (`/pin`): it changes no message, and the next compaction carries
    /// it into the summary it leaves.
    Pin { text: String },
    /// A new chapter of the conversation (ADR 0018), opened from a relay summary prepared while
    /// the person was away: the conversation is replaced by the project context, the summary
    /// (`blocks` when the provider wrote it as opaque items, `summary` otherwise) and the facts,
    /// and the prompt of the person goes on from there. The chapter that ends stays whole in the
    /// journal, where `chapter:<n>` reads it. `decision` is the number of the decision that
    /// opened it.
    Chapter {
        summary: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        blocks: Vec<ContentBlock>,
        tokens_before: u64,
        tokens_after: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        decision: Option<u64>,
    },
    /// The person asked for the full history instead of the chapter (`/full`): the projection
    /// goes back to what it was before chapter number `chapter` opened. The messages of the
    /// chapter stay in the journal.
    ChapterAbandon { chapter: u32 },
    /// The person took the conversation back to before a prompt (`/rewind`): the projection keeps
    /// its first `keep` messages. The ones after stay in the journal.
    Rewind { keep: usize },
}

impl ContextEdit {
    /// This compaction, with the size of the conversation it left.
    #[must_use]
    pub(crate) fn leaving(mut self, tokens: u64) -> Self {
        if let Self::Compact { tokens_after, .. }
        | Self::Opaque { tokens_after, .. }
        | Self::Chapter { tokens_after, .. } = &mut self
        {
            *tokens_after = tokens;
        }
        self
    }
}

/// An edit as the journal holds it: the JSON of a [`ContextEdit`], and the number of messages of
/// the session that were committed before it, which says where it applies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournaledEdit {
    pub after_messages: usize,
    pub json: String,
}
