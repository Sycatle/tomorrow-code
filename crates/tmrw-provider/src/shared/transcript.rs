use std::fmt;
use std::sync::Arc;

use super::message::SharedMessage;
use super::persistent::Persistent;
use super::prefix::{Assembly, Prefix, PrefixCache};
use crate::context_management::NoticeUse;
use crate::{Effort, Role};

/// The conversation as a request carries it: messages in order, added at the end, and a handle
/// that costs the same however long the conversation is to clone. A request holds the snapshot it
/// was made from, whatever the session adds or repairs afterwards.
///
/// Each adapter keeps what it assembled from the messages up to the last request (see
/// [`Transcript::prefix`]), so a request translates and joins the messages added since the one
/// before it, not the whole conversation.
///
/// It is a chain of cells, the last message first. A cell holds what is cumulative up to its
/// message and that a request reads without walking the history (the tools referenced, the first
/// user message), so none of it is recomputed from the messages. Changing the end of the
/// conversation (`replace_last`) makes a chain that shares the rest; the clones of the old one
/// are not affected.
///
/// What only one adapter needs of the messages before the one it writes (Gemini names a tool
/// result after its call) is not a fact of the chain: the adapter carries it in its own
/// [`Assembly::Carry`].
#[derive(Clone, Default)]
pub struct Transcript {
    head: Option<Arc<Cell>>,
    cache: Arc<PrefixCache>,
}

/// A message of the chain and what is cumulative up to it. Read by the prefix cache through its
/// accessors.
pub(super) struct Cell {
    prev: Option<Arc<Cell>>,
    index: usize,
    message: SharedMessage,
    /// The tools a `tool_reference` of this message or of those before it names.
    references: Persistent<()>,
    /// The first user message, and where it is, as of this message. Anthropic's request reads it
    /// at each call, and it is as far from the end as the conversation is long: it is kept here,
    /// at one pointer a cell, since an assembly that learned it would visit the new messages a
    /// second time at each request.
    first_user: Option<(usize, SharedMessage)>,
    /// Whether an image is in this message or in one before it: the cache diagnostics compare it
    /// from one request to the next, without walking the history.
    images: bool,
    /// The blocks of this message and of those before it.
    blocks: u64,
    /// What the system messages of this message and of those before it use of the betas.
    notices: NoticeUse,
    /// The effort the last system message of these put in force.
    effort: Option<Effort>,
    /// Added by one request for itself (the results that close an interrupted call): no
    /// assembled prefix is kept at it, since the session never holds it.
    provisional: bool,
}

impl Cell {
    fn new(prev: Option<&Arc<Cell>>, message: SharedMessage, provisional: bool) -> Arc<Cell> {
        let index = prev.map_or(0, |prev| prev.index + 1);
        let mut references = prev.map(|prev| prev.references.clone()).unwrap_or_default();
        for tool in message.references() {
            references = references.with(tool, ());
        }
        let first_user = match prev.and_then(|prev| prev.first_user.clone()) {
            None if message.role() == Role::User => Some((index, message.clone())),
            kept => kept,
        };
        let images = message.has_images() || prev.is_some_and(|prev| prev.images);
        let blocks = u64::from(message.block_count()) + prev.map_or(0, |prev| prev.blocks);
        let notices = prev.map_or(NoticeUse::default(), |prev| prev.notices);
        let notices = notices.or(message.notices());
        let effort = message.effort().or(prev.and_then(|prev| prev.effort));
        Arc::new(Cell {
            prev: prev.cloned(),
            index,
            message,
            references,
            first_user,
            images,
            blocks,
            notices,
            effort,
            provisional,
        })
    }

    pub(super) fn index(&self) -> usize {
        self.index
    }

    pub(super) fn message(&self) -> &SharedMessage {
        &self.message
    }

    pub(super) fn prev(&self) -> Option<&Arc<Cell>> {
        self.prev.as_ref()
    }

