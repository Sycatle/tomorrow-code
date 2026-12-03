use std::any::Any;
use std::fmt;
use std::ops::Deref;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use bytes::Bytes;
use serde::{Serialize, Serializer};
use serde_json::Value;

use super::json::canonical;
use crate::{Request, ToolSpec};

/// How many ways of writing one set of specs are kept: an adapter per session, and a few sets of
/// deferred tools referenced, for the sessions that share the specs.
const KEPT: usize = 8;

/// The tools of a request: the specs, shared by the requests that send them, and what the adapters
/// wrote of them, made the first time and kept with them. A clone shares both. Specs that change
/// are a new value, with nothing written yet: what was written of the old ones never goes out with
/// the new ones.
#[derive(Clone, Default)]
pub struct ToolSpecs(Arc<Inner>);

#[derive(Default)]
struct Inner {
    specs: Box<[ToolSpec]>,
    written: Mutex<Vec<Written>>,
}

/// The tools as one [`ToolFormat`] wrote them, under the format they were written in.
struct Written {
    format: Box<dyn Any + Send + Sync>,
    wire: Arc<dyn Any + Send + Sync>,
}

/// How an adapter writes the tools of a request. Each adapter implements it in its own module. The
/// value is what the writing depends on besides the specs (a breakpoint, the deferred tools the
/// history references): two equal values write alike, and the kept writing is found by it.
pub(crate) trait ToolFormat: Clone + PartialEq + Send + Sync + 'static {
    /// What the adapter keeps of the tools: their bytes, and what it reads from them besides.
    type Wire: Send + Sync + 'static;

    fn write(&self, specs: &[ToolSpec]) -> Self::Wire;
}

impl ToolSpecs {
    /// Whether both are the same specs, which share what was written of them.
    pub fn ptr_eq(this: &Self, other: &Self) -> bool {
        Arc::ptr_eq(&this.0, &other.0)
    }

    /// The tools as `format` writes them, written once and shared by the requests that send them.
    /// They are written outside the lock, so that requests in other formats do not wait on it; two
    /// requests that race on one format may both write, and the first kept is the one both use.
    /// The least recently used format goes when more than [`KEPT`] are.
    pub(crate) fn written<F: ToolFormat>(&self, format: &F) -> Arc<F::Wire> {
        if let Some(wire) = Self::kept(&mut self.lock(), format) {
            return wire;
        }
        let wire = Arc::new(format.write(&self.0.specs));
        let mut written = self.lock();
        if let Some(kept) = Self::kept(&mut written, format) {
            return kept;
        }
        if written.len() == KEPT {
            written.remove(0);
        }
        written.push(Written {
            format: Box::new(format.clone()),
            wire: wire.clone(),
        });
        wire
    }

    fn lock(&self) -> MutexGuard<'_, Vec<Written>> {
        self.0
            .written
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// What `format` wrote, moved to the end of `written` as the most recently used.
    fn kept<F: ToolFormat>(written: &mut Vec<Written>, format: &F) -> Option<Arc<F::Wire>> {
        let at = written
            .iter()
            .position(|kept| kept.format.downcast_ref::<F>() == Some(format))?;
        let kept = written.remove(at);
        let wire = kept.wire.clone();
        written.push(kept);
        // A format of type `F` was written as an `F::Wire`.
        wire.downcast().ok()
    }
}

impl Deref for ToolSpecs {
    type Target = [ToolSpec];

    fn deref(&self) -> &[ToolSpec] {
        &self.0.specs
    }
}

impl From<Vec<ToolSpec>> for ToolSpecs {
    fn from(specs: Vec<ToolSpec>) -> Self {
        Self(Arc::new(Inner {
            specs: specs.into_boxed_slice(),
            written: Mutex::default(),
        }))
    }
}

impl FromIterator<ToolSpec> for ToolSpecs {
    fn from_iter<I: IntoIterator<Item = ToolSpec>>(specs: I) -> Self {
        specs.into_iter().collect::<Vec<_>>().into()
    }
}

impl PartialEq for ToolSpecs {
    fn eq(&self, other: &Self) -> bool {
        Self::ptr_eq(self, other) || self.0.specs == other.0.specs
    }
}

impl fmt::Debug for ToolSpecs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.specs.fmt(f)
    }
}

impl Serialize for ToolSpecs {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.specs.serialize(serializer)
    }
}

/// The deferred tools of a request that its history references (a `tool_reference` names them),
/// by index in its specs: an adapter that has no deferred loading sends those of the deferred
/// tools, and only those.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Referenced(Box<[usize]>);

impl Referenced {
    pub(crate) fn of(request: &Request) -> Self {
        Self(
            request
                .tools
                .iter()
                .enumerate()
                .filter(|(_, tool)| tool.defer_loading && request.messages.references(&tool.name))
                .map(|(index, _)| index)
                .collect(),
        )
    }

