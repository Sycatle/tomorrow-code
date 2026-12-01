use std::sync::Arc;

use bytes::Bytes;
use serde_json::{Map, Value};

use super::json::canonical;
use super::runs::{Run, Runs};
use super::tools::Canonical;

/// A request body as pieces: the messages of the history go out as the bytes they already are, so
/// sending a long conversation copies none of it. The history comes as the runs an adapter kept
/// from the request before, put end to end when the body is sent and not when it is made.
pub(crate) struct Body {
    parts: Vec<Part>,
    len: usize,
    items: usize,
}

#[derive(Clone)]
enum Part {
    Piece(Bytes),
    /// A list of runs from its first to this one, put end to end when the body is sent.
    Runs(Arc<Run>),
}

/// The object a body is assembled in: entries as values, and entries already written, which go
/// out as the bytes they are.
pub(crate) struct Top {
    entries: Map<String, Value>,
    written: Vec<(&'static str, Bytes)>,
}

impl From<Value> for Top {
    /// The entries of `value` with sorted keys; a value that is not an object has none.
    fn from(value: Value) -> Self {
        let entries = match canonical(value) {
            Value::Object(entries) => entries,
            _ => Map::new(),
        };
        Self {
            entries,
            written: Vec::new(),
        }
    }
}

impl Top {
    /// The object with `value` under `key` in place of any entry of that key. `None` adds
    /// nothing.
    pub(crate) fn with(mut self, key: &'static str, value: Option<Canonical>) -> Self {
        if let Some(value) = value {
            self.entries.remove(key);
            self.written.retain(|(name, _)| *name != key);
            self.written.push((key, value.bytes().clone()));
        }
        self
    }

    /// The text of the object cut where `key` goes among its entries: what precedes it and what
    /// follows it, the braces, siblings and commas included. `key` itself is left out.
    fn cut(&self, key: &str) -> (Text, Text) {
        let mut entries: Vec<(&str, Entry)> = self
            .entries
            .iter()
            .map(|(name, value)| (name.as_str(), Entry::Value(value)))
            .chain(
                self.written
                    .iter()
                    .map(|(name, bytes)| (*name, Entry::Written(bytes))),
            )
            .filter(|(name, _)| *name != key)
            .collect();
        entries.sort_by(|a, b| a.0.cmp(b.0));
        let at = entries.partition_point(|(name, _)| *name < key);
        let (before, after) = entries.split_at(at);
        let mut head = Text::default();
        head.push_str("{");
        for (name, entry) in before {
            entry.write(name, &mut head);
            head.push_str(",");
        }
        let mut tail = Text::default();
        for (name, entry) in after {
            tail.push_str(",");
            entry.write(name, &mut tail);
        }
        tail.push_str("}");
        (head, tail)
    }
}

/// An entry of a [`Top`].
enum Entry<'a> {
    Value(&'a Value),
    Written(&'a Bytes),
}

impl Entry<'_> {
    fn write(&self, name: &str, text: &mut Text) {
        match self {
            Entry::Value(value) => text.push_str(&format!("{}:{value}", Value::from(name))),
            Entry::Written(bytes) => {
                text.push_str(&format!("{}:", Value::from(name)));
                text.push_bytes((*bytes).clone());
            }
        }
    }
}

/// Text made of literal text and of bytes already written, which are shared and not copied.
#[derive(Default)]
struct Text {
    pieces: Vec<Bytes>,
    open: String,
}

impl Text {
    fn push_str(&mut self, text: &str) {
        self.open.push_str(text);
    }

    fn push_bytes(&mut self, bytes: Bytes) {
        self.close();
        self.pieces.push(bytes);
    }

    fn append(&mut self, other: Text) {
        for piece in other.pieces {
            self.push_bytes(piece);
        }
        self.open.push_str(&other.open);
    }

    fn close(&mut self) {
        if !self.open.is_empty() {
            self.pieces
                .push(Bytes::from(std::mem::take(&mut self.open)));
        }
    }

    fn finish(mut self) -> Vec<Bytes> {
        self.close();
        self.pieces
    }
}

impl Body {
    /// `top` with sorted keys and, under `key` at its sorted place, the array of the items `fill`
    /// adds. The array takes the place of any `key` of `top`, so the body holds it once. A `top`
    /// that is not an object has no entry to keep.
    pub(crate) fn new(top: impl Into<Top>, key: &str, fill: impl FnOnce(&mut Body)) -> Body {
        let (head, tail) = top.into().cut(key);
        Self::assemble(head, key, tail, fill)
    }

