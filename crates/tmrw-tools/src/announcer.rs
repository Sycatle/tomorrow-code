//! The names of the deferred tools, told to the model as they arrive: Claude Code 2.1.330's
//! `deferred_tools_delta`. The model knows what it can load with `ToolSearch` without a schema in
//! the cached prefix.

use std::collections::BTreeSet;
use std::sync::Arc;

use crate::DeferredTools;
use crate::tool_search::NAME as TOOL_SEARCH;

/// Claude Code's lead line, before one name per line.
const NEWLY_AVAILABLE: &str = "The following deferred tools are now available via ToolSearch. \
    Their schemas are NOT loaded \u{2014} calling them directly will fail with \
    InputValidationError. Use ToolSearch with query \"select:<name>[,<name>...]\" to load tool \
    schemas before calling them:";

/// The deferred tools of one conversation that its model has been told of. Each call to
/// [`Self::news`] names those that joined since, once.
pub struct DeferredAnnouncer {
    set: DeferredTools,
    keep: Arc<dyn Fn(&str) -> bool + Send + Sync>,
    told: BTreeSet<String>,
    /// The version of the set last looked at: no tool has joined while it holds.
    seen: Option<u64>,
}

impl DeferredAnnouncer {
    /// Tells of the tools of `set` that `keep` lets through, as the conversation's registry offers
    /// them.
    pub fn new(set: DeferredTools, keep: impl Fn(&str) -> bool + Send + Sync + 'static) -> Self {
        Self {
            set,
            keep: Arc::new(keep),
            told: BTreeSet::new(),
            seen: None,
        }
    }

    /// Takes up `text`, a notice the conversation was given before: the tools it names are not
    /// told again.
    pub fn recall(&mut self, text: &str) {
        for part in text.split(NEWLY_AVAILABLE).skip(1) {
            let names = part.lines().skip(1).take_while(|line| !line.is_empty());
            self.told.extend(names.map(str::to_owned));
        }
    }

    /// The notice for the tools that joined since the last call, if any.
    pub fn news(&mut self) -> Option<String> {
        let version = self.set.version();
        if self.seen == Some(version) || !(self.keep)(TOOL_SEARCH) {
            return None;
        }
        self.seen = Some(version);
        let new = self
            .set
            .names(|name| (self.keep)(name) && !self.told.contains(name));
        if new.is_empty() {
            return None;
        }
        let notice = format!("{NEWLY_AVAILABLE}\n{}", new.join("\n"));
        self.told.extend(new);
        Some(notice)
    }
}

#[cfg(test)]
mod tests {
    use futures::future::BoxFuture;
    use serde_json::{Value, json};
    use tmrw_provider::ToolSpec;

    use super::*;
    use crate::Tool;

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

    #[test]
    fn the_tools_are_told_once_as_they_join_in_claude_code_s_words() {
        let set = DeferredTools::default();
        let mut announcer = DeferredAnnouncer::new(set.clone(), |_| true);
        assert_eq!(announcer.news(), None, "nothing to tell");

        set.add([tool("mcp__b__x"), tool("Monitor")]);
        assert_eq!(
            announcer.news().unwrap(),
            "The following deferred tools are now available via ToolSearch. Their schemas are \
             NOT loaded \u{2014} calling them directly will fail with InputValidationError. Use \
             ToolSearch with query \"select:<name>[,<name>...]\" to load tool schemas before \
             calling them:\nMonitor\nmcp__b__x"
        );
        assert_eq!(announcer.news(), None, "told once");

        set.add([tool("mcp__a__y")]);
        assert!(announcer.news().unwrap().ends_with(":\nmcp__a__y"));
    }

    #[test]
    fn a_tool_the_conversation_does_not_offer_is_not_told_nor_any_without_the_search() {
        let set = DeferredTools::default();
        set.add([tool("mcp__a__x"), tool("mcp__b__y")]);
        let mut narrowed = DeferredAnnouncer::new(set.clone(), |name| name != "mcp__b__y");
        assert!(narrowed.news().unwrap().ends_with(":\nmcp__a__x"));

        let mut unsearchable = DeferredAnnouncer::new(set, |name| name != TOOL_SEARCH);
        assert_eq!(unsearchable.news(), None, "the tools are listed up front");
    }

    #[test]
    fn a_resumed_conversation_is_told_only_what_its_past_did_not_name() {
        let set = DeferredTools::default();
        set.add([tool("mcp__a__x")]);
        let mut first = DeferredAnnouncer::new(set.clone(), |_| true);
        let told = format!("Plan mode is off.\n\n{}", first.news().unwrap());

        set.add([tool("mcp__a__y")]);
        let mut resumed = DeferredAnnouncer::new(set, |_| true);
        resumed.recall(&told);
        assert!(resumed.news().unwrap().ends_with(":\nmcp__a__y"));
    }
}
