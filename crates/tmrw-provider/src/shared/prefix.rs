use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::hash::Hash;
use std::sync::{Arc, Mutex, PoisonError};

use super::message::SharedMessage;
use super::runs::{Items, Runs};
use super::transcript::Cell;
use super::wire::WireFormat;

/// How an adapter writes the messages of a transcript as the items of a request body.
///
/// The prefixes an assembly has made are kept per type and per start (`after` of
/// [`Transcript::prefix`](super::Transcript::prefix)), so two ways of writing that differ by the
/// start alone (the OAuth and the API-key request of Anthropic, which move the first message or
/// not) keep their own and do not replace each other. For one type and one start, a change of
/// [`Assembly::Variant`] replaces what was kept.
pub(crate) trait Assembly: 'static {
    /// What, besides the type, changes what is written (a model family, an id policy): two values
    /// of one type with the same variant write alike.
    type Variant: Eq + Hash + Copy + Send + Sync + 'static;
    /// What passes from one message to the next, when an item is not finished with its message
    /// (consecutive messages of one role make one content) or when what a message writes depends
    /// on the ones before it (a tool result named after its call). It is built from the messages
    /// added, from the start of the range.
    type Carry: Clone + Default + Send + Sync + 'static;

    fn variant(&self) -> Self::Variant;

    /// Adds what `message` writes to `items`.
    fn add(&self, message: &SharedMessage, carry: &mut Self::Carry, items: &mut Items);
}

/// A [`WireFormat`] that writes each message as the one item its translation makes, which has no
/// hole and depends on no other message.
pub(crate) struct Plain<F>(pub(crate) F);

impl<F: WireFormat> Assembly for Plain<F> {
    type Variant = F::Variant;
    type Carry = ();

    fn variant(&self) -> F::Variant {
        self.0.variant()
    }

    fn add(&self, message: &SharedMessage, (): &mut (), items: &mut Items) {
        items.item([message.wire(&self.0).plain()]);
    }
}

/// What an [`Assembly`] wrote for a range of messages: the items, shared and not copied into
/// the bodies that carry them, and what it carries on.
#[derive(Clone, Default)]
pub(crate) struct Prefix<C> {
    pub(crate) runs: Runs,
    pub(crate) carry: C,
}

/// A prefix kept at a cell: the one made for the messages up to it.
#[derive(Clone)]
struct Anchor {
    cell: Arc<Cell>,
    prefix: Arc<dyn Any + Send + Sync>,
}

impl Anchor {
    fn prefix<C: 'static>(&self) -> Option<&Prefix<C>> {
        self.prefix.downcast_ref()
    }
}

/// The prefixes kept for one assembly type and one start: the newest and the one it was made
/// from, so that a repair of the last message finds what came before it.
struct Kept {
    variant: Box<dyn Any + Send + Sync>,
    /// Newest first.
    anchors: Vec<Anchor>,
}

/// The prefixes kept for a transcript and its clones, per assembly type and start. See
/// [`Assembly`].
#[derive(Default)]
pub(super) struct PrefixCache(Mutex<HashMap<(TypeId, Option<usize>), Kept>>);

/// Where a request resumes: the nearest kept prefix behind its end, and the cells after it.
struct Resume<'a> {
    from: Option<&'a Anchor>,
    tail: Vec<&'a Arc<Cell>>,
}

impl<'a> Resume<'a> {
    /// Walks back from `head` to a kept prefix or to the cell at `start`, ignoring the cells from
    /// `end` on.
    fn find(
        head: Option<&'a Arc<Cell>>,
        kept: &'a [Anchor],
        start: usize,
        end: usize,
    ) -> Resume<'a> {
        let mut tail = Vec::new();
        let mut from = None;
        let mut cursor = head;
        while let Some(cell) = cursor {
            if cell.index() < end {
                if let Some(anchor) = kept.iter().find(|anchor| Arc::ptr_eq(&anchor.cell, cell)) {
                    from = Some(anchor);
                    break;
                }
                tail.push(cell);
                if cell.index() == start {
                    break;
                }
            }
            cursor = cell.prev();
        }
        tail.reverse();
        Resume { from, tail }
    }

    /// How many of the cells after the kept prefix the session holds: the ones before the first
    /// cell a request added for itself.
    fn stable(&self) -> usize {
        self.tail
            .iter()
            .take_while(|cell| !cell.is_provisional())
            .count()
    }
}

