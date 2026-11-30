use std::sync::Arc;

use bytes::Bytes;

/// The elements of a JSON array being written, as pieces: what an adapter adds for a message, to
/// be put after the elements already written.
pub(crate) struct Items {
    pieces: Vec<Bytes>,
    /// The elements written, those of the runs it continues included.
    count: usize,
}

impl Items {
    /// Items that come after `count` others.
    pub(crate) fn continuing(count: usize) -> Self {
        Self {
            pieces: Vec::new(),
            count,
        }
    }

    /// Adds one element, made of `parts` end to end. Parts with no byte make no element: nothing
    /// is added, not even a separator.
    pub(crate) fn item(&mut self, parts: impl IntoIterator<Item = Bytes>) {
        let mut parts = parts.into_iter().filter(|part| !part.is_empty());
        let Some(first) = parts.next() else {
            return;
        };
        if self.count > 0 {
            self.pieces.push(Bytes::from_static(b","));
        }
        self.count += 1;
        self.pieces.push(first);
        self.pieces.extend(parts);
    }
}

/// The pieces of the elements of an array that have been written, shared: a list that each
/// [`Runs`] made from it holds by its last run. Adding to it makes one more run that points at the
/// ones before, and nothing else: what a request adds costs what it adds, never what was there, and
/// a body holds the whole list as one part, read when it is sent.
#[derive(Clone, Default)]
pub(crate) struct Runs {
    last: Option<Arc<Run>>,
    items: usize,
}

pub(super) struct Run {
    before: Option<Arc<Run>>,
    pieces: Box<[Bytes]>,
    /// The bytes of the pieces of this run and of those before it.
    bytes: usize,
}

impl Run {
    /// The pieces of the runs from the first to this one. The runs are collected to be read from
    /// the first, which costs one pointer each: the cost of sending them.
    pub(super) fn pieces_in_order(self: &Arc<Self>) -> impl Iterator<Item = Bytes> + Send + use<> {
        let mut runs: Vec<Arc<Run>> =
            std::iter::successors(Some(self.clone()), |run| run.before.clone()).collect();
        runs.reverse();
        let mut runs = runs.into_iter();
        let mut current: Option<(Arc<Run>, usize)> = None;
        std::iter::from_fn(move || {
            loop {
                if let Some((run, at)) = &mut current {
                    if let Some(piece) = run.pieces.get(*at) {
                        *at += 1;
                        return Some(piece.clone());
                    }
                    current = None;
                }
                current = Some((runs.next()?, 0));
            }
        })
    }

    /// The bytes of the pieces of this run and of those before it.
    pub(super) fn bytes(&self) -> usize {
        self.bytes
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        // A long list dropped run by run from the last would nest as deep as it is long.
        let mut next = self.before.take();
        while let Some(run) = next {
            match Arc::try_unwrap(run) {
                Ok(mut run) => next = run.before.take(),
                Err(_) => break,
            }
        }
    }
}

impl Runs {
    /// The number of elements.
    pub(crate) fn items(&self) -> usize {
        self.items
    }

    /// The last run: the list from its first to this one.
    pub(super) fn last(&self) -> Option<&Arc<Run>> {
        self.last.as_ref()
    }

    /// These runs followed by what `added` holds.
    #[must_use]
    pub(crate) fn then(&self, added: Items) -> Runs {
        let last = if added.pieces.is_empty() {
            self.last.clone()
        } else {
            let before = self.last.as_ref().map_or(0, |run| run.bytes);
            let bytes = before + added.pieces.iter().map(Bytes::len).sum::<usize>();
            Some(Arc::new(Run {
                before: self.last.clone(),
                pieces: added.pieces.into_boxed_slice(),
                bytes,
            }))
        };
        Runs {
            last,
            items: added.count,
        }
    }

    /// How many runs make the list.
    #[cfg(test)]
    pub(crate) fn runs(&self) -> usize {
        std::iter::successors(self.last.as_deref(), |run| run.before.as_deref()).count()
    }

    /// The pieces, first to last.
    #[cfg(test)]
    pub(crate) fn pieces(&self) -> impl Iterator<Item = Bytes> {
        self.last.iter().flat_map(Run::pieces_in_order)
    }
}
