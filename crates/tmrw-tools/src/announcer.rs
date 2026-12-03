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

/// Claude Code's lead line when a server's tools are told as one row, `mcp__x__* (42)`.
const SHORTENED: &str = "The following deferred tools are available via ToolSearch. Their \
    schemas are NOT loaded. This list is shortened to save room: a row such as \
    mcp__claude_ai_Slack__* (42) stands for 42 tools of that server, and their names are not \
    shown. This list does not show all that you can do. Before you answer from memory, or say \
    that a thing does not exist or cannot be done, on a matter that such a server may cover, \
    search that server's tools. To search, use ToolSearch with a word of the server's name that \
    other servers do not share, after a +, and then words for what you need, such as query \
    \"+slack send message\". Query \"mcp__claude_ai_Slack__\" alone gives that server's first \
    tools. A query cannot hold the *. For a tool whose full name you know, use query \
    \"select:<name>[,<name>...]\". Load a tool's schema before you call it. The tools are:";

/// Past this many tools of one server in a notice, Claude Code names the server, not its tools.
const SERVER_ROW_AFTER: usize = 30;

/// Claude Code's ending for the tools that left.
const NOT_SEARCHED: &str = "Do not search for them \u{2014} ToolSearch will return no match";

/// The deferred tools of one conversation that its model has been told of. Each call to
/// [`Self::news`] names those that joined since, once, and those that left.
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
    /// told again. A server told as one row is not taken up: its tools are told by name.
    pub fn recall(&mut self, text: &str) {
        for part in text.split(NEWLY_AVAILABLE).skip(1) {
            let names = part.lines().skip(1).take_while(|line| !line.is_empty());
            self.told.extend(names.map(str::to_owned));
        }
    }

    /// The conversation's past was summarized (a compaction, a new chapter): the notices it held
    /// are gone, and every tool is told again at the next call.
    pub fn forget(&mut self) {
        self.told.clear();
        self.seen = None;
    }

    /// The notice for the tools that joined or left since the last call, if any.
    pub fn news(&mut self) -> Option<String> {
        let version = self.set.version();
        if self.seen == Some(version) || !(self.keep)(TOOL_SEARCH) {
            return None;
        }
        self.seen = Some(version);
        let now = self.set.names(|name| (self.keep)(name));
        let new: Vec<String> = now
            .iter()
            .filter(|name| !self.told.contains(*name))
            .cloned()
            .collect();
        let gone: Vec<String> = self
            .told
            .iter()
            .filter(|name| now.binary_search(name).is_err())
            .cloned()
            .collect();
        let mut parts = Vec::new();
        if !new.is_empty() {
            let rows = server_rows(&new);
            let lead = if rows.len() < new.len() {
                SHORTENED
            } else {
                NEWLY_AVAILABLE
            };
            parts.push(format!("{lead}\n{}", rows.join("\n")));
        }
        let (mcp, other): (Vec<String>, Vec<String>) = gone
            .iter()
            .cloned()
            .partition(|name| name.starts_with("mcp__"));
        if mcp.len() > SERVER_ROW_AFTER {
            parts.push(format!(
                "{} deferred tools are no longer available (MCP server disconnected): {}. \
                 {NOT_SEARCHED}.",
                mcp.len(),
                counted(&mcp)
            ));
        } else if !mcp.is_empty() {
            parts.push(format!(
                "The following deferred tools are no longer available (their MCP server \
                 disconnected). {NOT_SEARCHED}:\n{}",
                mcp.join("\n")
            ));
        }
        if !other.is_empty() {
            parts.push(format!(
                "The following deferred tools are no longer available in this session. \
                 {NOT_SEARCHED}:\n{}",
                other.join("\n")
            ));
        }
        for name in &gone {
            self.told.remove(name);
        }
        self.told.extend(new);
        (!parts.is_empty()).then(|| parts.join("\n\n"))
    }
}

/// The server of an MCP tool, `mcp__x`.
fn server(name: &str) -> Option<&str> {
    let rest = name.strip_prefix("mcp__")?;
    let end = rest.find("__").map_or(name.len(), |at| at + "mcp__".len());
    Some(&name[..end])
}

/// `names`, sorted, with the tools of a server that brings more than [`SERVER_ROW_AFTER`] as one
/// row, `mcp__x__* (42)`, as Claude Code lists them.
fn server_rows(names: &[String]) -> Vec<String> {
    let mut counts = std::collections::BTreeMap::<&str, usize>::new();
    for server in names.iter().filter_map(|name| server(name)) {
        *counts.entry(server).or_default() += 1;
    }
    let mut rows: Vec<String> = Vec::new();
    for name in names {
        let row = match server(name).map(|server| (server, counts[server])) {
            Some((server, count)) if count > SERVER_ROW_AFTER => format!("{server}__* ({count})"),
            _ => name.clone(),
        };
        if !rows.contains(&row) {
            rows.push(row);
        }
    }
    rows
}

/// The tools of each server as one entry, `mcp__x__* (3)`, by name, comma separated.
fn counted(names: &[String]) -> String {
    let mut counts = std::collections::BTreeMap::<String, usize>::new();
    for name in names {
        let key = server(name).map_or_else(|| name.clone(), |server| format!("{server}__*"));
        *counts.entry(key).or_default() += 1;
    }
    counts
        .into_iter()
        .map(|(key, count)| {
            if count > 1 {
                format!("{key} ({count})")
            } else {
                key
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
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
    fn a_big_server_is_one_row_and_the_tools_that_leave_are_told() {
        let set = DeferredTools::default();
        let names: Vec<&'static str> = (0..31)
            .map(|i| &*Box::leak(format!("mcp__big__t{i:02}").into_boxed_str()))
            .collect();
        set.add(names.iter().map(|name| tool(name)));
        set.add([tool("mcp__small__x")]);
        let mut announcer = DeferredAnnouncer::new(set.clone(), |_| true);
        let notice = announcer.news().unwrap();
        assert!(notice.starts_with(SHORTENED), "{notice}");
        assert!(
            notice.ends_with(":\nmcp__big__* (31)\nmcp__small__x"),
            "{notice}"
        );

        set.withdraw(vec!["mcp__small__".into()]);
        assert_eq!(
            announcer.news().unwrap(),
            "The following deferred tools are no longer available (their MCP server \
             disconnected). Do not search for them \u{2014} ToolSearch will return no \
             match:\nmcp__small__x"
        );

        announcer.forget();
        set.withdraw(vec!["mcp__big__".into()]);
        assert!(
            announcer.news().unwrap().ends_with(":\nmcp__small__x"),
            "told again"
        );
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
