//! The deferred tools of a session: a set that grows while the session runs, as MCP servers
//! answer one after the other in the background.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, PoisonError, RwLock};

use tmrw_provider::ToolSpec;

use crate::Tool;

/// The tools the model finds with `ToolSearch` and calls by name. Every registry of a session,
/// and those of its subagents, reads the same set. A tool joins it with [`Self::add`]; none ever
/// leaves, and the tools are kept by name, so that the order of the requests does not depend on
/// which server answered first.
///
/// Its specs go last in a request, marked `defer_loading`, after the cache breakpoint: a tool that
/// arrives late changes nothing of the cached prefix. [`Self::version`] tells a reader that keeps
/// the specs when to read them again.
#[derive(Clone, Default)]
pub struct DeferredTools(Arc<Shared>);

struct Shared {
    tools: RwLock<Vec<(String, Arc<dyn Tool>)>>,
    version: AtomicU64,
    /// The sources that have not answered yet, and may still add tools.
    expected: AtomicUsize,
    /// What the description of a tool keeps when the request lists it up front, without the
    /// search to load it.
    upfront_chars: usize,
}

impl Default for Shared {
    fn default() -> Self {
        Self {
            tools: RwLock::default(),
            version: AtomicU64::default(),
            expected: AtomicUsize::default(),
            upfront_chars: UPFRONT_DESCRIPTION_CHARS,
        }
    }
}

/// Claude Code cuts the description of an MCP tool listed up front here
/// (`CLAUDE_CODE_MAX_MCP_DESCRIPTION_LENGTH`); one the search loads keeps more.
pub const UPFRONT_DESCRIPTION_CHARS: usize = 4_096;

impl DeferredTools {
    /// Adds `tools`; one whose name is already in the set is left out.
    pub fn add(&self, tools: impl IntoIterator<Item = Arc<dyn Tool>>) {
        let mut set = self.0.tools.write().unwrap_or_else(PoisonError::into_inner);
        let before = set.len();
        for tool in tools {
            let name = tool.spec().name;
            if let Err(at) = set.binary_search_by(|(known, _)| known.as_str().cmp(&name)) {
                set.insert(at, (name, tool));
            }
        }
        if set.len() != before {
            self.0.version.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// An empty set whose tools, listed up front, keep `chars` characters of their descriptions
    /// in place of [`UPFRONT_DESCRIPTION_CHARS`].
    pub fn with_upfront_limit(chars: usize) -> Self {
        Self(Arc::new(Shared {
            upfront_chars: chars,
            ..Shared::default()
        }))
    }

    /// `sources` more sources, MCP servers still connecting, will add tools or give up.
    pub fn expect(&self, sources: usize) {
        self.0.expected.fetch_add(sources, Ordering::SeqCst);
    }

    /// A source announced by [`Self::expect`] has answered, with or without tools.
    pub fn answered(&self) {
        let _ = self
            .0
            .expected
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            });
    }

    /// Whether a registry has a reason to offer `ToolSearch`: a tool is there, or one may come.
    pub fn is_open(&self) -> bool {
        self.0.expected.load(Ordering::SeqCst) > 0
            || !self
                .0
                .tools
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .is_empty()
    }

    /// Whether a tool `keep` lets through is in the set.
    pub(crate) fn any(&self, keep: impl Fn(&str) -> bool) -> bool {
        self.0
            .tools
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .any(|(name, _)| keep(name))
    }

    /// Changes with every tool added.
    pub fn version(&self) -> u64 {
        self.0.version.load(Ordering::SeqCst)
    }

    /// The names of the tools `keep` lets through, in the order of [`Self::specs`].
    pub(crate) fn names(&self, keep: impl Fn(&str) -> bool) -> Vec<String> {
        self.0
            .tools
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|(name, _)| keep(name))
            .map(|(name, _)| name.clone())
            .collect()
    }

    /// The specs of the tools `keep` lets through, marked `defer_loading`, by name.
    pub(crate) fn specs(&self, keep: impl Fn(&str) -> bool) -> Vec<ToolSpec> {
        self.0
            .tools
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|(name, _)| keep(name))
            .map(|(_, tool)| ToolSpec {
                defer_loading: true,
                ..tool.spec()
            })
            .collect()
    }

    /// The specs of the tools `keep` lets through, by name, for a request that lists them up
    /// front: without `defer_loading`, their descriptions cut at the upfront limit.
    pub(crate) fn upfront_specs(&self, keep: impl Fn(&str) -> bool) -> Vec<ToolSpec> {
        let chars = self.0.upfront_chars;
        self.specs(keep)
            .into_iter()
            .map(|spec| ToolSpec {
                defer_loading: false,
                description: match spec.description.char_indices().nth(chars) {
                    Some((cut, _)) => spec.description[..cut].to_owned(),
                    None => spec.description,
                },
                ..spec
            })
            .collect()
    }

    pub(crate) fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        let set = self.0.tools.read().unwrap_or_else(PoisonError::into_inner);
        set.binary_search_by(|(known, _)| known.as_str().cmp(name))
            .ok()
            .map(|at| set[at].1.clone())
    }
}

#[cfg(test)]
mod tests {
    use futures::future::BoxFuture;
    use serde_json::{Value, json};

    use super::*;

    struct Named(&'static str);

    impl Tool for Named {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                defer_loading: false,
                name: self.0.into(),
                description: String::new(),
                input_schema: json!({ "type": "object" }),
            }
        }

        fn call(&self, _input: Value) -> BoxFuture<'_, Result<String, String>> {
            Box::pin(async { Ok(String::new()) })
        }
    }

    fn tool(name: &'static str) -> Arc<dyn Tool> {
        Arc::new(Named(name))
    }

    fn names(set: &DeferredTools) -> Vec<String> {
        set.specs(|_| true).into_iter().map(|s| s.name).collect()
    }

    #[test]
    fn tools_are_kept_by_name_whatever_the_order_they_arrive_in() {
        let set = DeferredTools::default();
        set.add([tool("b"), tool("d")]);
        set.add([tool("a"), tool("c")]);

        assert_eq!(names(&set), ["a", "b", "c", "d"]);
        assert!(set.specs(|_| true).iter().all(|spec| spec.defer_loading));
    }

    #[test]
    fn the_version_moves_only_when_a_tool_joins() {
        let set = DeferredTools::default();
        let start = set.version();
        set.add([tool("a")]);
        let added = set.version();
        set.add([tool("a")]);

        assert_ne!(start, added);
        assert_eq!(set.version(), added, "a known name adds nothing");
    }

    #[test]
    fn a_set_is_open_while_a_source_is_expected_or_holds_a_tool() {
        let set = DeferredTools::default();
        assert!(!set.is_open());

        set.expect(1);
        assert!(set.is_open());
        set.answered();
        set.answered();
        assert!(!set.is_open(), "answering more than expected stays at zero");

        set.add([tool("a")]);
        assert!(set.is_open());
    }

    #[test]
    fn a_clone_reads_what_the_other_adds() {
        let set = DeferredTools::default();
        let reader = set.clone();
        set.add([tool("a")]);

        assert!(reader.get("a").is_some());
        assert!(reader.get("b").is_none());
    }
}
