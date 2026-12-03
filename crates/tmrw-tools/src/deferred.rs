//! The deferred tools of a session: a set that grows while the session runs, as MCP servers
//! answer one after the other in the background.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, PoisonError, RwLock};

use tmrw_provider::ToolSpec;

use crate::Tool;

/// The tools the model finds with `ToolSearch` and calls by name. Every registry of a session,
/// and those of its subagents, reads the same set. A tool joins it with [`Self::add`]; none ever
/// leaves, but those of a source that went away are withdrawn ([`Self::withdraw`]) until it comes
/// back, and the tools are kept by name, so that the order of the requests does not depend on
/// which server answered first.
///
/// Its specs go last in a request, marked `defer_loading`, after the cache breakpoint: a tool that
/// arrives late changes nothing of the cached prefix. [`Self::version`] tells a reader that keeps
/// the specs when to read them again.
#[derive(Clone, Default)]
pub struct DeferredTools(Arc<Shared>);

struct Shared {
    tools: RwLock<Vec<(String, Arc<dyn Tool>)>>,
    /// The name prefixes of the tools withdrawn: their source went away.
    withdrawn: RwLock<Vec<String>>,
    /// The set this one lies over ([`DeferredTools::layer`]): its tools are read here too, after
    /// those of this set on a shared name.
    base: Option<DeferredTools>,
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
            withdrawn: RwLock::default(),
            base: None,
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

    /// Withdraws the tools whose names begin with one of `prefixes`, and only those: a source that
    /// went away (an MCP server disconnected) takes its tools with it until it comes back.
    pub fn withdraw(&self, mut prefixes: Vec<String>) {
        prefixes.sort();
        let mut withdrawn = self
            .0
            .withdrawn
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        if *withdrawn != prefixes {
            *withdrawn = prefixes;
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

    /// A new set over this one: it reads the tools of this set, as they come, beside its own,
    /// which this set never sees.
    pub fn layer(&self) -> Self {
        Self(Arc::new(Shared {
            base: Some(self.clone()),
            upfront_chars: self.0.upfront_chars,
            ..Shared::default()
        }))
    }

    /// The tools of the set and of those under it, by name.
    fn read<R>(&self, read: impl FnOnce(&[(String, Arc<dyn Tool>)]) -> R) -> R {
        let own = self.0.tools.read().unwrap_or_else(PoisonError::into_inner);
        let whole = self
            .0
            .withdrawn
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .is_empty();
        match &self.0.base {
            None if whole => read(&own),
            _ => {
                drop(own);
                read(&self.layered())
            }
        }
    }

    /// The tools of the set, then those of the sets under it on the names it does not hold.
    fn layered(&self) -> Vec<(String, Arc<dyn Tool>)> {
        let withdrawn = self
            .0
            .withdrawn
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let mut all: Vec<_> = self
            .0
            .tools
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|(name, _)| !withdrawn.iter().any(|prefix| name.starts_with(prefix)))
            .cloned()
            .collect();
        let Some(base) = &self.0.base else {
            return all;
        };
        for (name, tool) in base.layered() {
            if let Err(at) = all.binary_search_by(|(known, _)| known.as_str().cmp(&name)) {
                all.insert(at, (name, tool));
            }
        }
        all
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
            || self.0.base.as_ref().is_some_and(Self::is_open)
    }

    /// Whether the set lies over another ([`Self::layer`]) and still expects tools of its own.
    pub(crate) fn awaits_own(&self) -> bool {
        self.0.base.is_some() && self.0.expected.load(Ordering::SeqCst) > 0
    }

    /// Whether a tool `keep` lets through is in the set.
    pub(crate) fn any(&self, keep: impl Fn(&str) -> bool) -> bool {
        self.read(|tools| tools.iter().any(|(name, _)| keep(name)))
    }

    /// Changes with every tool added.
    pub fn version(&self) -> u64 {
        let base = self.0.base.as_ref().map_or(0, Self::version);
        self.0.version.load(Ordering::SeqCst) + base
    }

    /// The names of the tools `keep` lets through, in the order of [`Self::specs`].
    pub(crate) fn names(&self, keep: impl Fn(&str) -> bool) -> Vec<String> {
        self.read(|tools| {
            tools
                .iter()
                .filter(|(name, _)| keep(name))
                .map(|(name, _)| name.clone())
                .collect()
        })
    }

    /// The specs of the tools `keep` lets through, marked `defer_loading`, by name.
    pub(crate) fn specs(&self, keep: impl Fn(&str) -> bool) -> Vec<ToolSpec> {
        self.read(|tools| {
            tools
                .iter()
                .filter(|(name, _)| keep(name))
                .map(|(_, tool)| ToolSpec {
                    defer_loading: true,
                    ..tool.spec()
                })
                .collect()
        })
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

    /// The tools `keep` lets through, by name.
    pub(crate) fn tools(&self, keep: impl Fn(&str) -> bool) -> Vec<Arc<dyn Tool>> {
        self.read(|tools| {
            tools
                .iter()
                .filter(|(name, _)| keep(name))
                .map(|(_, tool)| tool.clone())
                .collect()
        })
    }

    pub(crate) fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        let withdrawn = self
            .0
            .withdrawn
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .any(|prefix| name.starts_with(prefix));
        let own = if withdrawn {
            None
        } else {
            let set = self.0.tools.read().unwrap_or_else(PoisonError::into_inner);
            set.binary_search_by(|(known, _)| known.as_str().cmp(name))
                .ok()
                .map(|at| set[at].1.clone())
        };
        own.or_else(|| self.0.base.as_ref()?.get(name))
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
    fn a_layer_reads_the_set_under_it_which_never_sees_the_layer() {
        let set = DeferredTools::default();
        set.add([tool("b")]);
        let layer = set.layer();
        let before = layer.version();
        layer.add([tool("c")]);
        set.add([tool("a")]);

        assert_eq!(names(&layer), ["a", "b", "c"]);
        assert_eq!(names(&set), ["a", "b"]);
        assert!(layer.get("a").is_some() && layer.get("c").is_some());
        assert!(set.get("c").is_none());
        assert!(layer.version() > before + 1, "both additions move it");
    }

    #[test]
    fn withdrawn_tools_leave_until_their_source_comes_back() {
        let set = DeferredTools::default();
        set.add([tool("mcp__a__x"), tool("mcp__b__y")]);
        let before = set.version();
        set.withdraw(vec!["mcp__a__".into()]);
        assert_eq!(names(&set), ["mcp__b__y"]);
        assert!(set.get("mcp__a__x").is_none());
        assert_ne!(set.version(), before);

        set.withdraw(Vec::new());
        assert_eq!(names(&set), ["mcp__a__x", "mcp__b__y"]);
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