    pub(super) fn is_provisional(&self) -> bool {
        self.provisional
    }
}

impl Drop for Cell {
    fn drop(&mut self) {
        // A long chain dropped link by link from the head would nest as deep as it is long.
        let mut next = self.prev.take();
        while let Some(cell) = next {
            match Arc::try_unwrap(cell) {
                Ok(mut cell) => next = cell.prev.take(),
                Err(_) => break,
            }
        }
    }
}

impl Transcript {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.head.as_ref().map_or(0, |head| head.index + 1)
    }

    pub fn is_empty(&self) -> bool {
        self.head.is_none()
    }

    pub fn push(&mut self, message: SharedMessage) {
        self.head = Some(Cell::new(self.head.as_ref(), message, false));
    }

    /// Drops the last message: the chain before it, which the clones of this one keep.
    fn pop(&mut self) {
        self.head = self.head.take().and_then(|last| last.prev.clone());
    }

    /// `message` in place of the last one. What the messages before it assembled is kept.
    pub fn replace_last(&mut self, message: SharedMessage) {
        self.pop();
        self.push(message);
    }

    /// Keeps the first `len` messages.
    #[cfg(any(test, feature = "bench"))]
    pub fn truncate(&mut self, len: usize) {
        while self.len() > len {
            self.pop();
        }
    }

    pub fn last(&self) -> Option<&SharedMessage> {
        self.head.as_ref().map(|head| &head.message)
    }

    /// The first message. Costs the length of the transcript: read it once, at the start.
    pub fn first(&self) -> Option<&SharedMessage> {
        self.cells_back(0).last().map(|cell| &cell.message)
    }

    /// The last message `wanted` accepts. Costs what lies after it.
    pub fn last_matching(&self, wanted: impl Fn(&SharedMessage) -> bool) -> Option<&SharedMessage> {
        self.cells_back(0)
            .map(|cell| &cell.message)
            .find(|message| wanted(message))
    }

    /// Handles on the messages, first to last, sharing their bytes. Costs the length of the
    /// transcript: only a rewrite of the conversation (masking, compaction) calls it, a request
    /// does not.
    pub fn messages(&self) -> Vec<SharedMessage> {
        let mut messages: Vec<_> = self
            .cells_back(0)
            .map(|cell| cell.message.clone())
            .collect();
        messages.reverse();
        messages
    }

    /// Whether an image is anywhere in the conversation.
    pub(crate) fn has_images(&self) -> bool {
        self.head.as_ref().is_some_and(|head| head.images)
    }

    /// The blocks of all the messages.
    pub(crate) fn block_count(&self) -> u64 {
        self.head.as_ref().map_or(0, |head| head.blocks)
    }

    /// What the system messages of the conversation use of the betas.
    pub(crate) fn notices(&self) -> NoticeUse {
        self.head
            .as_ref()
            .map_or(NoticeUse::default(), |head| head.notices)
    }

    /// The effort the last system message of the conversation put in force, if one did.
    pub(crate) fn effort(&self) -> Option<Effort> {
        self.head.as_ref().and_then(|head| head.effort)
    }

    /// The messages, first to last. Costs the length of the transcript: a request does not call
    /// it.
    pub fn iter(&self) -> std::vec::IntoIter<&SharedMessage> {
        self.range(0, self.len()).into_iter()
    }

    /// This transcript followed by `message`, for one request only: the session does not hold it,
    /// so no adapter keeps what it assembled at that message.
    #[must_use]
    pub fn closed_with(&self, message: SharedMessage) -> Transcript {
        Transcript {
            head: Some(Cell::new(self.head.as_ref(), message, true)),
            cache: self.cache.clone(),
        }
    }

    /// Whether a message names `tool` in a `tool_reference`.
    pub(crate) fn references(&self, tool: &str) -> bool {
        self.head
            .as_ref()
            .is_some_and(|head| head.references.get(tool).is_some())
    }

    /// The first user message and its index.
    pub(crate) fn first_user(&self) -> Option<(usize, &SharedMessage)> {
        let (index, message) = self.head.as_ref()?.first_user.as_ref()?;
        Some((*index, message))
    }

    /// The index of the last message `wanted` accepts, looking from the end.
    pub(crate) fn rfind(
        &self,
        wanted: impl Fn(usize, &SharedMessage) -> bool,
    ) -> Option<(usize, &SharedMessage)> {
        self.cells_back(0)
            .find(|cell| wanted(cell.index, &cell.message))
            .map(|cell| (cell.index, &cell.message))
    }

    /// The messages from `from` up to `end` (excluded), in order. Costs what lies after `from`.
    pub(crate) fn range(&self, from: usize, end: usize) -> Vec<&SharedMessage> {
        if end <= from {
            return Vec::new();
        }
        let mut messages: Vec<_> = self
            .cells_back(self.len().saturating_sub(end))
            .take_while(|cell| cell.index >= from)
            .map(|cell| &cell.message)
            .collect();
        messages.reverse();
        messages
    }

    /// The cells from the last one back, skipping `skip` of them.
    fn cells_back(&self, skip: usize) -> impl Iterator<Item = &Cell> {
        std::iter::successors(self.head.as_deref(), |cell| cell.prev.as_deref()).skip(skip)
    }

    /// What `assembly` writes for the messages after index `after` (all of them when `None`) and
    /// before index `end`: the items it adds and what it carries from one message to the next.
    ///
    /// The last result is kept, with the one it was made from, and a request starts from the
    /// nearest one that is behind its `end`: it assembles the messages added since, and that is
    /// all it does. Where the conversation changed (a repair, a truncation), the nearest kept
    /// result is before the change, and only the messages from there are assembled again. The
    /// results of the same type with another variant are replaced, as are the messages' own
    /// translations.
    pub(crate) fn prefix<A: Assembly>(
        &self,
        assembly: &A,
        after: Option<usize>,
        end: usize,
    ) -> Prefix<A::Carry> {
        let start = after.map_or(0, |after| after + 1);
        if end <= start || end > self.len() {
            return Prefix::default();
        }
        self.cache.prefix(self.head.as_ref(), assembly, after, end)
    }
}

