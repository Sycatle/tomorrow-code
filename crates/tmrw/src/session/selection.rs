//! Which tools the model is shown: `--tools` chooses the built-in ones, and a bare name in
//! `--disallowedTools` (`Bash`, `mcp__docs`, not `Bash(rm:*)`) takes a tool out, as in Claude
//! Code. What is taken out is not refused at the call: the model never hears of it.

use tmrw_policy::split_entries;
use tmrw_tools::{StructuredOutput, ToolRegistry};

const MCP_PREFIX: &str = "mcp__";
/// The tool that loads the deferred MCP tools.
const TOOL_SEARCH: &str = "ToolSearch";

/// The tools a session keeps, read from `--tools` and `--disallowedTools`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolSelection {
    /// The built-in tools `--tools` names; `None` keeps them all (no `--tools`, or `default`).
    built_in: Option<Vec<String>>,
    /// The bare names of `--disallowedTools`: a tool, or with `mcp__server` every tool of a
    /// server.
    withheld: Vec<String>,
}

/// What `--restricted` takes out unless `--tools` names it: the tools that run code, and
/// `WebFetch`, as in Claude Code.
const RESTRICTED: [&str; 4] = ["Bash", "PowerShell", "Monitor", "WebFetch"];

impl ToolSelection {
    /// `tools` is the value of `--tools`: `""` for no built-in tool, `default` for all of them, or
    /// names separated by commas or spaces. `disallowed` is the value of `--disallowedTools`.
    pub fn new(tools: Option<&[String]>, disallowed: &[String]) -> Self {
        let built_in = tools
            .map(|values| values.iter().flat_map(|value| split_entries(value)))
            .map(|names| names.collect::<Vec<_>>())
            .filter(|names| !names.iter().any(|name| name == "default"));
        let withheld = disallowed
            .iter()
            .flat_map(|value| split_entries(value))
            .filter(|rule| !rule.contains('('))
            .map(|rule| rule.trim_end_matches("__*").to_owned())
            .collect();
        Self { built_in, withheld }
    }

    /// `--restricted`: the tools that run code and `WebFetch` are withheld, unless `--tools`
    /// names them.
    pub fn restricted(mut self) -> Self {
        let named = |tool: &str| {
            self.built_in
                .as_ref()
                .is_some_and(|names| names.iter().any(|name| name == tool))
        };
        let out = RESTRICTED
            .iter()
            .filter(|tool| !named(tool))
            .map(|tool| (*tool).to_owned())
            .collect::<Vec<_>>();
        self.withheld.extend(out);
        self
    }

    /// Whether the model is shown the tool `name`. `ToolSearch` stays with the MCP tools it
    /// loads, and `StructuredOutput` with `--json-schema`, unless they are named.
    pub fn keeps(&self, name: &str) -> bool {
        let withheld = self.withheld.iter().any(|rule| {
            rule == name
                || (rule.starts_with(MCP_PREFIX)
                    && name
                        .strip_prefix(rule.as_str())
                        .is_some_and(|rest| rest.starts_with("__")))
        });
        let chosen = name.starts_with(MCP_PREFIX)
            || name == TOOL_SEARCH
            || name == StructuredOutput::NAME
            || self
                .built_in
                .as_ref()
                .is_none_or(|names| names.iter().any(|kept| kept == name));
        chosen && !withheld
    }

    /// Takes out of `tools` what the model is not shown, the MCP tools that join later included.
    pub fn apply(&self, tools: &mut ToolRegistry) {
        if self.built_in.is_some() || !self.withheld.is_empty() {
            let selection = self.clone();
            tools.retain(move |name| selection.keeps(name));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selection(tools: Option<&[&str]>, disallowed: &[&str]) -> ToolSelection {
        let owned = |values: &[&str]| values.iter().map(|value| (*value).to_owned()).collect();
        let tools: Option<Vec<String>> = tools.map(owned);
        ToolSelection::new(tools.as_deref(), &owned(disallowed))
    }

    #[test]
    fn without_tools_nor_bare_names_everything_is_kept() {
        let all = selection(None, &["Bash(rm:*)"]);
        assert_eq!(all, ToolSelection::default());
        assert!(all.keeps("Bash") && all.keeps("mcp__docs__search"));
        assert_eq!(selection(Some(&["default"]), &[]), ToolSelection::default());
    }

    #[test]
    fn tools_chooses_the_built_in_tools_and_leaves_the_mcp_ones() {
        let some = selection(Some(&["Bash,Read", "Edit"]), &[]);
        assert!(some.keeps("Bash") && some.keeps("Read") && some.keeps("Edit"));
        assert!(!some.keeps("Write") && !some.keeps("Task"));
        assert!(some.keeps("mcp__docs__search") && some.keeps("ToolSearch"));

        let none = selection(Some(&[""]), &[]);
        assert!(!none.keeps("Read"));
        assert!(none.keeps("mcp__docs__search"));
    }

    #[test]
    fn a_bare_disallowed_name_takes_a_tool_or_a_server_out() {
        let out = selection(None, &["Bash WebFetch(domain:x.com)", "mcp__docs"]);
        assert!(!out.keeps("Bash"));
        assert!(out.keeps("WebFetch") && out.keeps("Read"));
        assert!(!out.keeps("mcp__docs__search"));
        assert!(out.keeps("mcp__docsearch__find"));

        let one = selection(
            Some(&["Bash,Read"]),
            &["Read", "mcp__git__push", "mcp__web__*"],
        );
        assert!(one.keeps("Bash") && !one.keeps("Read"));
        assert!(!one.keeps("mcp__git__push") && one.keeps("mcp__git__log"));
        assert!(!one.keeps("mcp__web__fetch"));
    }

    #[test]
    fn restricted_withholds_the_tools_that_run_code_unless_tools_names_them() {
        let restricted = selection(None, &[]).restricted();
        assert!(!restricted.keeps("Bash") && !restricted.keeps("WebFetch"));
        assert!(restricted.keeps("Read") && restricted.keeps("Edit"));
        let named = selection(Some(&["Bash,Read"]), &[]).restricted();
        assert!(named.keeps("Bash") && !named.keeps("WebFetch"));
    }
}