    /// `outer` with sorted keys and, under `within` at its sorted place, the object `inner` with the
    /// array of the items `fill` adds under `key`, as [`Body::new`] puts it at the top. The object
    /// takes the place of any `within` of `outer`.
    pub(crate) fn within(
        outer: impl Into<Top>,
        within: &str,
        inner: impl Into<Top>,
        key: &str,
        fill: impl FnOnce(&mut Body),
    ) -> Body {
        let (mut head, outer_tail) = outer.into().cut(within);
        let (inner_head, mut tail) = inner.into().cut(key);
        head.push_str(&format!("{}:", Value::from(within)));
        head.append(inner_head);
        tail.append(outer_tail);
        Self::assemble(head, key, tail, fill)
    }

    fn assemble(mut head: Text, key: &str, tail: Text, fill: impl FnOnce(&mut Body)) -> Body {
        let mut body = Body {
            parts: Vec::new(),
            len: 0,
            items: 0,
        };
        head.push_str(&format!("{}:[", Value::from(key)));
        for piece in head.finish() {
            body.push(piece);
        }
        fill(&mut body);
        let mut close = Text::default();
        close.push_str("]");
        close.append(tail);
        for piece in close.finish() {
            body.push(piece);
        }
        body
    }

    /// Adds one element to the history array, made of `parts` end to end. Parts with no byte make
    /// no element: nothing is added, not even a separator.
    pub(crate) fn item(&mut self, parts: impl IntoIterator<Item = Bytes>) {
        let mut parts = parts.into_iter().filter(|part| !part.is_empty());
        let Some(first) = parts.next() else {
            return;
        };
        if self.items > 0 {
            self.push(Bytes::from_static(b","));
        }
        self.items += 1;
        self.push(first);
        for part in parts {
            self.push(part);
        }
    }

    /// Adds the elements `runs` holds to the history array, as the elements after the ones
    /// already there. The runs are shared, not copied.
    pub(crate) fn runs(&mut self, runs: &Runs) {
        if runs.items() == 0 {
            return;
        }
        if self.items > 0 {
            self.push(Bytes::from_static(b","));
        }
        self.items += runs.items();
        if let Some(last) = runs.last() {
            self.len += last.bytes();
            self.parts.push(Part::Runs(last.clone()));
        }
    }

    fn push(&mut self, chunk: Bytes) {
        if !chunk.is_empty() {
            self.len += chunk.len();
            self.parts.push(Part::Piece(chunk));
        }
    }

    #[cfg(any(test, feature = "bench"))]
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    /// The pieces, first to last.
    fn pieces(self) -> impl Iterator<Item = Bytes> + Send + 'static {
        let mut parts = self.parts.into_iter();
        let mut runs: Option<Box<dyn Iterator<Item = Bytes> + Send>> = None;
        std::iter::from_fn(move || {
            loop {
                if let Some(current) = &mut runs {
                    if let Some(piece) = current.next() {
                        return Some(piece);
                    }
                    runs = None;
                }
                match parts.next()? {
                    Part::Piece(piece) => return Some(piece),
                    Part::Runs(last) => runs = Some(Box::new(last.pieces_in_order())),
                }
            }
        })
    }

    /// How many parts the body is made of, the history counting as one: what it costs to make, not
    /// to send.
    #[cfg(any(test, feature = "bench"))]
    pub(crate) fn parts(&self) -> usize {
        self.parts.len()
    }

    /// The pieces, for the tests.
    #[cfg(test)]
    pub(crate) fn chunks(&self) -> Vec<Bytes> {
        Body {
            parts: self.parts.clone(),
            len: self.len,
            items: self.items,
        }
        .pieces()
        .collect()
    }

    /// The body in one piece, for the tests.
    #[cfg(test)]
    pub(crate) fn text(&self) -> String {
        let bytes: Vec<u8> = self
            .chunks()
            .iter()
            .flat_map(|chunk| chunk.to_vec())
            .collect();
        String::from_utf8(bytes).expect("the pieces are JSON text")
    }

