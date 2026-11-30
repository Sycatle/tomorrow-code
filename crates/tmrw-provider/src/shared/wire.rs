use std::any::{Any, TypeId};
use std::hash::Hash;
use std::ops::Deref;
use std::sync::{Arc, Mutex, PoisonError};

use bytes::Bytes;

use super::message::SharedMessage;
use super::persistent::Persistent;
use crate::Message;

/// How an adapter writes a message on the wire. Each adapter implements it in its own module;
/// the history knows none of them.
pub(crate) trait WireFormat: 'static {
    /// What, besides the type, changes the translation (a model family, an id policy). Two
    /// values of one type with the same variant translate alike.
    type Variant: Eq + Hash + Copy + Send + Sync + 'static;

    fn variant(&self) -> Self::Variant;

    /// The message in this format, comma-separated when it makes several items. It depends on
    /// the message alone: what it cannot know is left as a hole of the [`Fragment`].
    fn translate(&self, message: &Message) -> Fragment;
}

/// The translation a message keeps. One only: a request in another format replaces it, so the
/// format in use is the one that is kept, and a session that changes adapter translates again
/// once, not at each request.
#[derive(Default)]
pub(super) struct WireCache(Mutex<Option<Arc<Translation>>>);

impl WireCache {
    /// The kept translation when it was made by `format` (same type, same variant); otherwise
    /// `make()`, which is kept in its place. The lock is held while translating, so requests that
    /// race on one message in one format translate it once.
    pub(super) fn get_or_make<F: WireFormat>(
        &self,
        format: &F,
        make: impl FnOnce() -> Fragment,
    ) -> Arc<Translation> {
        let variant = format.variant();
        let mut kept = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(translation) = &*kept
            && translation.made_by::<F>(&variant)
        {
            return translation.clone();
        }
        let translation = Arc::new(Translation {
            format: TypeId::of::<F>(),
            variant: Box::new(variant),
            fragment: make(),
        });
        *kept = Some(translation.clone());
        translation
    }
}

/// A [`Fragment`] and the format that made it.
pub(crate) struct Translation {
    format: TypeId,
    variant: Box<dyn Any + Send + Sync>,
    fragment: Fragment,
}

impl Translation {
    fn made_by<F: WireFormat>(&self, variant: &F::Variant) -> bool {
        self.format == TypeId::of::<F>() && self.variant.downcast_ref() == Some(variant)
    }
}

impl Deref for Translation {
    type Target = Fragment;

    fn deref(&self) -> &Fragment {
        &self.fragment
    }
}

/// A translated message: literal text with holes where a tool name goes, since the message that
/// holds the result does not hold the call. The holes are filled when a body is assembled.
pub(crate) struct Fragment {
    text: Bytes,
    holes: Box<[Hole]>,
}

/// Where the name of the tool call `id` answers goes, as a JSON string, in the text of a fragment.
struct Hole {
    at: usize,
    id: Box<str>,
}

/// Builds a [`Fragment`] from literal text and holes, in order.
#[derive(Default)]
pub(crate) struct FragmentBuilder {
    text: String,
    holes: Vec<Hole>,
}

impl FragmentBuilder {
    pub(crate) fn text(&mut self, text: &str) -> &mut Self {
        self.text.push_str(text);
        self
    }

    /// The name of the tool call `id`, as a JSON string, resolved when the body is assembled.
    pub(crate) fn tool_name(&mut self, id: &str) -> &mut Self {
        self.holes.push(Hole {
            at: self.text.len(),
            id: id.into(),
        });
        self
    }

    pub(crate) fn finish(mut self) -> Fragment {
        // The fragment lives as long as its message: no capacity a growing string left over.
        self.text.shrink_to_fit();
        Fragment {
            text: Bytes::from(self.text),
            holes: self.holes.into_boxed_slice(),
        }
    }
}

impl From<String> for Fragment {
    /// A fragment with no hole.
    fn from(mut text: String) -> Self {
        text.shrink_to_fit();
        Fragment {
            text: Bytes::from(text),
            holes: Box::default(),
        }
    }
}

impl Fragment {
    pub(crate) fn is_empty(&self) -> bool {
        self.text.is_empty() && self.holes.is_empty()
    }

