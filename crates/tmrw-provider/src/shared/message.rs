use std::borrow::Cow;
use std::fmt;
use std::sync::{Arc, OnceLock};

use bytes::Bytes;
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::{Value, json};

use super::json::{canonical, element_ranges};
use super::wire::{Translation, WireCache, WireFormat};
use crate::context_management::NoticeUse;
use crate::{ContentBlock, Effort, Message, ResultBlock, Role, ToolContent};

/// A message of the history: its blocks as JSON, the form the Anthropic body and the journal take
/// as it is, and what the blocks say about the message, read once when it is made. The typed form
/// is read back on demand. A clone shares everything.
///
/// A message made by [`SharedMessage::new`] holds canonical JSON (sorted keys). One read from a
/// journal row keeps the text it was stored with, which may be spaced or ordered otherwise.
#[derive(Clone)]
pub struct SharedMessage(Arc<Inner>);

struct Inner {
    role: Role,
    /// A JSON array of content blocks that parses as such.
    content: Box<str>,
    index: Index,
    /// The message in the wire format of an adapter, made the first time it is sent.
    wire: WireCache,
    /// The message as a JSON object, built the first time a body needs to change a block of it.
    json: OnceLock<Value>,
    /// Where `cache_control` goes in `content` ([`Anchor`]), found the first time a body asks.
    cache_points: [OnceLock<Option<usize>>; Anchor::COUNT],
}

/// The block of a message a breakpoint is written in.
#[derive(Clone, Copy)]
pub(crate) enum Anchor {
    /// The last block that can carry a `cache_control`: the end of the message.
    LastBlock,
    /// The compaction block: the end of the summary the API continues from.
    Summary,
}

impl Anchor {
    const COUNT: usize = 2;

    /// Whether `probe` is a block this anchor names.
    fn names(self, probe: &Probe) -> bool {
        match self {
            Anchor::LastBlock => probe.carries(),
            Anchor::Summary => probe.is_summary(),
        }
    }
}

/// What the typed blocks of a message tell, so that nobody searches the text for it.
#[derive(Default)]
struct Index {
    calls: Box<[ToolCall]>,
    /// The tools a `tool_reference` names.
    references: Box<[Box<str>]>,
    /// Whether a block can carry `cache_control`: thinking blocks cannot, and neither can empty
    /// text.
    cacheable: bool,
    /// Whether a block is a `tool_result`.
    results: bool,
    /// Whether a block is a compaction that wrote its summary.
    summary: bool,
    /// How many images the message weighs, and the length of their base64 text.
    images: u64,
    image_data: u64,
    /// How many blocks the message has.
    blocks: u32,
    /// What the message uses of the betas of the system messages.
    notices: NoticeUse,
    /// The effort the options of the message set, the last one when there are several.
    effort: Option<Effort>,
    /// Whether the message has more to say than a change of effort: a block that is not an option
    /// without a `clear_at`.
    says_something: bool,
    /// Whether a block only a system message holds is there.
    system_blocks: bool,
    /// Whether a `MessageOptions` block is anywhere but first, or there are two.
    options_misplaced: bool,
}

/// A PDF sent whole counts as this many images: Read sends one whole only up to ten pages.
const DOCUMENT_IMAGES: u64 = 10;