    /// Attaches the body to `request` with its length, so it goes out without chunked encoding.
    pub(crate) fn attach(self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        let len = self.len;
        let chunks = self.pieces().map(Ok::<_, std::convert::Infallible>);
        request
            .header(reqwest::header::CONTENT_LENGTH, len)
            .body(reqwest::Body::wrap_stream(futures::stream::iter(chunks)))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::shared::SharedMessage;
    use crate::shared::runs::Items;
    use crate::{ContentBlock, Message, Role};

    fn text(body: &Body) -> String {
        let text = body.text();
        serde_json::from_str::<Value>(&text).expect("the body is JSON");
        text
    }

    fn fill<'a>(items: &'a [&str]) -> impl FnOnce(&mut Body) + 'a {
        move |body| {
            for item in items {
                body.item([Bytes::copy_from_slice(item.as_bytes())]);
            }
        }
    }

    fn built(top: Value, key: &str, items: &[&str]) -> String {
        let body = Body::new(top, key, fill(items));
        assert_eq!(body.len(), body.text().len());
        text(&body)
    }

    #[test]
    fn the_history_takes_its_sorted_place_among_the_keys() {
        let top = json!({ "model": "m", "stream": true });
        assert_eq!(
            built(top.clone(), "input", &["1", "2"]),
            r#"{"input":[1,2],"model":"m","stream":true}"#
        );
        assert_eq!(
            built(top.clone(), "messages", &["1", "2"]),
            r#"{"messages":[1,2],"model":"m","stream":true}"#
        );
        assert_eq!(
            built(top.clone(), "system", &["1"]),
            r#"{"model":"m","stream":true,"system":[1]}"#
        );
        assert_eq!(
            built(top, "zz", &[]),
            r#"{"model":"m","stream":true,"zz":[]}"#
        );
    }

    #[test]
    fn the_keys_of_the_top_are_sorted_whatever_their_order() {
        let top: Value = serde_json::from_str(r#"{"z":{"b":1,"a":2},"a":0}"#).unwrap();
        assert_eq!(
            built(top, "m", &["1"]),
            r#"{"a":0,"m":[1],"z":{"a":2,"b":1}}"#
        );
    }

    #[test]
    fn an_empty_top_holds_only_the_history() {
        assert_eq!(built(json!({}), "contents", &[]), r#"{"contents":[]}"#);
        assert_eq!(
            built(json!({}), "contents", &["{}", "[]"]),
            r#"{"contents":[{},[]]}"#
        );
    }

    #[test]
    fn a_top_that_is_not_an_object_holds_only_the_history() {
        assert_eq!(
            built(json!(null), "contents", &["1"]),
            r#"{"contents":[1]}"#
        );
    }

    #[test]
    fn the_history_replaces_a_key_of_the_top_that_it_would_repeat() {
        assert_eq!(
            built(json!({ "messages": [1], "model": "m" }), "messages", &["2"]),
            r#"{"messages":[2],"model":"m"}"#
        );
    }

    #[test]
    fn an_object_inside_another_holds_the_history() {
        let outer = json!({ "model": "m", "user_prompt_id": "u" });
        let inner = json!({ "systemInstruction": "s", "tools": [], "alpha": 1 });
        let body = Body::within(outer, "request", inner, "contents", fill(&["1", "2"]));
        assert_eq!(body.len(), body.text().len());
        assert_eq!(
            text(&body),
            concat!(
                r#"{"model":"m","request":{"alpha":1,"contents":[1,2],"#,
                r#""systemInstruction":"s","tools":[]},"user_prompt_id":"u"}"#
            )
        );
    }

    #[test]
    fn an_object_inside_another_copes_with_empty_and_one_sided_ones() {
        let nested = |outer: Value, inner: Value, items: &[&str]| {
            let body = Body::within(outer, "request", inner, "k", fill(items));
            text(&body)
        };
        assert_eq!(
            nested(json!({}), json!({}), &["1"]),
            r#"{"request":{"k":[1]}}"#
        );
        assert_eq!(
            nested(json!({}), json!({ "a": 1 }), &["1"]),
            r#"{"request":{"a":1,"k":[1]}}"#
        );
        assert_eq!(
            nested(json!({}), json!({ "z": 1 }), &["1"]),
            r#"{"request":{"k":[1],"z":1}}"#
        );
        assert_eq!(
            nested(json!({ "a": 1 }), json!({}), &[]),
            r#"{"a":1,"request":{"k":[]}}"#
        );
        assert_eq!(
            nested(json!({ "request": 1, "z": 2 }), json!({}), &[]),
            r#"{"request":{"k":[]},"z":2}"#
        );
    }

    #[test]
    fn a_written_entry_goes_out_as_its_bytes_at_its_sorted_place() {
        let tools = crate::shared::array(vec![json!({ "name": "Read" })]).unwrap();
        let top = || {
            Top::from(json!({ "model": "m", "tools": "replaced", "a": 1 }))
                .with("tools", Some(tools.clone()))
                .with("none", None)
        };
        let body = Body::new(top(), "messages", fill(&["1"]));
        assert_eq!(body.len(), body.text().len());
        assert_eq!(
            text(&body),
            r#"{"a":1,"messages":[1],"model":"m","tools":[{"name":"Read"}]}"#
        );
        assert!(
            body.chunks()
                .iter()
                .any(|chunk| chunk.as_ptr() == tools.bytes().as_ptr()),
            "the bytes are a piece of the body, not a copy"
        );
        assert_eq!(
            text(&Body::new(top(), "b", fill(&[]))),
            r#"{"a":1,"b":[],"model":"m","tools":[{"name":"Read"}]}"#
        );
        assert_eq!(
            text(&Body::new(top(), "z", fill(&[]))),
            r#"{"a":1,"model":"m","tools":[{"name":"Read"}],"z":[]}"#
        );
        let nested = Body::within(
            json!({ "model": "m" }),
            "request",
            top(),
            "contents",
            fill(&["2"]),
        );
        assert_eq!(nested.len(), nested.text().len());
        assert_eq!(
            text(&nested),
            concat!(
                r#"{"model":"m","request":{"a":1,"contents":[2],"model":"m","#,
                r#""tools":[{"name":"Read"}]}}"#
            )
        );
    }

    #[test]
    fn an_item_with_no_byte_adds_nothing() {
        let body = Body::new(json!({}), "k", |body| {
            body.item([Bytes::new()]);
            body.item(Vec::new());
            body.item([Bytes::from_static(b"1")]);
            body.item([Bytes::new(), Bytes::new()]);
            body.item([
                Bytes::new(),
                Bytes::from_static(b"2"),
                Bytes::from_static(b"3"),
            ]);
        });
        assert_eq!(text(&body), r#"{"k":[1,23]}"#);
    }

    #[test]
    fn runs_are_shared_between_bodies_and_written_in_order() {
        let mut items = Items::continuing(0);
        for item in ["1", "2", "3"] {
            items.item([Bytes::copy_from_slice(item.as_bytes())]);
        }
        let runs = Runs::default().then(items);
        let mut more = Items::continuing(runs.items());
        more.item([Bytes::from_static(b"4")]);
        let longer = runs.then(more);

        let body = |runs: &Runs| {
            Body::new(json!({ "model": "m" }), "k", |body| {
                body.item([Bytes::from_static(b"0")]);
                body.runs(runs);
                body.item([Bytes::from_static(b"5")]);
            })
        };
        let (short, long) = (body(&runs), body(&longer));
        assert_eq!(short.len(), short.text().len());
        assert_eq!(text(&short), r#"{"k":[0,1,2,3,5],"model":"m"}"#);
        assert_eq!(text(&long), r#"{"k":[0,1,2,3,4,5],"model":"m"}"#);
        assert_eq!(long.len(), long.text().len());
        // The first run is the same bytes in both.
        let (a, b) = (short.chunks(), long.chunks());
        assert!(a.iter().any(
            |piece| b.iter().any(|other| piece.as_ptr() == other.as_ptr()
                && piece.len() == 1
                && piece[0] == b'1')
        ));

        let empty = Body::new(json!({}), "k", |body| body.runs(&Runs::default()));
        assert_eq!(text(&empty), r#"{"k":[]}"#);
    }

    #[test]
    fn a_body_shares_the_bytes_of_the_messages() {
        let message = SharedMessage::new(&Message {
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: "hello".into(),
            }],
        });
        let body = Body::new(json!({ "model": "m" }), "messages", |body| {
            body.item([message.content_bytes()]);
        });

        let chunks = body.chunks();
        let shared = chunks
            .iter()
            .find(|chunk| chunk.as_ptr() == message.content_json().as_ptr())
            .expect("the content is a piece of the body, not a copy");
        assert_eq!(shared.len(), message.content_json().len());
        assert_eq!(body.len(), body.text().len());
        assert_eq!(
            text(&body),
            format!(r#"{{"messages":[{}],"model":"m"}}"#, message.content_json())
        );
    }
}
