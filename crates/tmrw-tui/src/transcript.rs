//! Ctrl+O: the whole story, every turn unfolded, with a cursor on one element. The arrows or j/k
//! move it, `[` `]` jump between turns, `n` `N` between failures, Enter folds or unfolds a turn,
//! `y` copies. It shows what the story leaves out: the calls the judge allowed. Leaving folds again
//! the turns it unfolded.

use crate::conversation::{Conversation, Shown};

/// The cursor of Ctrl+O, on an entry that shows something.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Transcript {
    cursor: usize,
    /// The cursor moved since the window last showed it.
    moved: bool,
    /// The prompts of the turns that were folded when it opened.
    unfolded: Vec<usize>,
}

impl Transcript {
    /// Every turn unfolded, the cursor on the last element; `None` for an empty conversation.
    pub(crate) fn open(conversation: &mut Conversation) -> Option<Self> {
        let cursor = (0..conversation.entries().len())
            .rev()
            .find(|at| shows(conversation, *at))?;
        conversation.detail(true);
        Some(Self {
            cursor,
            moved: true,
            unfolded: conversation.unfold_all(),
        })
    }

    /// Back to the story: the turns it unfolded fold again.
    pub(crate) fn close(self, conversation: &mut Conversation) {
        conversation.detail(false);
        conversation.refold(&self.unfolded);
    }

    /// Brings the cursor back on an element when the turn it was in folded: on the prompt of
    /// that turn, the first element before it.
    pub(crate) fn settle(&mut self, conversation: &Conversation) {
        if shows(conversation, self.cursor) {
            return;
        }
        if let Some(at) = (0..self.cursor).rev().find(|at| shows(conversation, *at)) {
            self.cursor = at;
            self.moved = true;
        }
    }

    /// The entry under the cursor.
    pub(crate) fn cursor(&self) -> usize {
        self.cursor
    }

    /// Whether the cursor moved since the last call: the window then brings it into view.
    pub(crate) fn take_moved(&mut self) -> bool {
        std::mem::take(&mut self.moved)
    }

    /// To the next element, or the previous one.
    pub(crate) fn step(&mut self, conversation: &Conversation, forward: bool) {
        self.jump(conversation, forward, |_| true);
    }

    /// To the next element, or the previous one, that `wanted` takes; stays put when none does.
    pub(crate) fn jump(
        &mut self,
        conversation: &Conversation,
        forward: bool,
        wanted: impl Fn(usize) -> bool,
    ) {
        let count = conversation.entries().len();
        let found = match forward {
            true => (self.cursor + 1..count).find(|at| shows(conversation, *at) && wanted(*at)),
            false => (0..self.cursor)
                .rev()
                .find(|at| shows(conversation, *at) && wanted(*at)),
        };
        if let Some(at) = found {
            self.cursor = at;
            self.moved = true;
        }
    }
}

fn shows(conversation: &Conversation, at: usize) -> bool {
    !matches!(conversation.shown(at), Shown::Hidden)
}
