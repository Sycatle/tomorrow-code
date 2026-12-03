//! The `generateContent` request body: history as `contents`, tools as `functionDeclarations`.

use crate::shared::{
    self, Assembly, Body, Canonical, Fragment, FragmentBuilder, Items, Referenced, SharedMessage,
    ToolFormat, ToolNames, Top, WireFormat, canonical,
};
use crate::{ContentBlock, Effort, Message, Request, Role, ToolSpec};
use bytes::Bytes;
use serde_json::{Map, Value, json};

/// Marks a `Thinking` block that carries a Gemini `thoughtSignature`, which follows. Its text,
/// when not empty, is the thought part the signature came on; when empty, the signature belongs
/// to the part that follows the block. A block without the prefix (Anthropic's) is not sent.
pub(crate) const SIGNATURE_PREFIX: &str = "gemini-signature:";
/// What Gemini 3 accepts in place of a signature it did not issue, such as one from a history
/// written by another model.
const SKIP_SIGNATURE: &str = "skip_thought_signature_validator";

/// The body without its history: the `contents` key is the one [`contents`] adds.
pub(crate) fn body(request: &Request) -> Top {
    let model = request.model.to_ascii_lowercase();
    let mut body = json!({});
    if !request.system.is_empty() {
        body["systemInstruction"] = json!({ "parts": [{ "text": request.system }] });
    }
    if request.max_tokens > 0 {
        body["generationConfig"]["maxOutputTokens"] = request.max_tokens.into();
    }
    if let Some(thinking) = thinking_config(&model, request.effort, request.thinking.summaries) {
        body["generationConfig"]["thinkingConfig"] = thinking;
    }
    let tools = request.tools.written(&Tools(Referenced::of(request)));
    Top::from(body).with("tools", tools.as_ref().clone())
}

/// The tools as `functionDeclarations`, the deferred ones only once referenced. The tools a
/// provider runs itself are not sent.
#[derive(Clone, PartialEq)]
struct Tools(Referenced);

impl ToolFormat for Tools {
    type Wire = Option<Canonical>;

    fn write(&self, specs: &[ToolSpec]) -> Option<Canonical> {
        let declarations: Vec<Value> = self
            .0
            .sent(specs)
            .filter(|tool| !tool.is_server())
            .map(|tool| {
                let mut declaration = json!({ "name": tool.name, "description": tool.description });
                if let Some(parameters) = project(&sanitize(&tool.input_schema)) {
                    declaration["parameters"] = parameters;
                }
                declaration
            })
            .collect();
        (!declarations.is_empty())
            .then(|| json!({ "functionDeclarations": declarations }))
            .and_then(|tools| shared::array(vec![tools]))
    }
}

/// Gemini 2.5, 3 and 4 think, and show a summary of it when asked to.
pub(crate) fn thinks(model: &str) -> bool {
    let model = model.to_ascii_lowercase();
    ["gemini-2.5", "gemini-3", "gemini-4"]
        .iter()
        .any(|family| model.contains(family))
}

/// Gemini 2.5 takes a budget of thinking tokens; Gemini 3 and 4 take a level, and Gemini 4
/// refuses a `thinkingBudget` (HTTP 400), so it never gets one. Both cap at what the model has.
fn thinking_config(model: &str, effort: Option<Effort>, summaries: bool) -> Option<Value> {
    if !thinks(model) {
        return None;
    }
    let mut config = json!({ "includeThoughts": summaries });
    let Some(effort) = effort else {
        return Some(config);
    };
    if model.contains("gemini-3") || model.contains("gemini-4") {
        // `medium` is accepted by every level-based model but the retired `gemini-3-pro`
        // (https://ai.google.dev/gemini-api/docs/thinking, seen 2026-11-29). `xhigh` exists on
        // Gemini 4 Neon and Hydrogen only, and is documented for the Interactions API, so the
        // top effort stays `high` here.
        let level = match (effort, model.contains("gemini-3-pro")) {
            (Effort::Low, _) => "low",
            (Effort::Medium, false) => "medium",
            _ => "high",
        };
        config["thinkingLevel"] = level.into();
        return Some(config);
    }
    let cap = if model.contains("pro") {
        32_768
    } else {
        24_576
    };
    let budget: u32 = match effort {
        Effort::Low => 1_024,
        Effort::Medium => 8_192,
        Effort::High => 24_576,
        Effort::XHigh | Effort::Max => 32_768,
    };
    config["thinkingBudget"] = budget.min(cap).into();
    Some(config)
}

