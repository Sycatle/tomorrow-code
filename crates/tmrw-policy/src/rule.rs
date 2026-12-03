//! One permission rule: `Tool` or `Tool(specifier)`.

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::tool::{EditTool, ReadTool, ToolKind};
use crate::wildcard::wildcard;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Behavior {
    Allow,
    Ask,
    Deny,
}

/// Where a rule comes from, in decreasing order of priority.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// `--allowedTools` and `--disallowedTools`.
    Cli,
    /// `.claude/settings.local.json` and `.tmrw/tmrw.local.jsonc`.
    Local,
    /// `.claude/settings.json` and `.tmrw/tmrw.jsonc`.
    Project,
    /// `~/.claude/settings.json`.
    User,
}

impl Source {
    pub(crate) const ALL: [Source; 4] = [Source::Cli, Source::Local, Source::Project, Source::User];

    /// How specific the settings of this source are: a more specific one wins (local, then
    /// project, then user). The command line has its own flags and comes first of all.
    pub(crate) fn specificity(self) -> u8 {
        match self {
            Self::User => 0,
            Self::Project => 1,
            Self::Local => 2,
            Self::Cli => 3,
        }
    }

    /// Whether these settings may loosen the sandbox: the user's own, not a repository's
    /// (`.claude/settings*.json`, `.tmrw/tmrw*.jsonc`), which a clone, a submodule or the model
    /// can write (decision of 2026-12-02).
    pub(crate) fn loosens_sandbox(self) -> bool {
        matches!(self, Self::User | Self::Cli)
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Cli => "the command line",
            Self::Local => "the local settings",
            Self::Project => "the project settings",
            Self::User => "the user settings",
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Rule {
    pub(crate) behavior: Behavior,
    pub(crate) source: Source,
    /// What a leading `/` in a path specifier is relative to.
    pub(crate) anchor: PathBuf,
    pub(crate) tool: String,
    /// Without the whitespace around it.
    pub(crate) specifier: Option<String>,
    pub(crate) text: String,
    /// The settings file that holds the rule: none for the command line, a hook or a skill.
    pub(crate) file: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Match {
    Yes,
    No,
    /// The rule names the tool but cannot be evaluated: a deny or ask rule then covers the whole
    /// tool, and an allow rule covers nothing.
    Unevaluable,
}

/// Input fields that hold what a tool acts on: a `Tool(field:value)` rule cannot target them.
const CONTENT_FIELDS: [&str; 6] = [
    "command",
    "file_path",
    "path",
    "notebook_path",
    "url",
    "filePath",
];

/// Bash parameters a `Bash(param:value)` rule may match; any other `word:` is part of a command.
const BASH_PARAMETERS: [&str; 4] = [
    "run_in_background",
    "dangerouslyDisableSandbox",
    "description",
    "timeout",
];

/// Input fields of `Task` that an `Agent(param:value)` rule may match.
const AGENT_PARAMETERS: [&str; 6] = [
    "model",
    "description",
    "prompt",
    "subagent_type",
    "run_in_background",
    "isolation",
];

impl Rule {
    pub(crate) fn parse(
        behavior: Behavior,
        source: Source,
        anchor: PathBuf,
        text: &str,
    ) -> Option<Self> {
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        let (tool, specifier) = match text.split_once('(') {
            Some((tool, rest)) => (
                tool.trim(),
                Some(rest.strip_suffix(')').unwrap_or(rest).trim().to_string()),
            ),
            None => (text, None),
        };
        Some(Self {
            behavior,
            source,
            anchor,
            tool: tool.to_string(),
            specifier,
            text: text.to_string(),
            file: None,
        })
    }

    /// Whether the rule lets a host be reached with no question: an allow rule of `WebFetch`,
    /// which only the user's settings may hold (decision of 2026-12-02).
    pub(crate) fn opens_hosts(&self) -> bool {
        self.behavior == Behavior::Allow && ToolKind::of(&self.tool) == ToolKind::Web
    }

    /// The rule as read from the settings file `file`.
    pub(crate) fn held_in(self, file: Option<&Path>) -> Self {
        Self {
            file: file.map(Path::to_path_buf),
            ..self
        }
    }

    /// Written as a settings file holds a rule: a tool name (`Bash`, `mcp__server__tool`, `mcp__*`)
    /// and, when there is one, a content closed by its parenthesis. [`Rule::parse`] takes more,
    /// as Claude Code reads a settings file, but a rule a person writes is held to this.
    pub(crate) fn well_formed(&self) -> bool {
        let named = !self.tool.is_empty()
            && self
                .tool
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '*'));
        named && (self.specifier.is_none() || self.text.ends_with(')'))
    }

    /// The rule is about this tool, not looking at what the call does.
    pub(crate) fn names(&self, tool: &str) -> bool {
        let rule = self.tool.as_str();
        let (rule_kind, kind) = (ToolKind::of(rule), ToolKind::of(tool));
        // `Agent` is the new name of `Task`: a rule written with either names both.
        if rule == tool || (rule_kind == ToolKind::Agent && kind == ToolKind::Agent) {
            return true;
        }
        if kind == ToolKind::Mcp {
            return self.names_mcp(tool);
        }
        // A `Bash` rule also judges the script of a `Monitor`, a `Read` rule `Grep` and `Glob`,
        // an `Edit` rule the other edits, as in Claude Code; but a `Tool(param:value)` rule names
        // the tool by its own name: the fields of `Write` are not those of `Edit`.
        let class = match rule_kind {
            ToolKind::Bash => rule == "Bash" && tool == "Monitor",
            ToolKind::Read(ReadTool::Read) => matches!(kind, ToolKind::Read(_)),
            ToolKind::Edit(EditTool::Edit) => matches!(kind, ToolKind::Edit(_)),
            _ => {
                return rule.contains('*')
                    && self.behavior != Behavior::Allow
                    && wildcard(rule, tool);
            }
        };
        class && self.parameter().is_none()
    }

    /// The rule is `Read`, which also covers `Grep` and `Glob`.
    pub(crate) fn is_read_rule(&self) -> bool {
        ToolKind::of(&self.tool) == ToolKind::Read(ReadTool::Read)
    }

    fn names_mcp(&self, tool: &str) -> bool {
        let rule = self.tool.as_str();
        if rule.contains('*') {
            // An allow glob must name a server: `mcp__srv__*`, never `*` or `mcp__*`.
            let anchored = rule
                .strip_prefix("mcp__")
                .and_then(|rest| rest.split_once("__"))
                .is_some_and(|(server, _)| !server.is_empty() && !server.contains('*'));
            return (self.behavior != Behavior::Allow || anchored) && wildcard(rule, tool);
        }
        if !rule.starts_with("mcp__") {
            return false;
        }
        if self.behavior == Behavior::Allow {
            // `mcp__srv` is the server `srv`: a server whose name holds `__` needs `mcp__srv__*`.
            let server = tool["mcp__".len()..].split("__").next();
            return server.is_some_and(|server| rule == format!("mcp__{server}"));
        }
        tool.starts_with(&format!("{rule}__"))
    }

    /// The specifier, when it is `param:value` and so targets a top-level input field.
    pub(crate) fn parameter(&self) -> Option<(&str, &str)> {
        let (name, value) = self.specifier.as_deref()?.split_once(':')?;
        let name = name.trim();
        let kind = ToolKind::of(&self.tool);
        if let Some(parameters) = kind.file_parameters() {
            return parameters.contains(&name).then_some((name, value.trim()));
        }
        let is_name =
            !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        let parameter = match kind {
            ToolKind::Bash => is_name && (BASH_PARAMETERS.contains(&name) || name == "command"),
            ToolKind::Web => is_name && name != "domain",
            // `Agent(name)` is an agent type, and a name may hold a `:` (`plugin:agent`).
            ToolKind::Agent => AGENT_PARAMETERS.contains(&name),
            _ => is_name,
        };
        parameter.then_some((name, value.trim()))
    }

    /// `Tool(param:value)` against the input of a call.
    pub(crate) fn parameter_match(&self, name: &str, value: &str, input: &Value) -> Match {
        if CONTENT_FIELDS.contains(&name) {
            return Match::Unevaluable;
        }
        // Only deny and ask rules match on a parameter; an allow rule keeps the tool's own syntax.
        if self.behavior == Behavior::Allow {
            return Match::No;
        }
        let actual = match input.get(name) {
            Some(Value::String(text)) => text.clone(),
            Some(Value::Bool(flag)) => flag.to_string(),
            Some(Value::Number(number)) => number.to_string(),
            _ => return Match::No,
        };
        if wildcard(value, &actual) {
            return Match::Yes;
        }
        Match::No
    }

    /// What Claude Code warns of at the start for this rule, with the settings file that holds
    /// it: an allow rule of `Bash` with a wildcard before the rest of the command, which also
    /// approves any option inserted there (`Bash(git * main)` takes `git -c core.pager=x main`).
    pub(crate) fn warning(&self) -> Option<String> {
        if self.behavior != Behavior::Allow || self.tool != "Bash" || self.parameter().is_some() {
            return None;
        }
        let specifier = self.specifier.as_deref()?;
        let program = wildcard_before_subcommand(specifier)?;
        let (git_options, git_example) = match program {
            "git" => (
                " For git, options such as -c and --exec-path can run arbitrary commands.",
                " (for example Bash(git status *))",
            ),
            _ => ("", ""),
        };
        let message = format!(
            "Bash({specifier}) has a wildcard before the rest of the command, so it also \
             matches any options inserted at that position and approves them without a \
             prompt.{git_options} Replace that * with the exact value you mean, or only use * \
             after the subcommand{git_example}."
        );
        Some(match &self.file {
            Some(file) => format!("{}: {message}", file.display()),
            None => message,
        })
    }
}

/// The program of a `Bash` rule whose wildcard stands before a word that is not an option, as
/// Claude Code 2.1.330 finds it: `git` for `git * main` or `git -C * status`, nothing for
/// `git status *`, `npm run *`, a `:*` prefix rule or one that holds a shell operator.
fn wildcard_before_subcommand(specifier: &str) -> Option<&str> {
    if specifier.ends_with(":*") || specifier.split_whitespace().count() < 3 {
        return None;
    }
    let mut words = specifier.split_whitespace();
    let program = words.next().filter(|program| !has_wildcard(program))?;
    let mut wildcard = false;
    for word in words {
        if is_operator(word) {
            return None;
        }
        if has_wildcard(word) {
            wildcard = true;
        } else if !word.starts_with('-') {
            return wildcard.then_some(program);
        }
    }
    None
}

/// Whether `word` holds a `*` that no backslash escapes.
fn has_wildcard(word: &str) -> bool {
    let mut escaped = false;
    for ch in word.chars() {
        match ch {
            '*' if !escaped => return true,
            '\\' => escaped = !escaped,
            _ => escaped = false,
        }
    }
    false
}

/// Whether `word` starts with a shell operator: `|`, `&`, `;`, `<`, `>` or a redirection such as
/// `2>`.
fn is_operator(word: &str) -> bool {
    let rest = word.trim_start_matches(|ch: char| ch.is_ascii_digit());
    match rest.len() < word.len() {
        true => rest.starts_with(['<', '>']),
        false => word.starts_with(['|', '&', ';', '<', '>']),
    }
}

/// Splits `--allowedTools` values on commas and whitespace outside parentheses, so that
/// `Bash(git log:*), Read` gives two rules and `Bash(git log:*)` stays whole.
pub fn split_entries(value: &str) -> Vec<String> {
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

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn rule(behavior: Behavior, text: &str) -> Rule {
        Rule::parse(behavior, Source::Cli, PathBuf::from("/"), text).unwrap()
    }

    #[test]
    fn rules_are_a_tool_and_an_optional_specifier() {
        let bare = rule(Behavior::Allow, " Read ");
        assert_eq!(
            (bare.tool.as_str(), bare.specifier.as_deref()),
            ("Read", None)
        );
        let specific = rule(Behavior::Allow, "Bash(git log:*)");
        assert_eq!(specific.specifier.as_deref(), Some("git log:*"));
        let nested = rule(Behavior::Allow, "Bash(echo (a))");
        assert_eq!(nested.specifier.as_deref(), Some("echo (a)"));
        let open = rule(Behavior::Allow, "Bash(git");
        assert_eq!(open.specifier.as_deref(), Some("git"));
        assert!(Rule::parse(Behavior::Allow, Source::Cli, "/".into(), "  ").is_none());
    }

    #[test]
    fn entries_split_outside_parentheses() {
        assert_eq!(
            split_entries("Bash(git log:*), Read Grep"),
            ["Bash(git log:*)", "Read", "Grep"]
        );
        assert_eq!(split_entries("Bash(git *) Edit"), ["Bash(git *)", "Edit"]);
        assert!(split_entries(" , ").is_empty());
    }

    #[test]
    fn tool_names_match_exactly_and_by_class() {
        assert!(rule(Behavior::Allow, "Bash").names("Bash"));
        assert!(!rule(Behavior::Allow, "Bash").names("Read"));
        assert!(rule(Behavior::Deny, "Read").names("Grep"));
        assert!(rule(Behavior::Allow, "Edit").names("Write"));
        assert!(!rule(Behavior::Allow, "Write").names("Edit"));
        assert!(!rule(Behavior::Allow, "Read").names("Edit"));
        assert!(rule(Behavior::Deny, "Bash").names("Monitor"));
        assert!(!rule(Behavior::Allow, "Monitor").names("Bash"));
    }

    #[test]
    fn mcp_rules_cover_a_tool_a_server_or_a_glob() {
        let tool = "mcp__github__get_issue";
        assert!(rule(Behavior::Allow, tool).names(tool));
        assert!(rule(Behavior::Allow, "mcp__github").names(tool));
        assert!(rule(Behavior::Allow, "mcp__github__*").names(tool));
        assert!(rule(Behavior::Allow, "mcp__github__get_*").names(tool));
        assert!(!rule(Behavior::Allow, "mcp__github__list_*").names(tool));
        assert!(!rule(Behavior::Allow, "mcp__git").names(tool));
        assert!(
            !rule(Behavior::Allow, "mcp__*").names(tool),
            "unanchored allow glob"
        );
        assert!(!rule(Behavior::Allow, "*").names(tool));
        assert!(!rule(Behavior::Allow, "mcp__*__get_issue").names(tool));
        assert!(rule(Behavior::Deny, "mcp__*").names(tool));
        assert!(rule(Behavior::Deny, "*").names(tool));
        assert!(rule(Behavior::Ask, "*").names("Bash"));
        assert!(!rule(Behavior::Allow, "*").names("Bash"));
        assert!(rule(Behavior::Deny, "B*").names("Bash"));
        assert!(rule(Behavior::Deny, "mcp__github").names(tool));
    }

    #[test]
    fn a_server_name_with_double_underscore_needs_the_wildcard_form_in_allow() {
        let tool = "mcp__reports__v2__list";
        assert!(!rule(Behavior::Allow, "mcp__reports__v2").names(tool));
        assert!(rule(Behavior::Allow, "mcp__reports__v2__*").names(tool));
        assert!(rule(Behavior::Deny, "mcp__reports__v2").names(tool));
        assert!(rule(Behavior::Deny, "mcp__reports").names(tool));
    }

    #[test]
    fn parameter_specifiers_target_top_level_fields() {
        let agent = rule(Behavior::Deny, "Agent(model:opus)");
        assert_eq!(agent.parameter(), Some(("model", "opus")));
        let input = json!({ "model": "opus", "isolation": "worktree", "n": 3, "flag": true });
        assert_eq!(agent.parameter_match("model", "opus", &input), Match::Yes);
        assert_eq!(agent.parameter_match("model", "sonnet", &input), Match::No);
        assert_eq!(agent.parameter_match("missing", "*", &input), Match::No);
        assert_eq!(agent.parameter_match("isolation", "*", &input), Match::Yes);
        assert_eq!(agent.parameter_match("n", "3", &input), Match::Yes);
        assert_eq!(agent.parameter_match("flag", "true", &input), Match::Yes);
        assert_eq!(
            agent.parameter_match("command", "x", &input),
            Match::Unevaluable
        );
        let allow = rule(Behavior::Allow, "Agent(model:opus)");
        assert_eq!(allow.parameter_match("model", "opus", &input), Match::No);
    }

    #[test]
    fn a_file_tool_takes_its_own_fields_as_parameters() {
        assert_eq!(
            rule(Behavior::Deny, "Edit(replace_all:true)").parameter(),
            Some(("replace_all", "true"))
        );
        assert_eq!(
            rule(Behavior::Deny, "Grep(-i:true)").parameter(),
            Some(("-i", "true"))
        );
        assert!(rule(Behavior::Deny, "Read(C:/x)").parameter().is_none());
        assert!(rule(Behavior::Deny, "Read(src:old)").parameter().is_none());
        assert!(
            rule(Behavior::Deny, "Edit(content:x)")
                .parameter()
                .is_none()
        );
        assert!(
            rule(Behavior::Deny, "apply_patch(input:x)")
                .parameter()
                .is_none()
        );
        let own = rule(Behavior::Deny, "Edit(replace_all:true)");
        assert!(own.names("Edit") && !own.names("Write"));
        let path = rule(Behavior::Deny, "Edit(src/**)");
        assert!(path.names("Write"));
    }

    #[test]
    fn a_wildcard_before_the_subcommand_is_found_as_claude_code_finds_it() {
        for (specifier, program) in [
            ("git * main", Some("git")),
            ("git -C * status", Some("git")),
            ("git status *", None),
            ("npm run *", None),
            ("git * main:*", None),
            ("git *", None),
            ("* push origin", None),
            ("git \\* main", None),
            ("git * | tee", None),
            ("git * 2>x", None),
            ("git * --force", None),
        ] {
            assert_eq!(
                wildcard_before_subcommand(specifier),
                program,
                "{specifier}"
            );
        }
        assert!(rule(Behavior::Deny, "Bash(git * main)").warning().is_none());
        assert!(
            rule(Behavior::Allow, "Monitor(git * main)")
                .warning()
                .is_none()
        );
        assert!(
            rule(Behavior::Allow, "Bash(git status)")
                .warning()
                .is_none()
        );
    }

    #[test]
    fn only_known_bash_parameters_are_parameters() {
        assert_eq!(
            rule(Behavior::Deny, "Bash(run_in_background:true)").parameter(),
            Some(("run_in_background", "true"))
        );
        assert!(rule(Behavior::Deny, "Bash(git:*)").parameter().is_none());
        assert!(
            rule(Behavior::Deny, "Bash(git push:*)")
                .parameter()
                .is_none()
        );
        assert_eq!(
            rule(Behavior::Deny, "Bash(command:rm *)").parameter(),
            Some(("command", "rm *"))
        );
        assert!(rule(Behavior::Deny, "Read(a:b)").parameter().is_none());
        assert!(
            rule(Behavior::Deny, "WebFetch(domain:a.com)")
                .parameter()
                .is_none()
        );
        assert!(
            rule(Behavior::Deny, "WebFetch(url:a.com)")
                .parameter()
                .is_some()
        );
    }
}