    /// The text of a fragment made without hole, which needs no [`ToolNames`]; a format that
    /// puts holes in its fragments is read with [`Fragment::pieces`].
    pub(crate) fn plain(&self) -> Bytes {
        debug_assert!(self.holes.is_empty(), "a fragment with holes is not plain");
        self.text.clone()
    }

    /// The fragment as chunks of a body, in order: the text shares the bytes of the fragment, the
    /// names come from `names`.
    pub(crate) fn pieces<'a>(&'a self, names: &'a ToolNames) -> impl Iterator<Item = Bytes> + 'a {
        let (mut next, mut from, mut name, mut done) = (0, 0, None, false);
        std::iter::from_fn(move || {
            if let Some(name) = name.take() {
                return Some(name);
            }
            if let Some(hole) = self.holes.get(next) {
                next += 1;
                let literal = self.text.slice(from..hole.at);
                from = hole.at;
                name = Some(names.name(&hole.id));
                return Some(literal);
            }
            if std::mem::replace(&mut done, true) {
                return None;
            }
            Some(self.text.slice(from..))
        })
    }
}

/// The tool calls of the messages already assembled, to name what answers them. The table is
/// cumulative: a result takes the name of the last call of its id among the messages learned
/// before it, so an id a conversation reuses names each result after its own call. A copy shares
/// what it holds, and what it learns is not learned by the copy it came from.
#[derive(Default, Clone)]
pub(crate) struct ToolNames(Persistent<Bytes>);

impl ToolNames {
    /// Remembers the calls of `message`; a later call with the same id replaces an earlier one.
    pub(crate) fn learn(&mut self, message: &SharedMessage) {
        for call in message.tool_calls() {
            self.0 = self.0.with(call.id(), call.quoted_name().clone());
        }
    }