/// The images and documents `block` holds, itself or in its tool result: for each, how many images
/// it weighs and the length of its base64 text.
fn media(block: &ContentBlock) -> Vec<(u64, u64)> {
    match block {
        ContentBlock::Image { source } => vec![(1, source.data().len() as u64)],
        ContentBlock::ToolResult {
            content: ToolContent::Blocks(blocks),
            ..
        } => blocks
            .iter()
            .filter_map(|block| match block {
                ResultBlock::Image { source } => Some((1, source.data().len() as u64)),
                ResultBlock::Document { source } => {
                    Some((DOCUMENT_IMAGES, source.data().len() as u64))
                }
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

impl Index {
    fn of(blocks: &[ContentBlock]) -> Self {
        let (images, image_data) = blocks
            .iter()
            .flat_map(media)
            .fold((0, 0), |(count, bytes), (weight, data)| {
                (count + weight, bytes + data)
            });
        let results = blocks
            .iter()
            .any(|block| matches!(block, ContentBlock::ToolResult { .. }));
        let summary = blocks
            .iter()
            .any(|block| matches!(block, ContentBlock::Compaction { content: Some(_) }));
        let cacheable = blocks.iter().any(|block| match block {
            ContentBlock::Text { text } => !text.is_empty(),
            ContentBlock::ToolUse { .. } | ContentBlock::ToolResult { .. } => true,
            _ => false,
        });
        let calls = blocks
            .iter()
            .filter_map(|block| match block {
                ContentBlock::ToolUse { id, name, .. } => Some(ToolCall::new(id, name)),
                _ => None,
            })
            .collect();
        let references = blocks
            .iter()
            .filter_map(|block| match block {
                ContentBlock::ToolResult {
                    content: ToolContent::Blocks(blocks),
                    ..
                } => Some(blocks),
                _ => None,
            })
            .flatten()
            .filter_map(|block| match block {
                ResultBlock::ToolReference { tool_name } => Some(tool_name.as_str().into()),
                _ => None,
            })
            .collect();
        Self {
            calls,
            references,
            cacheable,
            results,
            summary,
            images,
            image_data,
            blocks: u32::try_from(blocks.len()).unwrap_or(u32::MAX),
            notices: NoticeUse::of(blocks),
            effort: blocks.iter().rev().find_map(|block| match block {
                ContentBlock::MessageOptions { effort, .. } => *effort,
                _ => None,
            }),
            says_something: blocks
                .iter()
                .any(|block| !matches!(block, ContentBlock::MessageOptions { clear_at: None, .. })),
            system_blocks: blocks.iter().any(ContentBlock::is_system_only),
            options_misplaced: blocks
                .iter()
                .enumerate()
                .any(|(at, block)| matches!(block, ContentBlock::MessageOptions { .. }) && at > 0),
        }
    }

    /// The index of the blocks of `self` followed by those of `next`.
    fn then(&self, next: &Index) -> Self {
        Self {
            cacheable: self.cacheable || next.cacheable,
            results: self.results || next.results,
            summary: self.summary || next.summary,
            images: self.images + next.images,
            image_data: self.image_data + next.image_data,
            blocks: self.blocks.saturating_add(next.blocks),
            notices: self.notices.or(next.notices),
            effort: next.effort.or(self.effort),
            says_something: self.says_something || next.says_something,
            system_blocks: self.system_blocks || next.system_blocks,
            options_misplaced: self.options_misplaced || next.options_misplaced,
            calls: self.calls.iter().chain(&next.calls).cloned().collect(),
            references: self
                .references
                .iter()
                .chain(&next.references)
                .cloned()
                .collect(),
        }
    }
}

/// The id of a `tool_use` block and its name, ready to be written in a JSON body.
#[derive(Clone)]
pub(crate) struct ToolCall {
    id: Box<str>,
    quoted_name: Bytes,
}

impl ToolCall {
    fn new(id: &str, name: &str) -> Self {
        let quoted = serde_json::to_vec(name).expect("a string is JSON");
        Self {
            id: id.into(),
            quoted_name: Bytes::from(quoted),
        }
    }

    pub(crate) fn id(&self) -> &str {
        &self.id
    }

    /// The name as a JSON string, quotes included.
    pub(crate) fn quoted_name(&self) -> &Bytes {
        &self.quoted_name
    }
}

/// A message with its serialization, made together: the bytes are the ones of the message, which
/// is the contract the history relies on to journal and send the bytes instead of serializing
/// again.
pub struct Recorded {
    shared: SharedMessage,
    message: Message,
}

impl Recorded {
    pub fn new(message: Message) -> Self {
        Self {
            shared: SharedMessage::new(&message),
            message,
        }
    }

    /// A message from the blocks a journal holds as JSON. The text is kept as it is, sent as it
    /// is, but must be an array of known blocks: what does not parse is an error here and not
    /// later.
    pub fn parse(role: Role, json: String) -> Result<Self, serde_json::Error> {
        let content: Vec<ContentBlock> = serde_json::from_str(&json)?;
        Ok(Self {
            shared: SharedMessage::made(role, json, Index::of(&content)),
            message: Message { role, content },
        })
    }

    pub fn role(&self) -> Role {
        self.message.role
    }

    pub fn message(&self) -> &Message {
        &self.message
    }

    pub fn shared(&self) -> &SharedMessage {
        &self.shared
    }

    pub fn into_shared(self) -> SharedMessage {
        self.shared
    }

    pub fn into_message(self) -> Message {
        self.message
    }

    /// Without the blocks `unwanted` picks. A message that has none keeps its bytes; `None` when
    /// no block is left.
    pub fn without(mut self, unwanted: impl Fn(&ContentBlock) -> bool) -> Option<Self> {
        if !self.message.content.iter().any(&unwanted) {
            return (!self.message.content.is_empty()).then_some(self);
        }
        self.message.content.retain(|block| !unwanted(block));
        (!self.message.content.is_empty()).then(|| Self::new(self.message))
    }
}

impl SharedMessage {
    pub fn new(message: &Message) -> Self {
        let content = serde_json::to_value(&message.content)
            .and_then(|blocks| serde_json::to_string(&canonical(blocks)))
            .expect("content blocks serialize");
        Self::made(message.role, content, Index::of(&message.content))
    }

    fn made(role: Role, content: String, mut index: Index) -> Self {
        // The API takes no `cache_control` on a system message of the conversation.
        index.cacheable &= role != Role::System;
        Self(Arc::new(Inner {
            role,
            content: content.into_boxed_str(),
            index,
            wire: WireCache::default(),
            json: OnceLock::new(),
            cache_points: Default::default(),
        }))
    }

    /// The message as a JSON object (`role` and `content`), parsed once for as long as the message
    /// lives. A body that must change a block of it works on a clone.
    pub(crate) fn json(&self) -> &Value {
        self.0.json.get_or_init(|| json!(self.message()))
    }

    pub fn role(&self) -> Role {
        self.0.role
    }

    /// The blocks as a JSON array.
    pub fn content_json(&self) -> &str {
        &self.0.content
    }

    /// The typed form, parsed from the bytes.
    pub fn message(&self) -> Message {
        Message {
            role: self.0.role,
            // The bytes were made from blocks, or parsed as blocks, when the message was made.
            content: serde_json::from_str(&self.0.content).expect("the content was validated"),
        }
    }

    /// This message followed by the blocks of `next`, of the same role, without parsing either.
    pub fn joined(&self, next: &SharedMessage) -> SharedMessage {
        debug_assert_eq!(
            self.0.role, next.0.role,
            "only messages of one role are joined"
        );
        let (head, tail) = (elements(&self.0.content), elements(&next.0.content));
        let content = match (head.is_empty(), tail.is_empty()) {
            (true, _) => next.0.content.to_string(),
            (_, true) => self.0.content.to_string(),
            _ => format!("[{head},{tail}]"),
        };
        Self::made(self.0.role, content, self.0.index.then(&next.0.index))
    }

    /// Whether the message holds a `tool_use` block.
    pub fn calls_tools(&self) -> bool {
        !self.0.index.calls.is_empty()
    }

    /// Whether the message holds a `tool_result` block.
    pub fn has_tool_results(&self) -> bool {
        self.0.index.results
    }

    /// The effort the message puts in force, when it is a system message that does.
    pub fn effort(&self) -> Option<Effort> {
        self.0.index.effort
    }

    /// Whether the message has more to say than a change of effort: text, tools or a lifetime.
    pub fn says_something(&self) -> bool {
        self.0.index.says_something
    }

    /// Whether the message holds a block that only a system message may hold.
    pub fn holds_system_blocks(&self) -> bool {
        self.0.index.system_blocks
    }

    /// Whether a `MessageOptions` block is anywhere but first, or there are two: the message is
    /// not one the API takes.
    pub fn options_misplaced(&self) -> bool {
        self.0.index.options_misplaced
    }

    /// What the message uses of the betas of the system messages.
    pub(crate) fn notices(&self) -> NoticeUse {
        self.0.index.notices
    }

    /// How many images the message weighs: its `image` blocks and those of its tool results, a
    /// PDF a tool read whole counting for several.
    pub fn image_count(&self) -> u64 {
        self.0.index.images
    }

    /// The length of the base64 text of the images and documents of the message: what its bytes weigh more
    /// than their share of the context, which an image counts by its pixels and not by its text.
    pub fn image_data_len(&self) -> u64 {
        self.0.index.image_data
    }

    /// The ids of the `tool_use` blocks of the message, in order.
    pub fn tool_call_ids(&self) -> impl Iterator<Item = &str> {
        self.0.index.calls.iter().map(ToolCall::id)
    }

    /// The blocks as a chunk of a body, sharing the bytes.
    pub(crate) fn content_bytes(&self) -> Bytes {
        Bytes::from_owner(Content(self.clone()))
    }

    /// The blocks as three chunks of a body, sharing the bytes: `member` (a JSON object member and
    /// its comma) is written first in the block `anchor` names, and is the middle chunk. A message
    /// with no such block comes whole in the first chunk, the others empty. Nothing is copied or
    /// serialized again.
    pub(crate) fn content_with(&self, anchor: Anchor, member: &'static [u8]) -> [Bytes; 3] {
        let content = self.content_bytes();
        match self.cache_point(anchor) {
            Some(brace) => [
                content.slice(..=brace),
                Bytes::from_static(member),
                content.slice(brace + 1..),
            ],
            None => [content, Bytes::new(), Bytes::new()],
        }
    }

    /// The offset of the `{` of the block `anchor` names, whatever the spacing or the key order of
    /// the text, which is kept as it is.
    fn cache_point(&self, anchor: Anchor) -> Option<usize> {
        let point = &self.0.cache_points[anchor as usize];
        *point.get_or_init(|| {
            let content = &*self.0.content;
            element_ranges(content)
                .into_iter()
                .rev()
                .find(|range| {
                    Probe::of(&content[range.clone()]).is_some_and(|probe| anchor.names(&probe))
                })
                .map(|range| range.start)
        })
    }

    /// Whether a block of the message is a compaction summary the API will read: the summary the
    /// API wrote at its threshold ([`ContentBlock::Compaction`] with a content), which makes it
    /// ignore what precedes it.
    pub fn has_summary(&self) -> bool {
        self.0.index.summary
    }

    /// The message in `format`: the translation kept when it was made in that format, otherwise
    /// a new one, which replaces the kept one.
    pub(crate) fn wire<F: WireFormat>(&self, format: &F) -> Arc<Translation> {
        self.0
            .wire
            .get_or_make(format, || format.translate(&self.message()))
    }

    /// Whether a block of the message can carry a `cache_control`.
    pub(crate) fn has_cacheable_block(&self) -> bool {
        self.0.index.cacheable
    }

    /// Whether an image is among the blocks of the message.
    pub(crate) fn has_images(&self) -> bool {
        self.0.index.images > 0
    }

    /// How many blocks the message has.
    pub(crate) fn block_count(&self) -> u32 {
        self.0.index.blocks
    }

    pub(crate) fn tool_calls(&self) -> &[ToolCall] {
        &self.0.index.calls
    }

    /// The names of the tools the `tool_reference` blocks of the message point at.
    pub(crate) fn references(&self) -> &[Box<str>] {
        &self.0.index.references
    }
}

/// What is between the brackets of a JSON array, spaces around it left out.
fn elements(array: &str) -> &str {
    array
        .trim()
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .expect("the content is an array")
        .trim()
}

impl From<Message> for SharedMessage {
    fn from(message: Message) -> Self {
        Self::new(&message)
    }
}

impl PartialEq for SharedMessage {
    fn eq(&self, other: &Self) -> bool {
        self.0.role == other.0.role && self.0.content == other.0.content
    }
}

impl fmt::Debug for SharedMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SharedMessage")
            .field("role", &self.0.role)
            .field("content", &&*self.0.content)
            .finish()
    }
}

/// What decides whether a block can carry a `cache_control`, read from its text.
#[derive(Deserialize)]
struct Probe<'a> {
    #[serde(rename = "type", borrow)]
    kind: Cow<'a, str>,
    #[serde(default, borrow)]
    text: Option<Cow<'a, str>>,
    /// Only whether there is a `content`, as it is a string or blocks according to the block:
    /// `null` for a compaction that wrote no summary.
    #[serde(default)]
    content: Option<IgnoredAny>,
}

impl<'a> Probe<'a> {
    fn of(block: &'a str) -> Option<Self> {
        serde_json::from_str(block).ok()
    }

    /// As [`Index`] counts it: thinking blocks cannot, and neither can empty text.
    fn carries(&self) -> bool {
        match &*self.kind {
            "text" => self.text.as_deref().is_some_and(|text| !text.is_empty()),
            "tool_use" | "tool_result" => true,
            _ => false,
        }
    }

    /// As [`Index`] counts it: a compaction that wrote its summary.
    fn is_summary(&self) -> bool {
        &*self.kind == "compaction" && self.content.is_some()
    }
}

struct Content(SharedMessage);

impl AsRef<[u8]> for Content {
    fn as_ref(&self) -> &[u8] {
        self.0.0.content.as_bytes()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn text(role: Role, text: &str) -> Message {
        Message {
            role,
            content: vec![ContentBlock::Text { text: text.into() }],
        }
    }

    #[test]
    fn the_index_knows_the_images_and_the_blocks_of_a_message() {
        let with = SharedMessage::new(&Message {
            role: Role::User,
            content: vec![
                ContentBlock::Text { text: "a".into() },
                ContentBlock::Image {
                    source: crate::ImageSource::base64("image/png", b"AA"),
                },
            ],
        });
        assert!(with.has_images());
        assert_eq!(with.block_count(), 2);

        let plain = SharedMessage::new(&text(Role::User, r#"{"type":"image"}"#));
        assert!(
            !plain.has_images(),
            "an image named in a text is escaped there"
        );
        assert_eq!(plain.block_count(), 1);

        let joined = plain.joined(&with);
        assert!(joined.has_images());
        assert_eq!(joined.block_count(), 3);
    }

    fn assistant_call(id: &str, name: &str) -> Message {
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: id.into(),
                name: name.into(),
                input: json!({ "b": 1, "a": 2 }),
            }],
        }
    }

    fn parsed(role: Role, json: &str) -> SharedMessage {
        Recorded::parse(role, json.to_owned())
            .expect("a valid row")
            .into_shared()
    }

    fn ids(message: &SharedMessage) -> Vec<&str> {
        message.tool_call_ids().collect()
    }

    #[test]
    fn the_index_is_read_from_the_typed_blocks() {
        let made = SharedMessage::new(&assistant_call("t1", "Read"));
        assert!(made.calls_tools());
        assert_eq!(ids(&made), ["t1"]);
        assert_eq!(&made.tool_calls()[0].quoted_name()[..], br#""Read""#);

        let quoted = SharedMessage::new(&assistant_call("t2", "we\"ird"));
        assert_eq!(&quoted.tool_calls()[0].quoted_name()[..], br#""we\"ird""#);

        let plain = SharedMessage::new(&text(Role::Assistant, r#""type":"tool_use""#));
        assert!(
            !plain.calls_tools(),
            "a text that looks like a call is not one"
        );
        assert!(plain.references().is_empty());
        assert!(!plain.has_tool_results());
    }

    #[test]
    fn a_result_is_read_from_the_blocks_not_from_a_text_that_quotes_one() {
        let result = ContentBlock::ToolResult {
            tool_use_id: "t1".into(),
            content: ToolContent::Text("ok".into()),
            is_error: false,
        };
        let answer = SharedMessage::new(&Message {
            role: Role::User,
            content: vec![result],
        });
        assert!(answer.has_tool_results());
        let quoted = SharedMessage::new(&text(Role::User, r#""type":"tool_result""#));
        assert!(!quoted.has_tool_results());
        assert!(
            answer
                .joined(&SharedMessage::new(&text(Role::User, "more")))
                .has_tool_results()
        );
    }

    #[test]
    fn the_json_form_is_the_message_and_is_made_once() {
        let message = SharedMessage::new(&text(Role::User, "a"));

        let json = message.json();

        assert_eq!(
            *json,
            json!({"role": "user", "content": [{"type": "text", "text": "a"}]})
        );
        assert!(
            std::ptr::eq(json, message.clone().json()),
            "shared by clones"
        );
    }

    fn written(message: &SharedMessage) -> String {
        written_at(message, Anchor::LastBlock)
    }

    fn written_at(message: &SharedMessage, anchor: Anchor) -> String {
        let chunks = message.content_with(anchor, br#""cache_control":{"type":"ephemeral"},"#);
        chunks
            .iter()
            .map(|chunk| std::str::from_utf8(chunk).unwrap())
            .collect()
    }

    #[test]
    fn the_member_goes_in_the_last_block_that_can_carry_it_whatever_the_spacing() {
        let spaced = parsed(
            Role::User,
            r#" [ {"type" : "text", "text":"a } \" {"} ,
                 {"thinking":"t","type":"thinking","signature":"s"},
                 {"text":"","type":"text"} ] "#,
        );
        let value: Value = serde_json::from_str(&written(&spaced)).unwrap();
        assert_eq!(value[0]["cache_control"], json!({ "type": "ephemeral" }));
        assert!(value[1].get("cache_control").is_none());
        assert!(value[2].get("cache_control").is_none());
        assert_eq!(value[0]["text"], "a } \" {");

        let canonical = SharedMessage::new(&assistant_call("t1", "Read"));
        let value: Value = serde_json::from_str(&written(&canonical)).unwrap();
        assert_eq!(value[0]["cache_control"], json!({ "type": "ephemeral" }));
        assert_eq!(value[0]["input"], json!({ "a": 2, "b": 1 }));
    }

    #[test]
    fn a_message_with_no_block_that_can_carry_it_comes_whole() {
        let thinking = parsed(
            Role::Assistant,
            r#"[{"signature":"s","thinking":"t","type":"thinking"}]"#,
        );
        for anchor in [Anchor::LastBlock, Anchor::Summary] {
            let [whole, member, rest] = thinking.content_with(anchor, b"x");
            assert_eq!(&whole[..], thinking.content_json().as_bytes());
            assert!(member.is_empty() && rest.is_empty());
        }
    }

    #[test]
    fn the_summary_is_the_compaction_block_that_wrote_one_and_not_the_last_block() {
        let summary = SharedMessage::new(&Message {
            role: Role::Assistant,
            content: vec![
                ContentBlock::Compaction {
                    content: Some("the work so far".into()),
                },
                ContentBlock::Text {
                    text: "go on".into(),
                },
                ContentBlock::ToolUse {
                    id: "t1".into(),
                    name: "Read".into(),
                    input: json!({}),
                },
            ],
        });
        assert!(summary.has_summary());
        let value: Value = serde_json::from_str(&written_at(&summary, Anchor::Summary)).unwrap();
        assert_eq!(value[0]["cache_control"], json!({ "type": "ephemeral" }));
        assert!(value[1].get("cache_control").is_none());
        assert!(value[2].get("cache_control").is_none());
        let value: Value = serde_json::from_str(&written(&summary)).unwrap();
        assert!(value[0].get("cache_control").is_none());
        assert!(value[2].get("cache_control").is_some());

        let empty = parsed(Role::Assistant, r#"[{"content":null,"type":"compaction"}]"#);
        assert!(!empty.has_summary());
        let result = parsed(
            Role::User,
            r#"[{"content":[{"text":"a","type":"text"}],"tool_use_id":"t","type":"tool_result"}]"#,
        );
        assert!(!result.has_summary());
        let value: Value = serde_json::from_str(&written(&result)).unwrap();
        assert!(value[0].get("cache_control").is_some(), "{value}");
    }

    #[test]
    fn the_references_are_those_of_the_tool_result_blocks() {
        let message = SharedMessage::new(&Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: "t1".into(),
                content: ToolContent::Blocks(vec![
                    ResultBlock::ToolReference {
                        tool_name: "Grep".into(),
                    },
                    ResultBlock::Text { text: "x".into() },
                ]),
                is_error: false,
            }],
        });
        assert_eq!(message.references(), [Box::<str>::from("Grep")]);
    }

    #[test]
    fn the_images_and_documents_of_tool_results_are_weighed_as_images() {
        let message = SharedMessage::new(&Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: "t1".into(),
                content: ToolContent::Blocks(vec![
                    ResultBlock::Image {
                        source: crate::ImageSource::base64("image/png", b"abc"),
                    },
                    ResultBlock::Document {
                        source: crate::DocumentSource::pdf(b"%PDF"),
                    },
                ]),
                is_error: false,
            }],
        });
        assert_eq!(message.image_count(), 1 + DOCUMENT_IMAGES);
        assert_eq!(message.image_data_len(), 4 + 8);
        let json: Value = serde_json::from_str(message.content_json()).unwrap();
        assert_eq!(
            json[0]["content"][1],
            json!({
                "type": "document",
                "source": { "type": "base64", "media_type": "application/pdf", "data": "JVBERg==" },
            })
        );
    }

    #[test]
    fn a_spaced_row_is_indexed_and_kept_as_it_is() {
        let row = "[\n  { \"type\" : \"tool_use\", \"id\": \"t1\", \"name\": \"Read\", \"input\": {} }\n]";
        let recorded = Recorded::parse(Role::Assistant, row.to_owned()).unwrap();

        let shared = recorded.shared();
        assert_eq!(shared.content_json(), row);
        assert!(shared.calls_tools());
        assert_eq!(ids(shared), ["t1"]);
        assert_eq!(recorded.message().content.len(), 1);
        assert_eq!(shared.message(), *recorded.message());
    }

    #[test]
    fn what_does_not_parse_is_an_error_at_the_boundary() {
        for row in [
            "not json",
            "{}",
            r#"[{"type":"hologram"}]"#,
            r#"[{"type":"text"}]"#,
            r#"[{"type":"text","text":"x"}] tail"#,
        ] {
            assert!(
                Recorded::parse(Role::User, row.to_owned()).is_err(),
                "{row}"
            );
        }
    }

    #[test]
    fn joined_blocks_are_valid_json_whatever_the_spacing() {
        let one = r#"{"type":"text","text":"a"}"#;
        let two = r#"{"type":"tool_use","id":"t1","name":"Read","input":{}}"#;
        let spaced = [
            format!("[ {one} ]"),
            format!("[\n{one}\n]"),
            format!("\n[{one}]\n"),
        ];
        let others = [
            format!("[\n  {two}\n]"),
            format!("[ {two} , {one} ]"),
            "[ ]".to_owned(),
            "[\n]".to_owned(),
            "[]".to_owned(),
        ];
        for head in &spaced {
            for tail in &others {
                let (head, tail) = (parsed(Role::Assistant, head), parsed(Role::Assistant, tail));
                let joined = head.joined(&tail);
                let blocks: Vec<ContentBlock> = serde_json::from_str(joined.content_json())
                    .unwrap_or_else(|error| panic!("{}: {error}", joined.content_json()));
                assert_eq!(
                    blocks.len(),
                    head.message().content.len() + tail.message().content.len()
                );
                assert_eq!(joined.message().content, blocks);
                let mut expected = ids(&head);
                expected.extend(ids(&tail));
                assert_eq!(ids(&joined), expected, "{}", joined.content_json());
            }
        }
    }

    #[test]
    fn joining_empty_arrays_gives_an_empty_array() {
        let empty = parsed(Role::User, "[ ]");
        let joined = empty.joined(&parsed(Role::User, "[\n]"));
        assert_eq!(
            serde_json::from_str::<Value>(joined.content_json()).unwrap(),
            json!([])
        );
    }

    #[test]
    fn canonical_messages_join_as_before() {
        let a = SharedMessage::new(&text(Role::User, "a"));
        let b = SharedMessage::new(&text(Role::User, "b"));
        assert_eq!(
            a.joined(&b).content_json(),
            r#"[{"text":"a","type":"text"},{"text":"b","type":"text"}]"#
        );
    }

    #[test]
    fn without_keeps_the_bytes_of_a_message_it_does_not_change() {
        let recorded = Recorded::new(text(Role::User, "a"));
        let bytes = recorded.shared().content_json().as_ptr();
        let kept = recorded.without(|_| false).expect("left as it is");
        assert!(std::ptr::eq(kept.shared().content_json().as_ptr(), bytes));

        let mut mixed = text(Role::User, "a");
        mixed.content.push(ContentBlock::Text { text: " ".into() });
        let trimmed = Recorded::new(mixed)
            .without(|block| matches!(block, ContentBlock::Text { text } if text.trim().is_empty()))
            .expect("one block is left");
        assert_eq!(trimmed.message().content.len(), 1);
        assert_eq!(trimmed.shared().message(), *trimmed.message());

        assert!(
            Recorded::new(text(Role::User, "a"))
                .without(|_| true)
                .is_none()
        );
    }
}
