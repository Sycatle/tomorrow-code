//! Tool permissions for a headless run: nobody can answer a prompt, so a tool is either allowed
//! up front or refused, as in `claude -p`.

use futures::future::BoxFuture;
use serde_json::Value;
use tmrw_provider::ToolSpec;
use tmrw_tools::Tool;

use crate::cli::PermissionMode;

/// Start of the `tool_result` of a refused call; the run loop recognizes refusals by it.
pub const DENIED_PREFIX: &str = "Permission denied:";

/// Tools that never change anything, allowed without a rule.
const READ_ONLY: [&str; 3] = ["Read", "Grep", "Glob"];

#[derive(Debug, Clone, PartialEq, Eq)]
struct Rule {
    tool: String,
    /// The part in parentheses, e.g. `git log:*` in `Bash(git log:*)`.
    specifier: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Permissions {
    mode: PermissionMode,
    allow: Vec<Rule>,
    deny: Vec<Rule>,
}

impl Permissions {
    pub fn new(mode: PermissionMode, allowed: &[String], disallowed: &[String]) -> Self {
        Self {
            mode,
            allow: parse_rules(allowed),
            deny: parse_rules(disallowed),
        }
    }

    /// `Ok` lets the call run; `Err` is the content of the refusing `tool_result`.
    pub fn check(&self, tool: &str, input: &Value) -> Result<(), String> {
        if self.deny.iter().any(|rule| rule.denies(tool, input)) {
            return Err(format!(
                "{DENIED_PREFIX} {tool} is disallowed by --disallowedTools."
            ));
        }
        let allowed = match self.mode {
            PermissionMode::BypassPermissions | PermissionMode::AcceptEdits => true,
            _ => {
                READ_ONLY.contains(&tool) || self.allow.iter().any(|rule| rule.allows(tool, input))
            }
        };
        if allowed {
            return Ok(());
        }
        Err(format!(
            "{DENIED_PREFIX} {tool} needs approval and headless mode cannot ask. \
             Allow it with --allowedTools or --permission-mode bypassPermissions."
        ))
    }
}

/// Wraps a tool so that every call goes through [`Permissions::check`].
pub struct Guarded {
    inner: Box<dyn Tool>,
    permissions: Permissions,
}

impl Guarded {
    pub fn new(inner: impl Tool + 'static, permissions: &Permissions) -> Self {
        Self {
            inner: Box::new(inner),
            permissions: permissions.clone(),
        }
    }
}

impl Tool for Guarded {
    fn spec(&self) -> ToolSpec {
        self.inner.spec()
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        match self.permissions.check(&self.inner.spec().name, &input) {
            Ok(()) => self.inner.call(input),
            Err(refusal) => Box::pin(async move { Err(refusal) }),
        }
    }
}

/// Splits `--allowedTools` values on commas and whitespace outside parentheses, so that
/// `Bash(git log:*), Read` gives two rules and `Bash(git log:*)` stays whole.
fn parse_rules(values: &[String]) -> Vec<Rule> {
    values
        .iter()
        .flat_map(|value| split_outside_parens(value))
        .map(|entry| match entry.split_once('(') {
            Some((tool, rest)) => Rule {
                tool: tool.trim().to_string(),
                specifier: Some(rest.strip_suffix(')').unwrap_or(rest).to_string()),
            },
            None => Rule {
                tool: entry,
                specifier: None,
            },
        })
        .collect()
}

fn split_outside_parens(value: &str) -> Vec<String> {
    let mut entries = vec![String::new()];
    let mut depth = 0usize;
    for ch in value.chars() {
        match ch {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ',' | ' ' | '\t' | '\n' if depth == 0 => {
                entries.push(String::new());
                continue;
            }
            _ => {}
        }
        entries.last_mut().expect("never empty").push(ch);
    }
    entries.retain(|entry| !entry.is_empty());
    entries
}

impl Rule {
    fn allows(&self, tool: &str, input: &Value) -> bool {
        if self.tool != tool {
            return false;
        }
        let Some(specifier) = &self.specifier else {
            return true;
        };
        // Only Bash command specifiers are evaluated; any other specifier allows nothing.
        let Some(command) = bash_command(tool, input) else {
            return false;
        };
        !is_compound(command) && matches_specifier(specifier, command.trim())
    }

    fn denies(&self, tool: &str, input: &Value) -> bool {
        if self.tool != tool {
            return false;
        }
        let Some(specifier) = &self.specifier else {
            return true;
        };
        // A deny rule that cannot be evaluated denies the whole tool rather than nothing.
        let Some(command) = bash_command(tool, input) else {
            return true;
        };
        command
            .split(['\n', ';', '|', '&'])
            .any(|segment| matches_specifier(specifier, segment.trim()))
    }
}

fn bash_command<'a>(tool: &str, input: &'a Value) -> Option<&'a str> {
    if tool != "Bash" {
        return None;
    }
    input.get("command")?.as_str()
}

/// Commands chaining or substituting others, which a prefix rule cannot vouch for.
fn is_compound(command: &str) -> bool {
    command.contains(['\n', ';', '|', '&', '`', '$', '<', '>'])
}