#[cfg(any(test, feature = "bench"))]
impl std::ops::Index<usize> for Transcript {
    type Output = SharedMessage;

    /// The message at `index`, which costs what lies after it: the way to read a message near the
    /// end, or for a test.
    ///
    /// # Panics
    /// When `index` is not below the length.
    fn index(&self, index: usize) -> &SharedMessage {
        self.cells_back(self.len().saturating_sub(index + 1))
            .map(|cell| &cell.message)
            .next()
            .filter(|_| index < self.len())
            .expect("an index below the length")
    }
}

/// The ways to make a transcript from messages at once: a one-shot request has them all, where a
/// session adds them one by one.
impl FromIterator<SharedMessage> for Transcript {
    fn from_iter<I: IntoIterator<Item = SharedMessage>>(messages: I) -> Self {
        let mut transcript = Transcript::new();
        for message in messages {
            transcript.push(message);
        }
        transcript
    }
}

impl From<Vec<SharedMessage>> for Transcript {
    fn from(messages: Vec<SharedMessage>) -> Self {
        messages.into_iter().collect()
    }
}

impl PartialEq for Transcript {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len()
            && self
                .cells_back(0)
                .zip(other.cells_back(0))
                .all(|(a, b)| std::ptr::eq(a, b) || a.message == b.message)
    }
}