    /// The tools of `specs` that go out: those that are not deferred, and the referenced ones.
    pub(crate) fn sent<'a>(&'a self, specs: &'a [ToolSpec]) -> impl Iterator<Item = &'a ToolSpec> {
        specs
            .iter()
            .enumerate()
            .filter(|(index, tool)| !tool.defer_loading || self.0.contains(index))
            .map(|(_, tool)| tool)
    }
}

/// `items` as a JSON array with sorted keys, `None` when there is none.
pub(crate) fn array(items: Vec<Value>) -> Option<Canonical> {
    (!items.is_empty()).then(|| Canonical(Bytes::from(canonical(Value::Array(items)).to_string())))
}

/// JSON text with sorted keys, the only bytes a body takes as they are ([`super::Top::with`]):
/// made by [`array`] alone.
#[derive(Clone)]
pub(crate) struct Canonical(Bytes);

impl Canonical {
    pub(crate) fn bytes(&self) -> &Bytes {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::{
        ContentBlock, Endpoint, Message, OpenAiProvider, ResultBlock, Role, ToolContent, compat,
        gemini,
    };

    fn spec(name: &str, defer_loading: bool) -> ToolSpec {
        ToolSpec {
            name: name.into(),
            description: format!("{name} does things.\nIt quotes \"them\" and uses ü."),
            input_schema: json!({
                "$schema": "http://json-schema.org/draft-07/schema#",
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "where" },
                    "limit": { "type": "integer", "minimum": 1 },
                    "mode": { "enum": ["a", "b"], "default": "a" },
                },
                "required": ["path"],
                "additionalProperties": false,
            }),
            defer_loading,
        }
    }

    /// Client tools, a server tool whose keys sort before `cache_control`, and two deferred tools.
    fn specs() -> ToolSpecs {
        vec![
            spec("Read", false),
            spec("Grep", false),
            ToolSpec::server(
                "WebSearch",
                json!({
                    "type": "web_search_20250305",
                    "name": "web_search",
                    "allowed_domains": ["example.com"],
                }),
            ),
            spec("mcp__a__one", true),
            spec("mcp__a__two", true),
        ]
        .into()
    }

    fn message(role: Role, content: Vec<ContentBlock>) -> crate::SharedMessage {
        Message { role, content }.into()
    }

    /// A request whose history references `mcp__a__one` when `referenced`.
    fn request(tools: ToolSpecs, system: &str, referenced: bool) -> Request {
        let mut messages = vec![message(Role::User, vec![ContentBlock::text("hello")])];
        if referenced {
            messages.push(message(
                Role::Assistant,
                vec![ContentBlock::ToolUse {
                    id: "t1".into(),
                    name: "ToolSearch".into(),
                    input: json!({}),
                }],
            ));
            messages.push(message(
                Role::User,
                vec![ContentBlock::ToolResult {
                    tool_use_id: "t1".into(),
                    content: ToolContent::Blocks(vec![ResultBlock::ToolReference {
                        tool_name: "mcp__a__one".into(),
                    }]),
                    is_error: false,
                }],
            ));
        }
        Request {
            model: "m".into(),
            system: system.into(),
            messages: messages.into(),
            tools,
            max_tokens: 1024,
            ..Request::default()
        }
    }

    /// `text` with the value at `path` replaced by `old`, or removed when `None`, written as the
    /// body used to be: the whole value with sorted keys.
    fn as_before(text: &str, path: &[&str], old: Option<Value>) -> String {
        let mut body: Value = serde_json::from_str(text).expect("the body is JSON");
        let (last, parents) = path.split_last().expect("a path");
        let parent = parents
            .iter()
            .fold(&mut body, |value, key| &mut value[*key]);
        let parent = parent.as_object_mut().expect("an object");
        match old {
            Some(old) => parent.insert((*last).into(), old),
            None => parent.remove(*last),
        };
        canonical(body).to_string()
    }

    /// Every request shape the tools vary with: the history references a deferred tool or not.
    fn each_request(system: &str, check: impl Fn(&Request)) {
        let tools = specs();
        for referenced in [false, true, false] {
            check(&request(tools.clone(), system, referenced));
        }
        check(&request(ToolSpecs::default(), system, false));
    }

    /// The tools the adapters without deferred loading sent, as they chose them before.
    fn sent(request: &Request) -> Vec<&ToolSpec> {
        request
            .tools
            .iter()
            .filter(|tool| !tool.is_server())
            .filter(|tool| !tool.defer_loading || request.messages.references(&tool.name))
            .collect()
    }

    #[test]
    fn the_anthropic_tools_are_the_bytes_the_whole_body_had() {
        for (oauth, system) in [(true, "s"), (false, "s"), (false, "")] {
            each_request(system, |request| {
                let text = crate::anthropic::prepare(request, oauth, &[]).body.text();
                let mut old: Vec<Value> = request.tools.iter().map(ToolSpec::wire).collect();
                if !oauth
                    && system.is_empty()
                    && let Some(last) = old
                        .iter_mut()
                        .rfind(|tool| tool.get("defer_loading").is_none())
                {
                    last["cache_control"] = json!({ "type": "ephemeral", "ttl": "1h" });
                }
                let old = (!old.is_empty()).then_some(Value::Array(old));
                assert_eq!(text, as_before(&text, &["tools"], old));
            });
        }
    }

    #[test]
    fn the_openai_tools_are_the_bytes_the_whole_body_had() {
        let provider = OpenAiProvider::new();
        each_request("s", |request| {
            let text = provider.api_body(request).text();
            let sent = sent(request);
            let old: Vec<Value> = request
                .tools
                .iter()
                .filter_map(|tool| match tool.is_server() {
                    // The search tool of the fixture, in the Responses form.
                    true => Some(json!({
                        "type": "web_search",
                        "filters": { "allowed_domains": ["example.com"] },
                    })),
                    false => sent.iter().any(|kept| kept.name == tool.name).then(|| {
                        let mut parameters = tool.input_schema.clone();
                        parameters.as_object_mut().unwrap().remove("$schema");
                        json!({
                            "type": "function",
                            "name": tool.name,
                            "description": tool.description,
                            "parameters": parameters,
                            "strict": false,
                        })
                    }),
                })
                .collect();
            let old = (!old.is_empty()).then_some(Value::Array(old));
            assert_eq!(text, as_before(&text, &["tools"], old));
        });
    }

    #[test]
    fn the_compat_tools_are_the_bytes_the_whole_body_had() {
        each_request("s", |request| {
            let text = compat::request_body(&Endpoint::default(), "m", request).text();
            let old: Vec<Value> = sent(request)
                .into_iter()
                .map(|tool| {
                    let mut parameters = tool.input_schema.clone();
                    parameters.as_object_mut().unwrap().remove("$schema");
                    json!({
                        "type": "function",
                        "function": {
                            "name": tool.name,
                            "description": tool.description,
                            "parameters": parameters,
                        },
                    })
                })
                .collect();
            let old = (!old.is_empty()).then_some(Value::Array(old));
            assert_eq!(text, as_before(&text, &["tools"], old));
        });
    }

    #[test]
    fn the_gemini_tools_are_the_bytes_the_whole_body_had() {
        use gemini::wire::{project, sanitize};
        each_request("s", |request| {
            let text = gemini::api_key_body(request).text();
            let declarations: Vec<Value> = sent(request)
                .into_iter()
                .map(|tool| {
                    let mut declaration =
                        json!({ "name": tool.name, "description": tool.description });
                    if let Some(parameters) = project(&sanitize(&tool.input_schema)) {
                        declaration["parameters"] = parameters;
                    }
                    declaration
                })
                .collect();
            let old = (!declarations.is_empty())
                .then(|| json!([{ "functionDeclarations": declarations }]));
            assert_eq!(text, as_before(&text, &["tools"], old));
        });
    }

    #[test]
    fn the_tools_are_written_once_per_specs_and_again_for_new_ones() {
        let provider = OpenAiProvider::new();
        let tools = specs();
        let piece_of = |request: &Request| {
            provider
                .api_body(request)
                .chunks()
                .into_iter()
                .max_by_key(Bytes::len)
                .expect("a piece")
        };
        let (first, second) = (
            piece_of(&request(tools.clone(), "s", false)),
            piece_of(&request(tools.clone(), "s", false)),
        );
        assert_eq!(first.as_ptr(), second.as_ptr(), "the bytes are shared");

        let referenced = piece_of(&request(tools.clone(), "s", true));
        assert_ne!(referenced, first, "a referenced deferred tool is sent");
        assert_eq!(
            piece_of(&request(tools.clone(), "s", false)).as_ptr(),
            first.as_ptr(),
            "each set of referenced tools keeps its bytes"
        );

        let mut joined = specs().to_vec();
        joined.push(spec("mcp__b__new", false));
        let longer = piece_of(&request(joined.into(), "s", false));
        assert!(longer.len() > first.len(), "new specs are written anew");
    }

    /// A format that counts its writings.
    #[derive(Clone)]
    struct Counted(usize, Arc<std::sync::atomic::AtomicUsize>);

    impl PartialEq for Counted {
        fn eq(&self, other: &Self) -> bool {
            self.0 == other.0
        }
    }

    impl ToolFormat for Counted {
        type Wire = usize;

        fn write(&self, _: &[ToolSpec]) -> usize {
            self.1.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.0
        }
    }

    #[test]
    fn the_least_recently_used_format_is_the_one_that_goes() {
        let writes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let format = |variant| Counted(variant, writes.clone());
        let count = || writes.load(std::sync::atomic::Ordering::Relaxed);
        let tools = specs();
        tools.written(&format(0));
        for variant in 1..KEPT {
            tools.written(&format(variant));
        }
        assert_eq!(count(), KEPT);
        // Used again, the first is the most recent: the one more pushes out the second.
        assert_eq!(*tools.written(&format(0)), 0);
        tools.written(&format(KEPT));
        assert_eq!(count(), KEPT + 1);
        tools.written(&format(0));
        assert_eq!(count(), KEPT + 1, "kept");
        tools.written(&format(1));
        assert_eq!(count(), KEPT + 2, "written again");
    }
}