/// `git log:*` is a prefix on word boundaries, a `*` elsewhere is a wildcard, anything else must
/// match exactly.
fn matches_specifier(specifier: &str, command: &str) -> bool {
    if let Some(prefix) = specifier.strip_suffix(":*") {
        return command == prefix
            || command
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with(' '));
    }
    wildcard(specifier, command)
}

fn wildcard(pattern: &str, text: &str) -> bool {
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or_default();
    let Some(mut rest) = text.strip_prefix(first) else {
        return false;
    };
    let mut parts = parts.peekable();
    while let Some(part) = parts.next() {
        if parts.peek().is_none() {
            return rest.ends_with(part);
        }
        match rest.find(part) {
            Some(at) => rest = &rest[at + part.len()..],
            None => return false,
        }
    }
    rest.is_empty()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn permissions(mode: PermissionMode, allow: &[&str], deny: &[&str]) -> Permissions {
        let owned = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        Permissions::new(mode, &owned(allow), &owned(deny))
    }

    fn bash(command: &str) -> Value {
        json!({ "command": command })
    }

    #[test]
    fn rules_split_on_commas_and_spaces_outside_parentheses() {
        let rules = parse_rules(&["Bash(git log:*), Read Grep".into(), "Edit".into()]);
        let tools = rules.iter().map(|r| r.tool.as_str()).collect::<Vec<_>>();
        assert_eq!(tools, ["Bash", "Read", "Grep", "Edit"]);
        assert_eq!(rules[0].specifier.as_deref(), Some("git log:*"));
        let spaced = parse_rules(&["Bash(git *) Edit".into()]);
        assert_eq!(spaced[0].specifier.as_deref(), Some("git *"));
        assert_eq!(spaced.len(), 2);
    }

    #[test]
    fn default_mode_allows_read_only_tools_and_refuses_the_rest() {
        let p = permissions(PermissionMode::Default, &[], &[]);
        assert!(p.check("Read", &json!({})).is_ok());
        assert!(p.check("Glob", &json!({})).is_ok());
        let refusal = p.check("Bash", &bash("ls")).unwrap_err();
        assert!(refusal.starts_with(DENIED_PREFIX), "{refusal}");
    }

    #[test]
    fn allowed_tools_open_a_tool_or_a_command_prefix() {
        let p = permissions(PermissionMode::Default, &["Bash(git log:*)"], &[]);
        assert!(p.check("Bash", &bash("git log")).is_ok());
        assert!(p.check("Bash", &bash("git log --oneline -3")).is_ok());
        assert!(p.check("Bash", &bash("git logger")).is_err());
        assert!(p.check("Bash", &bash("git push")).is_err());
        assert!(p.check("Bash", &bash("git log && rm -rf x")).is_err());
        assert!(p.check("Bash", &bash("git log $(rm x)")).is_err());
        let whole = permissions(PermissionMode::Default, &["Bash"], &[]);
        assert!(whole.check("Bash", &bash("anything")).is_ok());
    }

    #[test]
    fn wildcards_match_inside_a_command() {
        let p = permissions(PermissionMode::Default, &["Bash(npm run *)"], &[]);
        assert!(p.check("Bash", &bash("npm run build")).is_ok());
        assert!(p.check("Bash", &bash("npm install")).is_err());
        let exact = permissions(PermissionMode::Default, &["Bash(make test)"], &[]);
        assert!(exact.check("Bash", &bash("make test")).is_ok());
        assert!(exact.check("Bash", &bash("make test2")).is_err());
    }

    #[test]
    fn disallowed_tools_win_over_every_mode_and_allow_rule() {
        let p = permissions(
            PermissionMode::BypassPermissions,
            &["Bash"],
            &["Bash(rm:*)", "Read"],
        );
        assert!(p.check("Bash", &bash("ls")).is_ok());
        assert!(p.check("Bash", &bash("rm -rf x")).is_err());
        assert!(p.check("Bash", &bash("ls && rm -rf x")).is_err());
        assert!(p.check("Read", &json!({})).is_err());
    }

    #[test]
    fn an_unevaluable_deny_specifier_denies_the_whole_tool() {
        let p = permissions(PermissionMode::BypassPermissions, &[], &["Read(./.env)"]);
        assert!(p.check("Read", &json!({ "file_path": "a" })).is_err());
    }

    #[test]
    fn accept_edits_and_bypass_allow_every_tool() {
        for mode in [
            PermissionMode::AcceptEdits,
            PermissionMode::BypassPermissions,
        ] {
            assert!(
                permissions(mode, &[], &[])
                    .check("Bash", &bash("rm x"))
                    .is_ok()
            );
        }
        for mode in [
            PermissionMode::Plan,
            PermissionMode::DontAsk,
            PermissionMode::Auto,
            PermissionMode::Manual,
        ] {
            assert!(
                permissions(mode, &[], &[])
                    .check("Bash", &bash("ls"))
                    .is_err()
            );
        }
    }
}