    /// The name of the call `id` as a JSON string, `"unknown"` when no message before it made it.
    fn name(&self, id: &str) -> Bytes {
        self.0
            .get(id)
            .cloned()
            .unwrap_or_else(|| Bytes::from_static(br#""unknown""#))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Barrier;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use serde_json::json;

    use super::*;
    use crate::{ContentBlock, Role};

    /// A format that counts its translations: a text becomes its JSON, a tool result a name hole.
    struct Echo {
        variant: u8,
        made: AtomicUsize,
    }

    impl Echo {
        fn new(variant: u8) -> Self {
            Self {
                variant,
                made: AtomicUsize::new(0),
            }
        }

        fn made(&self) -> usize {
            self.made.load(Ordering::Relaxed)
        }
    }

    impl WireFormat for Echo {
        type Variant = u8;

        fn variant(&self) -> u8 {
            self.variant
        }

        fn translate(&self, message: &Message) -> Fragment {
            self.made.fetch_add(1, Ordering::Relaxed);
            let mut out = FragmentBuilder::default();
            for (index, block) in message.content.iter().enumerate() {
                if index > 0 {
                    out.text(",");
                }
                match block {
                    ContentBlock::ToolResult { tool_use_id, .. } => {
                        out.text(r#"{"name":"#).tool_name(tool_use_id).text("}");
                    }
                    other => {
                        out.text(&serde_json::to_string(other).unwrap());
                    }
                }
            }
            out.finish()
        }
    }

    /// Another type, with the same variant type, to tell formats apart by type.
    struct Other;

    impl WireFormat for Other {
        type Variant = u8;

        fn variant(&self) -> u8 {
            0
        }

        fn translate(&self, _: &Message) -> Fragment {
            Fragment::from(String::from("other"))
        }
    }

    fn call(id: &str, name: &str) -> SharedMessage {
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: id.into(),
                name: name.into(),
                input: json!({ "b": 1, "a": 2 }),
            }],
        }
        .into()
    }

    fn result(id: &str) -> SharedMessage {
        Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: id.into(),
                content: "ok".into(),
                is_error: false,
            }],
        }
        .into()
    }

    fn written(translation: &Translation, names: &ToolNames) -> String {
        translation
            .pieces(names)
            .map(|piece| String::from_utf8(piece.to_vec()).unwrap())
            .collect()
    }

    #[test]
    fn a_translation_is_made_once_and_shared() {
        let message = result("t1");
        let format = Echo::new(0);
        let first = message.wire(&format);
        let second = message.wire(&format);

        assert_eq!(format.made(), 1);
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(first.text.as_ptr(), second.text.as_ptr());
    }

    #[test]
    fn another_format_replaces_the_kept_one() {
        let message = result("t1");
        let (first, variant, other) = (Echo::new(0), Echo::new(1), Other);

        message.wire(&first);
        let kept = message.wire(&variant);
        assert!(Arc::ptr_eq(&kept, &message.wire(&variant)));
        assert_eq!((first.made(), variant.made()), (1, 1));

        assert!(!message.wire(&other).is_empty());
        assert!(Arc::ptr_eq(&message.wire(&other), &message.wire(&other)));
        assert_eq!((first.made(), variant.made()), (1, 1));

        message.wire(&first);
        assert_eq!(first.made(), 2, "the first format was replaced");
    }

    #[test]
    fn requests_that_alternate_between_variants_translate_once_per_switch() {
        let message = result("t1");
        let (a, b) = (Echo::new(0), Echo::new(1));
        for _ in 0..3 {
            message.wire(&a);
            message.wire(&a);
            message.wire(&b);
            message.wire(&b);
        }
        // Each switch translates once: the format in use is the one kept.
        assert_eq!((a.made(), b.made()), (3, 3));

        let settled = (0..5).map(|_| message.wire(&b)).collect::<Vec<_>>();
        assert_eq!(b.made(), 3, "a format that stays costs nothing more");
        assert!(
            settled
                .windows(2)
                .all(|pair| Arc::ptr_eq(&pair[0], &pair[1]))
        );
    }

    #[test]
    fn requests_that_race_on_one_message_translate_it_once_per_format() {
        let message = result("t1");
        let format = Echo::new(0);
        let threads = 8;
        let start = Barrier::new(threads);
        let all: Vec<Arc<Translation>> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..threads)
                .map(|_| {
                    scope.spawn(|| {
                        start.wait();
                        message.wire(&format)
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });

        assert_eq!(format.made(), 1);
        assert!(all.iter().all(|one| Arc::ptr_eq(one, &all[0])));
    }

    #[test]
    fn requests_of_two_variants_that_race_each_get_their_own_translation() {
        let message = result("t1");
        let formats = [Echo::new(0), Echo::new(1)];
        let threads = 8;
        let start = Barrier::new(threads);
        std::thread::scope(|scope| {
            for at in 0..threads {
                let (message, format, start) = (&message, &formats[at % 2], &start);
                scope.spawn(move || {
                    start.wait();
                    for _ in 0..50 {
                        let made = message.wire(format);
                        assert!(made.made_by::<Echo>(&format.variant));
                    }
                });
            }
        });

        // Whatever the interleaving, one translation is kept and it is one of the two.
        let kept = message.wire(&formats[0]);
        assert!(kept.made_by::<Echo>(&0));
        assert!(formats.iter().all(|format| format.made() >= 1));
    }

    #[test]
    fn a_translation_depends_on_its_message_alone() {
        let format = Echo::new(0);
        let message = result("t1");
        let no_call = ToolNames::default();
        let mut names = ToolNames::default();
        let calls = [call("t1", "Read"), call("t2", "Grep")];
        for call in &calls {
            names.learn(call);
        }

        let made = message.wire(&format);
        assert_eq!(written(&made, &no_call), r#"{"name":"unknown"}"#);
        assert_eq!(written(&made, &names), r#"{"name":"Read"}"#);
        assert_eq!(format.made(), 1);
    }

    #[test]
    fn a_name_is_written_as_a_json_string() {
        let mut names = ToolNames::default();
        let quoted = call("t1", "we\"ird\\name");
        names.learn(&quoted);
        let made = result("t1").wire(&Echo::new(0));
        assert_eq!(written(&made, &names), r#"{"name":"we\"ird\\name"}"#);
    }

    #[test]
    fn a_later_call_with_the_same_id_names_the_result() {
        let mut names = ToolNames::default();
        let (early, late) = (call("t1", "Read"), call("t1", "Grep"));
        names.learn(&early);
        names.learn(&late);
        assert_eq!(&names.name("t1")[..], br#""Grep""#);
    }

    #[test]
    fn a_fragment_without_hole_is_its_text() {
        let fragment = Fragment::from(String::from("{}"));
        assert_eq!(&fragment.plain()[..], b"{}");
        assert!(!fragment.is_empty());
        assert!(Fragment::from(String::new()).is_empty());
    }
}