/// `body` with the history as its `contents`.
pub(crate) fn with_contents(body: Top, request: &Request) -> Body {
    Body::new(body, "contents", |body| contents(request, body))
}

/// The history as `contents`. The API wants roles to alternate: consecutive messages of one role
/// are one content.
pub(crate) fn contents(request: &Request, body: &mut Body) {
    let format = Contents {
        v3: request.model.to_ascii_lowercase().contains("gemini-3"),
    };
    let history = request
        .messages
        .prefix(&format, None, request.messages.len());
    body.runs(&history.runs);
    if let Some(open) = history.carry.open {
        body.item(closed(open));
    }
}

/// The content of `role` made of `parts`, as the pieces of one element.
fn closed((role, parts): (Role, Vec<Bytes>)) -> impl Iterator<Item = Bytes> {
    [Bytes::from_static(br#"{"parts":["#)]
        .into_iter()
        .chain(parts)
        .chain([Bytes::from_static(match role {
            // A system message has no part: it never opens a content.
            Role::User | Role::System => br#"],"role":"user"}"#,
            Role::Assistant => br#"],"role":"model"}"#,
        })])
}

/// The Gemini way of writing a message; Gemini 3 wants a signature on the first call of a turn.
struct Contents {
    v3: bool,
}

/// What `Contents` carries from one message to the next, from the first one of the range.
#[derive(Clone, Default)]
pub(crate) struct Carry {
    /// The content still open: its role and its parts, which the next message of the same role
    /// continues. It is as long as the run of messages of one role, one in a history the session
    /// keeps.
    open: Option<(Role, Vec<Bytes>)>,
    /// The calls of the messages written so far, to name the results that answer them.
    names: ToolNames,
}

impl Carry {
    /// Writes `message` after the ones carried: its parts continue the open content when the role
    /// is the same, otherwise the open content is done and a new one opens.
    fn write(&mut self, made: &Fragment, role: Role, items: &mut Items) {
        // A tool result is named after the call it answers, which an earlier message made.
        let pieces = made.pieces(&self.names);
        match &mut self.open {
            Some((open, parts)) if *open == role => {
                parts.push(Bytes::from_static(b","));
                parts.extend(pieces);
            }
            open => {
                if let Some(done) = open.replace((role, pieces.collect())) {
                    items.item(closed(done));
                }
            }
        }
    }
}

impl Assembly for Contents {
    type Variant = <Self as WireFormat>::Variant;
    type Carry = Carry;

    fn variant(&self) -> Self::Variant {
        WireFormat::variant(self)
    }

    fn add(&self, message: &SharedMessage, carry: &mut Carry, items: &mut Items) {
        let made = message.wire(self);
        if !made.is_empty() {
            carry.write(&made, message.role(), items);
        }
        carry.names.learn(message);
    }
}

impl WireFormat for Contents {
    type Variant = bool;

    fn variant(&self) -> bool {
        self.v3
    }

    fn translate(&self, message: &Message) -> Fragment {
        parts(message, self.v3)
    }
}

/// A message as Gemini parts, comma-separated. The function name of a tool result is a hole: it
/// is the name of the call the result answers, which another message holds.
fn parts(message: &Message, gemini_3: bool) -> Fragment {
    let mut out = FragmentBuilder::default();
    // The system messages of the middle of a conversation are Anthropic's.
    if message.role == Role::System {
        return out.finish();
    }
    let mut first = true;
    let mut separate = |out: &mut FragmentBuilder| {
        if !std::mem::take(&mut first) {
            out.text(",");
        }
    };
    // A signature whose block had no text: it goes on the next part.
    let mut pending: Option<&str> = None;
    let mut needs_skip = gemini_3 && message.role == Role::Assistant;
    for block in &message.content {
        let mut part = match block {
            ContentBlock::Text { text, .. } if !text.is_empty() => json!({ "text": text }),
            ContentBlock::Image { source } => json!({
                "inlineData": { "mimeType": source.media_type(), "data": source.data() },
            }),
            ContentBlock::Thinking {
                thinking,
                signature,
            } => {
                let Some(signature) = signature.strip_prefix(SIGNATURE_PREFIX) else {
                    continue;
                };
                if thinking.is_empty() {
                    pending = Some(signature);
                    continue;
                }
                json!({ "text": thinking, "thought": true, "thoughtSignature": signature })
            }
            ContentBlock::ToolUse { name, input, .. } => {
                json!({ "functionCall": { "name": name, "args": input } })
            }
            ContentBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
            } => {
                // Keys sorted: `functionResponse` before `thoughtSignature`, `name` before
                // `response`.
                let response =
                    json!({ if *is_error { "error" } else { "output" }: content.text() });
                separate(&mut out);
                out.text(r#"{"functionResponse":{"name":"#)
                    .tool_name(tool_use_id)
                    .text(&format!(r#","response":{response}}}"#));
                if let Some(signature) = pending.take() {
                    out.text(&format!(
                        r#","thoughtSignature":{}"#,
                        Value::from(signature)
                    ));
                }
                out.text("}");
                continue;
            }
            _ => continue,
        };
        if let Some(signature) = pending.take() {
            part["thoughtSignature"] = signature.into();
        }
        if part.get("functionCall").is_some() && part.get("thoughtSignature").is_none() {
            if needs_skip {
                part["thoughtSignature"] = SKIP_SIGNATURE.into();
            }
            needs_skip = false;
        }
        separate(&mut out);
        out.text(&canonical(part).to_string());
    }
    out.finish()
}

const INTENT_KEYS: [&str; 14] = [
    "type",
    "properties",
    "items",
    "prefixItems",
    "enum",
    "const",
    "$ref",
    "additionalProperties",
    "patternProperties",
    "required",
    "not",
    "if",
    "then",
    "else",
];

fn has_combiner(schema: &Value) -> bool {
    ["anyOf", "oneOf", "allOf"]
        .iter()
        .any(|key| schema[key].is_array())
}

fn has_intent(schema: &Value) -> bool {
    schema.as_object().is_some_and(|object| {
        has_combiner(schema) || INTENT_KEYS.iter().any(|key| object.contains_key(*key))
    })
}

/// Repairs the shapes Gemini rejects: numeric enums, a `required` that names a property that is
/// not there, an array with no `items`, `properties` on a scalar.
pub(crate) fn sanitize(schema: &Value) -> Value {
    let object = match schema {
        Value::Object(object) => object,
        Value::Array(items) => return Value::Array(items.iter().map(sanitize).collect()),
        other => return other.clone(),
    };
    let mut result: Map<String, Value> = object
        .iter()
        .map(|(key, value)| match (key.as_str(), value) {
            ("enum", Value::Array(values)) => (
                key.clone(),
                values
                    .iter()
                    .map(|value| match value {
                        Value::String(text) => text.clone(),
                        other => other.to_string(),
                    })
                    .collect(),
            ),
            _ => (key.clone(), sanitize(value)),
        })
        .collect();
    let kind = result
        .get("type")
        .and_then(Value::as_str)
        .map(str::to_owned);
    if result.get("enum").is_some_and(Value::is_array)
        && matches!(kind.as_deref(), Some("integer" | "number"))
    {
        result.insert("type".into(), "string".into());
    }
    if kind.as_deref() == Some("object")
        && let (Some(Value::Object(properties)), Some(Value::Array(required))) =
            (result.get("properties"), result.get("required"))
    {
        let kept: Vec<Value> = required
            .iter()
            .filter(|field| {
                field
                    .as_str()
                    .is_some_and(|name| properties.contains_key(name))
            })
            .cloned()
            .collect();
        result.insert("required".into(), kept.into());
    }
    let combiner = has_combiner(&Value::Object(result.clone()));
    if kind.as_deref() == Some("array") && !combiner {
        let items = result.remove("items").unwrap_or_else(|| json!({}));
        let items = match has_intent(&items) {
            true => items,
            false => {
                let mut items = items.as_object().cloned().unwrap_or_default();
                items.insert("type".into(), "string".into());
                Value::Object(items)
            }
        };
        result.insert("items".into(), items);
    }
    if matches!(kind.as_deref(), Some(kind) if kind != "object") && !combiner {
        result.remove("properties");
        result.remove("required");
    }
    Value::Object(result)
}

/// The subset of JSON Schema Gemini accepts. `None` for an object with nothing in it, which
/// Gemini refuses to receive.
pub(crate) fn project(schema: &Value) -> Option<Value> {
    let object = schema.as_object()?;
    let kind = object.get("type");
    let empty_object = kind.is_some_and(|kind| kind == "object")
        && object
            .get("properties")
            .and_then(Value::as_object)
            .is_none_or(Map::is_empty)
        && !object
            .get("additionalProperties")
            .is_some_and(|value| value.as_bool().unwrap_or(true));
    if empty_object {
        return None;
    }
    let types: Vec<&str> = match kind {
        Some(Value::Array(kinds)) => kinds.iter().filter_map(Value::as_str).collect(),
        Some(Value::String(kind)) => vec![kind.as_str()],
        _ => Vec::new(),
    };
    let nullable = kind.is_some_and(Value::is_array) && types.contains(&"null");
    let mut result = Map::new();
    let mut put = |key: &str, value: Option<Value>| {
        if let Some(value) = value {
            result.insert(key.into(), value);
        }
    };
    put("description", object.get("description").cloned());
    put("required", object.get("required").cloned());
    // Gemini knows `enum` and `date-time` for a string, and the width of a number.
    let format = object
        .get("format")
        .and_then(Value::as_str)
        .filter(
            |format| match types.iter().find(|kind| **kind != "null").copied() {
                Some("string") => matches!(*format, "enum" | "date-time"),
                Some("integer") => matches!(*format, "int32" | "int64"),
                Some("number") => matches!(*format, "float" | "double"),
                _ => false,
            },
        );
    put("format", format.map(Value::from));
    put(
        "type",
        types
            .iter()
            .find(|kind| **kind != "null")
            .map(|kind| Value::from(*kind)),
    );
    put("nullable", nullable.then_some(Value::Bool(true)));
    put(
        "enum",
        object
            .get("const")
            .map(|constant| json!([constant]))
            .or_else(|| object.get("enum").cloned()),
    );
    put(
        "properties",
        object
            .get("properties")
            .and_then(Value::as_object)
            .map(|properties| {
                properties
                    .iter()
                    .filter_map(|(name, value)| Some((name.clone(), project(value)?)))
                    .collect()
            }),
    );
    put(
        "items",
        match object.get("items") {
            Some(Value::Array(items)) => Some(items.iter().filter_map(project).collect()),
            Some(items) => project(items),
            None => None,
        },
    );
    for key in ["allOf", "anyOf", "oneOf"] {
        put(
            key,
            object
                .get(key)
                .and_then(Value::as_array)
                .map(|items| items.iter().filter_map(project).collect()),
        );
    }
    put("minLength", object.get("minLength").cloned());
    Some(Value::Object(result))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SharedMessage, ToolContent};

    /// The ids of a conversation may repeat: a result takes the name of the last call of its id
    /// before it, not the name of a later call.
    #[test]
    fn a_result_is_named_after_the_last_earlier_call_of_its_id() {
        let call = |name: &str| Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: "t1".into(),
                name: name.into(),
                input: json!({}),
            }],
        };
        let result = Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: "t1".into(),
                content: ToolContent::Text("ok".into()),
                is_error: false,
            }],
        };
        let request = Request {
            messages: [
                call("Read"),
                result.clone(),
                call("Grep"),
                result.clone(),
                result,
            ]
            .iter()
            .map(SharedMessage::new)
            .collect(),
            ..Request::default()
        };

        let body = Body::new(json!({}), "contents", |body| contents(&request, body));
        let sent: Value = serde_json::from_str(&body.text()).unwrap();
        let names: Vec<&str> = sent["contents"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|content| content["parts"].as_array().unwrap())
            .filter_map(|part| part["functionResponse"]["name"].as_str())
            .collect();
        assert_eq!(names, ["Read", "Grep", "Grep"]);
    }

    #[test]
    fn a_schema_is_projected_to_what_gemini_accepts() {
        let schema = json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "type": "object",
            "additionalProperties": false,
            "required": ["path", "ghost"],
            "properties": {
                "path": { "type": "string", "description": "where", "format": "uri" },
                "mode": { "type": "integer", "enum": [1, 2] },
                "note": { "type": ["string", "null"] },
                "kind": { "const": "file" },
                "tags": { "type": "array" },
                "empty": { "type": "object", "properties": {} },
                "age": { "type": "number", "format": "double", "properties": { "x": {} } }
            }
        });
        assert_eq!(
            project(&sanitize(&schema)).unwrap(),
            json!({
                "type": "object",
                "required": ["path"],
                "properties": {
                    "path": { "type": "string", "description": "where" },
                    "mode": { "type": "string", "enum": ["1", "2"] },
                    "note": { "type": "string", "nullable": true },
                    "kind": { "enum": ["file"] },
                    "tags": { "type": "array", "items": { "type": "string" } },
                    "age": { "type": "number", "format": "double" }
                }
            })
        );
    }

    #[test]
    fn a_tool_without_parameters_has_no_parameters_field() {
        assert_eq!(
            project(&sanitize(&json!({ "type": "object", "properties": {} }))),
            None
        );
    }

    #[test]
    fn thinking_follows_the_family_and_is_capped() {
        let config = |model: &str, effort| thinking_config(model, effort, true);
        assert_eq!(config("gemini-2.0-flash", Some(Effort::High)), None);
        assert_eq!(
            config("gemini-2.5-flash", None),
            Some(json!({ "includeThoughts": true }))
        );
        assert_eq!(
            config("gemini-2.5-flash", Some(Effort::Max)).unwrap()["thinkingBudget"],
            24_576
        );
        assert_eq!(
            config("gemini-2.5-pro", Some(Effort::Max)).unwrap()["thinkingBudget"],
            32_768
        );
        assert_eq!(
            config("gemini-3-pro-preview", Some(Effort::Medium)).unwrap()["thinkingLevel"],
            "high"
        );
        for model in ["gemini-3-flash-preview", "gemini-3.1-pro-preview"] {
            assert_eq!(
                config(model, Some(Effort::Medium)).unwrap()["thinkingLevel"],
                "medium",
                "{model}"
            );
        }
    }

    #[test]
    fn gemini_4_thinks_with_a_level_and_never_a_budget() {
        assert!(thinks("gemini-4-carbon"));
        for model in ["gemini-4-carbon", "gemini-4-argon", "gemini-4-neon"] {
            for (effort, level) in [
                (Effort::Low, "low"),
                (Effort::Medium, "medium"),
                (Effort::High, "high"),
                (Effort::Max, "high"),
            ] {
                let config = thinking_config(model, Some(effort), true).unwrap();
                assert_eq!(config["thinkingLevel"], level, "{model}");
                assert!(config.get("thinkingBudget").is_none(), "{model}");
            }
        }
        assert_eq!(
            thinking_config("gemini-4-neon", None, true),
            Some(json!({ "includeThoughts": true }))
        );
    }
}