impl PrefixCache {
    /// What `assembly` writes for the messages after index `after` (all of them when `None`) and
    /// before index `end`, the last of the transcript being `head`.
    pub(super) fn prefix<A: Assembly>(
        &self,
        head: Option<&Arc<Cell>>,
        assembly: &A,
        after: Option<usize>,
        end: usize,
    ) -> Prefix<A::Carry> {
        let variant = assembly.variant();
        let kept = self.kept::<A>(&variant, after);
        let resume = Resume::find(head, &kept, after.map_or(0, |after| after + 1), end);
        let stable = resume.stable();
        let from = resume
            .from
            .and_then(Anchor::prefix::<A::Carry>)
            .cloned()
            .unwrap_or_default();
        let (prefix, at_stable) = assemble(assembly, &resume.tail, from, stable);
        if stable > 0 {
            let made = at_stable.unwrap_or_else(|| prefix.clone());
            self.keep::<A>(
                variant,
                after,
                Anchor {
                    cell: resume.tail[stable - 1].clone(),
                    prefix: Arc::new(made),
                },
                resume.from.cloned(),
            );
        }
        prefix
    }

    /// The prefixes kept for `A` with this variant and this start.
    fn kept<A: Assembly>(&self, variant: &A::Variant, after: Option<usize>) -> Vec<Anchor> {
        let kept = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        kept.get(&(TypeId::of::<A>(), after))
            .filter(|kept| kept.variant.downcast_ref() == Some(variant))
            .map(|kept| kept.anchors.clone())
            .unwrap_or_default()
    }

    /// Keeps `anchor`, and `source` (the one it was made from) or else the newest of the same
    /// variant.
    fn keep<A: Assembly>(
        &self,
        variant: A::Variant,
        after: Option<usize>,
        anchor: Anchor,
        source: Option<Anchor>,
    ) {
        let key = (TypeId::of::<A>(), after);
        let mut kept = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let same = kept
            .get(&key)
            .filter(|kept| kept.variant.downcast_ref() == Some(&variant));
        let older = source.or_else(|| same.and_then(|kept| kept.anchors.first().cloned()));
        kept.insert(
            key,
            Kept {
                variant: Box::new(variant),
                anchors: [Some(anchor), older].into_iter().flatten().collect(),
            },
        );
    }
}

/// Adds the messages of `tail` to `prefix`, one by one. The prefix as it was after the first
/// `stable` of them is returned with the result, when it is not the result itself.
fn assemble<A: Assembly>(
    assembly: &A,
    tail: &[&Arc<Cell>],
    mut prefix: Prefix<A::Carry>,
    stable: usize,
) -> (Prefix<A::Carry>, Option<Prefix<A::Carry>>) {
    let mut at_stable = None;
    for (at, cell) in tail.iter().enumerate() {
        if at == stable {
            at_stable = Some(prefix.clone());
        }
        let mut items = Items::continuing(prefix.runs.items());
        #[cfg(any(test, feature = "bench"))]
        ASSEMBLED.with(|count| count.set(count.get() + 1));
        assembly.add(cell.message(), &mut prefix.carry, &mut items);
        prefix.runs = prefix.runs.then(items);
    }
    (prefix, at_stable)
}

#[cfg(any(test, feature = "bench"))]
thread_local! {
    static ASSEMBLED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The messages this thread has had assembled so far: the work a request does on the history,
/// counted where it cannot be timed. For the tests and the benches, which read its difference.
#[cfg(any(test, feature = "bench"))]
pub(crate) fn assembled() -> u64 {
    ASSEMBLED.with(std::cell::Cell::get)
}