impl fmt::Debug for Transcript {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.range(0, self.len())).finish()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::shared::Items;
    use crate::{ContentBlock, Message, Role};

    fn text(role: Role, text: &str) -> SharedMessage {
        SharedMessage::new(&Message {
            role,
            content: vec![ContentBlock::Text { text: text.into() }],
        })
    }

    fn transcript(count: usize) -> Transcript {
        (0..count)
            .map(|at| {
                let role = if at % 2 == 0 {
                    Role::User
                } else {
                    Role::Assistant
                };
                text(role, &format!("message {at}"))
            })
            .collect()
    }

    /// Writes each message as its content, and counts what it was asked to write.
    struct Plain {
        variant: u8,
        added: AtomicUsize,
    }

    impl Plain {
        fn new(variant: u8) -> Self {
            Self {
                variant,
                added: AtomicUsize::new(0),
            }
        }

        fn added(&self) -> usize {
            self.added.swap(0, Ordering::Relaxed)
        }
    }

    impl Assembly for Plain {
        type Variant = u8;
        type Carry = ();

        fn variant(&self) -> u8 {
            self.variant
        }

        fn add(&self, message: &SharedMessage, (): &mut (), items: &mut Items) {
            self.added.fetch_add(1, Ordering::Relaxed);
            items.item([message.content_bytes()]);
        }
    }

    fn written(prefix: &Prefix<()>) -> String {
        let bytes: Vec<u8> = prefix
            .runs
            .pieces()
            .flat_map(|piece| piece.to_vec())
            .collect();
        String::from_utf8(bytes).unwrap()
    }

    fn joined(transcript: &Transcript, from: usize, end: usize) -> String {
        transcript
            .range(from, end)
            .iter()
            .map(|message| message.content_json())
            .collect::<Vec<_>>()
            .join(",")
    }

    #[test]
    fn a_clone_is_not_changed_by_what_the_original_becomes() {
        let mut original = transcript(4);
        let snapshot = original.clone();
        original.replace_last(text(Role::Assistant, "other"));
        original.push(text(Role::User, "more"));

        assert_eq!((snapshot.len(), original.len()), (4, 5));
        assert_ne!(snapshot, original);
        assert_eq!(snapshot, transcript(4));
        original.truncate(3);
        assert_eq!(original.iter().count(), 3);
        assert_eq!(snapshot.iter().count(), 4);
    }

    #[test]
    fn the_cumulative_facts_follow_the_messages() {
        let mut transcript = Transcript::new();
        assert!(transcript.first_user().is_none());
        transcript.push(text(Role::Assistant, "first"));
        assert!(transcript.first_user().is_none());
        transcript.push(text(Role::User, "ask"));
        transcript.push(text(Role::User, "again"));
        let (index, first) = transcript.first_user().expect("a user message");
        assert_eq!(
            (index, first.content_json()),
            (1, text(Role::User, "ask").content_json())
        );
        transcript.truncate(1);
        assert!(transcript.first_user().is_none());
    }

    #[test]
    fn a_long_transcript_is_dropped_without_overflowing_the_stack() {
        let transcript = transcript(200_000);
        assert_eq!(transcript.len(), 200_000);
        drop(transcript);
    }

    #[test]
    fn a_request_assembles_only_the_messages_added_since_the_last() {
        let mut transcript = transcript(1_000);
        let plain = Plain::new(0);
        let first = transcript.prefix(&plain, None, transcript.len());
        assert_eq!(plain.added(), 1_000);
        assert_eq!(written(&first), joined(&transcript, 0, 1_000));

        transcript.push(text(Role::Assistant, "a"));
        transcript.push(text(Role::User, "b"));
        let second = transcript.prefix(&plain, None, transcript.len());
        assert_eq!(plain.added(), 2, "the thousand before were kept");
        assert_eq!(written(&second), joined(&transcript, 0, 1_002));

        let again = transcript.prefix(&plain, None, transcript.len());
        assert_eq!(plain.added(), 0, "the same request costs nothing");
        assert_eq!(written(&again), written(&second));
    }

    #[test]
    fn the_prefix_of_one_request_is_the_bytes_of_the_one_before() {
        let mut transcript = transcript(500);
        let plain = Plain::new(0);
        let first = transcript.prefix(&plain, None, transcript.len());
        transcript.push(text(Role::Assistant, "a"));
        let second = transcript.prefix(&plain, None, transcript.len());

        let (before, after): (Vec<_>, Vec<_>) = (
            first.runs.pieces().collect(),
            second.runs.pieces().collect(),
        );
        assert!(after.len() > before.len());
        assert!(
            before
                .iter()
                .zip(&after)
                .all(|(a, b)| a.as_ptr() == b.as_ptr()),
            "the pieces are shared, not copied"
        );
    }

    #[test]
    fn repairing_the_last_message_assembles_it_again_and_nothing_before() {
        let mut transcript = transcript(1_000);
        let plain = Plain::new(0);
        transcript.prefix(&plain, None, transcript.len());
        transcript.push(text(Role::Assistant, "tail"));
        transcript.prefix(&plain, None, transcript.len());
        plain.added();

        transcript.replace_last(text(Role::Assistant, "repaired"));
        let repaired = transcript.prefix(&plain, None, transcript.len());
        assert_eq!(plain.added(), 1);
        assert_eq!(written(&repaired), joined(&transcript, 0, 1_001));

        transcript.truncate(500);
        let cut = transcript.prefix(&plain, None, transcript.len());
        assert_eq!(written(&cut), joined(&transcript, 0, 500));
        assert!(plain.added() <= 500);
    }

    #[test]
    fn a_message_a_request_adds_for_itself_is_not_kept() {
        let mut transcript = transcript(100);
        let plain = Plain::new(0);
        transcript.prefix(&plain, None, transcript.len());
        plain.added();

        let closed = transcript.closed_with(text(Role::User, "closing"));
        let sent = closed.prefix(&plain, None, closed.len());
        assert_eq!(plain.added(), 1);
        assert_eq!(written(&sent), joined(&closed, 0, 101));

        transcript.push(text(Role::User, "real"));
        let next = transcript.prefix(&plain, None, transcript.len());
        assert_eq!(
            plain.added(),
            1,
            "the real one only: what came before was kept"
        );
        assert_eq!(written(&next), joined(&transcript, 0, 101));
    }

    #[test]
    fn another_variant_replaces_what_was_kept() {
        let transcript = transcript(50);
        let (a, b) = (Plain::new(0), Plain::new(1));
        transcript.prefix(&a, None, 50);
        transcript.prefix(&b, None, 50);
        assert_eq!((a.added(), b.added()), (50, 50));
        transcript.prefix(&b, None, 50);
        assert_eq!(b.added(), 0);
        transcript.prefix(&a, None, 50);
        assert_eq!(a.added(), 50, "the variant in use is the one kept");
    }

    #[test]
    fn a_range_starts_after_the_given_message() {
        let transcript = transcript(30);
        let plain = Plain::new(0);
        let range = transcript.prefix(&plain, Some(0), 29);
        assert_eq!(written(&range), joined(&transcript, 1, 29));
        assert_eq!(plain.added(), 28);
        let more = transcript.prefix(&plain, Some(0), 30);
        assert_eq!(written(&more), joined(&transcript, 1, 30));
        assert_eq!(plain.added(), 1);
        assert_eq!(
            written(&transcript.prefix(&plain, None, 30)),
            joined(&transcript, 0, 30)
        );
    }

    #[test]
    fn a_request_adds_one_run_and_a_long_list_drops_without_nesting() {
        let mut transcript = Transcript::new();
        let plain = Plain::new(0);
        for at in 0..200_000 {
            transcript.push(text(Role::User, &format!("{at}")));
            transcript.prefix(&plain, None, transcript.len());
            assert_eq!(plain.added(), 1);
        }
        let prefix = transcript.prefix(&plain, None, transcript.len());
        assert_eq!(prefix.runs.runs(), 200_000);
        assert_eq!(plain.added(), 0);
        drop(prefix);
        drop(transcript);
    }
}
